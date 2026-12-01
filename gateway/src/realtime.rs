//! Delivers one authenticated push-to-talk recording over the live protocol.

use crate::batch_asr::BatchPolicy;
use crate::experiment::{
    pcm_to_wav, trial_cloudflare_timeout, Assignment, RealtimeEstimate, TrialStats,
};
use crate::{
    authenticate, batch_asr, upstream, ApiError, AppState, DictateContext, DictateMetadata,
    DictateResponse, DEFAULT_MAX_AUDIO_BYTES,
};
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpStream;
use tokio::time::{sleep_until, timeout, timeout_at, Instant};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{
        client::IntoClientRequest, protocol::WebSocketConfig, Message as UpstreamMessage,
    },
    MaybeTlsStream, WebSocketStream,
};

const MAX_CLIENT_MESSAGE: usize = 64 * 1024;
const MAX_STARTUP_AUDIO_BYTES: usize = 256 * 1024;
const MAX_TRANSCRIPT_BYTES: usize = 256 * 1024;
const MAX_PENDING_TRANSCRIPTS: usize = 4;
const MIN_COMMIT_BYTES: usize = 4_800; // 100 ms of 24 kHz mono PCM16
const STREAM_LIFETIME: Duration = Duration::from_secs(600);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const PREVIEW_INTERVAL: Duration = Duration::from_millis(120);
// Finish work and delivery fit within the Windows client's shortest 6 s
// live deadline, with room for the network trip.
const TRIAL_REALTIME_TIMEOUT: Duration = Duration::from_millis(1_800);
const TRIAL_ASR_TIMEOUT: Duration = Duration::from_millis(5_200);
const TRIAL_FINALIZE_TIMEOUT: Duration = Duration::from_millis(5_500);
const CLIENT_DISCONNECTED: &str = "stream_client_disconnected";

type RealtimeSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type StreamResult<T> = Result<T, &'static str>;

pub(super) async fn handle_stream(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let device_id = authenticate(&state, &headers)?.to_owned();
    if state.config.openai_realtime_asr_model.is_none() || state.config.openai_api_key.is_none() {
        return Err(ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "realtime_asr_not_configured",
        });
    }
    let assignment = Assignment::choose(
        state.config.internal_trial,
        state.config.cloudflare_asr_enabled(),
        &device_id,
        rand::random,
    );
    Ok(ws
        .read_buffer_size(8 * 1024)
        .max_message_size(MAX_CLIENT_MESSAGE)
        .max_frame_size(MAX_CLIENT_MESSAGE)
        .on_upgrade(move |mut socket| async move {
            let mut stats = TrialStats::new(assignment);
            let result = timeout(
                STREAM_LIFETIME,
                run(&mut socket, &state, &device_id, &mut stats),
            )
            .await
            .unwrap_or(Err("stream_session_timeout"));
            if let Err(code) = result {
                if code != CLIENT_DISCONNECTED {
                    log::warn!("dictate_stream_failed reason={code}");
                    let _ = send_client(
                        &mut socket,
                        &json!({"type": "error", "code": code}),
                        final_write_timeout(&stats),
                    )
                    .await;
                }
            }
            stats.log(&device_id, result);
        })
        .into_response())
}

async fn run(
    socket: &mut WebSocket,
    state: &AppState,
    device_id: &str,
    stats: &mut TrialStats,
) -> StreamResult<()> {
    let metadata = match timeout(CONNECT_TIMEOUT, read_client(socket)).await {
        Ok(Ok(Message::Text(text))) => {
            serde_json::from_str::<DictateMetadata>(&text).map_err(|_| "invalid_metadata_json")?
        }
        Ok(Err(code)) => return Err(code),
        Ok(Ok(_)) => return Err("missing_stream_metadata"),
        Err(_) => return Err("stream_metadata_timeout"),
    };
    let context = DictateContext::new(state, device_id.to_owned(), metadata);
    send_client(
        socket,
        &json!({"type": "ready", "cleanup_v1": true}),
        WRITE_TIMEOUT,
    )
    .await?;
    let recognition = if stats.assignment == Assignment::DesktopBatch {
        transcribe_batch(socket, state, &context, stats).await
    } else {
        transcribe_realtime(socket, state, &context, stats).await
    };
    stats.asr_ms = stats.finish_started.map(|started| {
        if !stats.realtime_attempted && stats.batch.last_provider.is_none() && recognition.is_ok() {
            0
        } else {
            started.elapsed().as_millis() as u64
        }
    });
    let (raw, mut finish) = recognition?;
    stats.empty_result = raw.trim().is_empty();
    let asr_ms = stats.asr_ms.unwrap_or(0);
    let mut response = DictateResponse::recognition(raw, asr_ms, context.vocabulary_revision);
    if finish.cleanup_requested && !response.raw_text.trim().is_empty() {
        if !finish.cleanup_skipped {
            let cleanup_started = Instant::now();
            tokio::select! {
                biased;
                frame = next_frame(socket) => {
                    finish.skip_cleanup(frame?)?;
                    response.cleanup_ms = cleanup_started.elapsed().as_millis() as u64;
                }
                () = response.apply_cleanup(
                    state,
                    &context.device_id,
                    context.meta.strength,
                    context.meta.natural_paragraphs,
                    &context.meta.hint_terms,
                ) => {}
            }
        }
        if finish.cleanup_skipped {
            response.fallback_reason = Some("cloud_paused_during_cleanup".into());
        }
    } else {
        response.report_legacy_cleanup(context.meta.cleanup_enabled);
    }
    log::info!(
        "dictate_stream_ok device={} audio_bytes={} asr_ms={} cleanup_ms={} cleanup_applied={}",
        context.device_id,
        stats.audio_bytes,
        asr_ms,
        response.cleanup_ms,
        response.cleanup_applied
    );
    send_client(socket, &response, final_write_timeout(stats)).await
}

enum ClientFrame {
    Audio(Bytes),
    Finish { cleanup_v1: bool },
    SkipCleanup,
}

struct FinishControl {
    started_at: Instant,
    cleanup_requested: bool,
    cleanup_skipped: bool,
}

impl FinishControl {
    fn new(context: &DictateContext, cleanup_v1: bool, stats: &mut TrialStats) -> Self {
        let started_at = Instant::now();
        stats.finish_started = Some(started_at);
        Self {
            started_at,
            // An old client authorizes the old behavior at start. Only the
            // new protocol sends false at start and opts in on finish.
            cleanup_requested: !context.meta.cleanup_enabled && cleanup_v1,
            cleanup_skipped: false,
        }
    }

    fn skip_cleanup(&mut self, frame: ClientFrame) -> StreamResult<()> {
        if !matches!(frame, ClientFrame::SkipCleanup) {
            return Err("stream_message_after_finish");
        }
        self.cleanup_skipped = true;
        Ok(())
    }
}

async fn read_client(socket: &mut WebSocket) -> StreamResult<Message> {
    loop {
        match socket.recv().await {
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return Err(CLIENT_DISCONNECTED),
            Some(Ok(message)) => return Ok(message),
        }
    }
}

async fn next_frame(socket: &mut WebSocket) -> StreamResult<ClientFrame> {
    match read_client(socket).await? {
        Message::Binary(frame) if !frame.is_empty() && frame.len() % 2 == 0 => {
            Ok(ClientFrame::Audio(frame))
        }
        Message::Binary(_) => Err("invalid_pcm_frame"),
        Message::Text(text) => {
            let payload: Value =
                serde_json::from_str(&text).map_err(|_| "invalid_stream_control")?;
            match payload["type"].as_str() {
                Some("finish") => Ok(ClientFrame::Finish {
                    cleanup_v1: payload["cleanup_v1"] == true,
                }),
                Some("skip_cleanup") => Ok(ClientFrame::SkipCleanup),
                _ => Err("invalid_stream_control"),
            }
        }
        _ => Err("invalid_stream_control"),
    }
}

fn final_write_timeout(stats: &TrialStats) -> Duration {
    stats
        .finish_started
        .filter(|_| stats.assignment != Assignment::Unenrolled)
        .map_or(WRITE_TIMEOUT, |started| {
            TRIAL_FINALIZE_TIMEOUT
                .saturating_sub(started.elapsed())
                .min(WRITE_TIMEOUT)
        })
}

async fn send_client<T: Serialize>(
    socket: &mut WebSocket,
    message: &T,
    budget: Duration,
) -> StreamResult<()> {
    let message = serde_json::to_string(message).map_err(|_| "invalid_stream_response")?;
    timeout(budget, socket.send(Message::Text(message.into())))
        .await
        .map_err(|_| "stream_write_timeout")?
        .map_err(|_| CLIENT_DISCONNECTED)
}

fn account_audio(total: &mut usize, bytes: usize, limit: usize) -> StreamResult<()> {
    *total = total.saturating_add(bytes);
    if *total > limit {
        return Err("audio_too_large");
    }
    Ok(())
}

async fn transcribe_realtime(
    socket: &mut WebSocket,
    state: &AppState,
    context: &DictateContext,
    stats: &mut TrialStats,
) -> StreamResult<(String, FinishControl)> {
    let trial = stats.assignment != Assignment::Unenrolled;
    let mut capture = RealtimeCapture {
        finish: None,
        replay: trial.then(Vec::new),
    };
    let primary = transcribe_realtime_primary(socket, state, context, stats, &mut capture).await;
    let raw = match primary {
        Ok(raw) => raw,
        Err(code) => {
            let (Some(pcm), Some(finish)) = (capture.replay.take(), capture.finish.as_mut()) else {
                return Err(code);
            };
            if !(code.starts_with("asr_") || code == crate::monthly_budget::EXHAUSTED) {
                return Err(code);
            }
            stats.realtime_failure = Some(code);
            finalize_trial_batch(
                socket,
                state,
                context,
                stats,
                pcm,
                finish,
                BatchPolicy::TrialAfterRealtime,
            )
            .await?
        }
    };
    Ok((raw, capture.finish.ok_or("stream_finish_missing")?))
}

struct RealtimeCapture {
    finish: Option<FinishControl>,
    replay: Option<Vec<u8>>,
}

impl RealtimeCapture {
    fn record(&mut self, stats: &mut TrialStats, frame: &[u8], limit: usize) -> StreamResult<()> {
        account_audio(&mut stats.audio_bytes, frame.len(), limit)?;
        if let Some(pcm) = self.replay.as_mut() {
            pcm.extend_from_slice(frame);
        }
        Ok(())
    }
}

async fn transcribe_realtime_primary(
    socket: &mut WebSocket,
    state: &AppState,
    context: &DictateContext,
    stats: &mut TrialStats,
    capture: &mut RealtimeCapture,
) -> StreamResult<String> {
    let ordinary_timeout = Duration::from_millis(state.config.asr_timeout_ms);
    let trial = capture.replay.is_some();
    let (limit, primary_timeout) = if trial {
        let limit = state.config.max_audio_bytes.min(DEFAULT_MAX_AUDIO_BYTES);
        let timeout = ordinary_timeout.min(TRIAL_REALTIME_TIMEOUT);
        stats.primary_timeout = Some(timeout);
        (limit, timeout)
    } else {
        (state.config.max_audio_bytes, ordinary_timeout)
    };
    let first = loop {
        match next_frame(socket).await? {
            ClientFrame::Finish { cleanup_v1 } => {
                capture.finish = Some(FinishControl::new(context, cleanup_v1, stats));
                return Ok(String::new());
            }
            ClientFrame::SkipCleanup => return Err("invalid_stream_control"),
            ClientFrame::Audio(frame) => {
                capture.record(stats, &frame, limit)?;
                // Avoid opening an upstream session for empty or digital-silence
                // recordings. Do not trim audio once real input has arrived.
                if frame.iter().any(|byte| *byte != 0) {
                    break frame;
                }
            }
        }
    };

    let mut startup_bytes = first.len();
    reserve_realtime(state, &mut stats.realtime_cost, 0..startup_bytes)?;
    stats.realtime_attempted = true;
    let mut startup_frames = vec![first];
    let connect = timeout(CONNECT_TIMEOUT, open_upstream(state, context));
    tokio::pin!(connect);
    let mut upstream = loop {
        let deadline = capture
            .finish
            .as_ref()
            .map(|finish| finish.started_at + primary_timeout);
        tokio::select! {
            _ = sleep_until(deadline.unwrap_or_else(Instant::now)), if trial && deadline.is_some() => {
                return Err("asr_timeout");
            }
            opened = &mut connect => break opened.map_err(|_| "asr_connect_timeout")??,
            frame = next_frame(socket) => {
                let frame = frame?;
                if let Some(finish) = capture.finish.as_mut() {
                    finish.skip_cleanup(frame)?;
                    continue;
                }
                match frame {
                    ClientFrame::Audio(frame) => {
                        capture.record(stats, &frame, limit)?;
                        account_audio(&mut startup_bytes, frame.len(), MAX_STARTUP_AUDIO_BYTES)
                            .map_err(|_| "asr_startup_buffer_full")?;
                        startup_frames.push(frame);
                    }
                    ClientFrame::Finish { cleanup_v1 } => {
                        capture.finish = Some(FinishControl::new(context, cleanup_v1, stats));
                    }
                    ClientFrame::SkipCleanup => return Err("invalid_stream_control"),
                }
            }
        }
    };

    let mut sent_bytes = 0;
    let flush = async {
        for frame in startup_frames {
            reserve_realtime(
                state,
                &mut stats.realtime_cost,
                sent_bytes..sent_bytes + frame.len(),
            )?;
            sent_bytes += frame.len();
            append_audio(&mut upstream, &frame).await?;
        }
        Ok::<(), &'static str>(())
    };
    if let Some(finish) = capture.finish.as_ref().filter(|_| trial) {
        timeout_at(finish.started_at + primary_timeout, flush)
            .await
            .map_err(|_| "asr_timeout")??;
    } else {
        flush.await?;
    }
    let mut preview = Preview::default();
    while capture.finish.is_none() {
        tokio::select! {
            frame = next_frame(socket) => match frame? {
                ClientFrame::Audio(frame) => {
                    capture.record(stats, &frame, limit)?;
                    reserve_realtime(state, &mut stats.realtime_cost, sent_bytes..sent_bytes + frame.len())?;
                    sent_bytes += frame.len();
                    append_audio(&mut upstream, &frame).await?;
                }
                ClientFrame::Finish { cleanup_v1 } => {
                    capture.finish = Some(FinishControl::new(context, cleanup_v1, stats));
                }
                ClientFrame::SkipCleanup => return Err("invalid_stream_control"),
            },
            event = read_upstream(&mut upstream) => {
                if let RealtimeEvent::Delta { item_id, delta } = event? {
                    preview.add(socket, item_id, &delta).await?;
                }
            }
        }
    }
    let finish = capture.finish.as_mut().ok_or("stream_finish_missing")?;

    let finalize = async {
        if sent_bytes < MIN_COMMIT_BYTES {
            reserve_realtime(
                state,
                &mut stats.realtime_cost,
                sent_bytes..MIN_COMMIT_BYTES,
            )?;
            let padding = vec![0; MIN_COMMIT_BYTES - sent_bytes];
            append_audio(&mut upstream, &padding).await?;
        }
        send_upstream(&mut upstream, &json!({"type": "input_audio_buffer.commit"})).await?;
        await_transcript(&mut upstream).await
    };
    let primary_deadline = finish.started_at + primary_timeout;
    if Instant::now() >= primary_deadline {
        return Err("asr_timeout");
    }
    let finalize = timeout_at(primary_deadline, finalize);
    tokio::pin!(finalize);
    loop {
        tokio::select! {
            biased;
            frame = next_frame(socket) => finish.skip_cleanup(frame?)?,
            result = &mut finalize => return result.map_err(|_| "asr_timeout")?,
        }
    }
}

fn reserve_realtime(
    state: &AppState,
    cost: &mut RealtimeEstimate,
    frame: Range<usize>,
) -> StreamResult<()> {
    let utc_day = if state.config.openai_monthly_budget.is_some() {
        Some(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| "asr_clock_invalid")?
                .as_secs()
                / 86_400,
        )
    } else {
        None
    };
    cost.cover(frame, utc_day, |micros| state.reserve_openai(micros))
}

async fn transcribe_batch(
    socket: &mut WebSocket,
    state: &AppState,
    context: &DictateContext,
    stats: &mut TrialStats,
) -> StreamResult<(String, FinishControl)> {
    let limit = state.config.max_audio_bytes.min(DEFAULT_MAX_AUDIO_BYTES);
    let mut pcm = Vec::new();
    let mut finish = loop {
        match next_frame(socket).await? {
            ClientFrame::Audio(frame) => {
                account_audio(&mut stats.audio_bytes, frame.len(), limit)?;
                pcm.extend_from_slice(&frame);
            }
            ClientFrame::Finish { cleanup_v1 } => {
                break FinishControl::new(context, cleanup_v1, stats)
            }
            ClientFrame::SkipCleanup => return Err("invalid_stream_control"),
        }
    };
    if !pcm.iter().any(|byte| *byte != 0) {
        return Ok((String::new(), finish));
    }
    let cloudflare_timeout = trial_cloudflare_timeout(pcm.len());
    stats.primary_timeout = Some(cloudflare_timeout);
    let policy = BatchPolicy::TrialInitial { cloudflare_timeout };
    let raw = finalize_trial_batch(socket, state, context, stats, pcm, &mut finish, policy).await?;
    Ok((raw, finish))
}

async fn finalize_trial_batch(
    socket: &mut WebSocket,
    state: &AppState,
    context: &DictateContext,
    stats: &mut TrialStats,
    pcm: Vec<u8>,
    finish: &mut FinishControl,
    policy: BatchPolicy,
) -> StreamResult<String> {
    let deadline = finish.started_at
        + TRIAL_ASR_TIMEOUT.min(Duration::from_millis(state.config.asr_timeout_ms));
    if Instant::now() >= deadline {
        return Err("asr_timeout");
    }
    let wav = pcm_to_wav(&pcm);
    drop(pcm);
    let limit = state.config.max_audio_bytes.min(DEFAULT_MAX_AUDIO_BYTES);
    let audio = upstream::AudioPayload::validate(wav, Some("audio.wav"), Some("audio/wav"), limit)?;
    let transcribe = batch_asr::transcribe_observed(
        state,
        context,
        audio,
        Some(deadline),
        policy,
        &mut stats.batch,
    );
    tokio::pin!(transcribe);
    let (raw, _) = loop {
        tokio::select! {
            biased;
            frame = next_frame(socket) => finish.skip_cleanup(frame?)?,
            result = &mut transcribe => break result?,
        }
    };
    Ok(raw)
}

#[derive(Default)]
struct Preview {
    item_id: Option<String>,
    text: String,
    last_sent: Option<Instant>,
}

impl Preview {
    async fn add(
        &mut self,
        socket: &mut WebSocket,
        item_id: String,
        delta: &str,
    ) -> StreamResult<()> {
        if delta.is_empty() || *self.item_id.get_or_insert_with(|| item_id.clone()) != item_id {
            return Ok(());
        }
        if self.text.len().saturating_add(delta.len()) > MAX_TRANSCRIPT_BYTES {
            return Err("asr_transcript_too_large");
        }
        self.text.push_str(delta);
        if self
            .last_sent
            .is_none_or(|last| last.elapsed() >= PREVIEW_INTERVAL)
        {
            send_client(
                socket,
                &json!({"type": "partial", "text": self.text}),
                WRITE_TIMEOUT,
            )
            .await?;
            self.last_sent = Some(Instant::now());
        }
        Ok(())
    }
}

fn upstream_endpoint(base_url: &str) -> StreamResult<String> {
    let mut url = reqwest::Url::parse(base_url.trim()).map_err(|_| "invalid_realtime_url")?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("invalid_realtime_url");
    }
    let scheme = match url.scheme() {
        "https" => "wss",
        "http"
            if url.host_str().is_some_and(|host| {
                host.eq_ignore_ascii_case("localhost")
                    || host
                        .trim_matches(['[', ']'])
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
            }) =>
        {
            "ws"
        }
        _ => return Err("invalid_realtime_url"),
    };
    url.set_scheme(scheme).map_err(|_| "invalid_realtime_url")?;
    Ok(format!(
        "{}/realtime?intent=transcription",
        url.as_str().trim_end_matches('/')
    ))
}

async fn open_upstream(state: &AppState, context: &DictateContext) -> StreamResult<RealtimeSocket> {
    let key = state
        .config
        .openai_api_key
        .as_ref()
        .ok_or("asr_not_configured")?;
    let model = state
        .config
        .openai_realtime_asr_model
        .as_deref()
        .ok_or("asr_not_configured")?;
    let mut request = upstream_endpoint(&state.config.openai_base_url)?
        .into_client_request()
        .map_err(|_| "invalid_realtime_url")?;
    let mut auth = HeaderValue::from_bytes(&[b"Bearer ".as_slice(), key.as_bytes()].concat())
        .map_err(|_| "invalid_openai_api_key")?;
    auth.set_sensitive(true);
    request.headers_mut().insert(header::AUTHORIZATION, auth);

    // tungstenite performs a single handshake without following redirects.
    let config = WebSocketConfig::default()
        .read_buffer_size(8 * 1024)
        .max_frame_size(Some(2 * MAX_TRANSCRIPT_BYTES))
        .max_message_size(Some(2 * MAX_TRANSCRIPT_BYTES));
    let (mut socket, _) = connect_async_with_config(request, Some(config), true)
        .await
        .map_err(|_| "asr_connect_failed")?;
    let mut transcription = json!({"model": model});
    let keywords: Vec<&str> = context
        .prompt_terms
        .iter()
        .map(String::as_str)
        .take(upstream::MAX_KEYWORDS_COUNT)
        .collect();
    if !keywords.is_empty() {
        transcription["keywords"] = json!(keywords);
    }
    if let Some(language) = upstream::normalize_iso639_1(context.meta.language.as_deref()) {
        transcription["languages"] = if language == "zh" {
            json!(["zh", "en"])
        } else {
            json!([language])
        };
    }
    send_upstream(
        &mut socket,
        &json!({
            "type": "session.update",
            "session": {
                "type": "transcription",
                "audio": {
                    "input": {
                        "format": {"type": "audio/pcm", "rate": 24000},
                        "transcription": transcription,
                        "turn_detection": null
                    }
                }
            }
        }),
    )
    .await?;
    // Only forward audio after OpenAI accepts the selected configuration.
    // The caller bounds connection and this acknowledgement together.
    loop {
        if matches!(
            read_upstream(&mut socket).await?,
            RealtimeEvent::SessionUpdated
        ) {
            return Ok(socket);
        }
    }
}

async fn send_upstream(socket: &mut RealtimeSocket, payload: &Value) -> StreamResult<()> {
    timeout(
        WRITE_TIMEOUT,
        socket.send(UpstreamMessage::Text(payload.to_string().into())),
    )
    .await
    .map_err(|_| "asr_write_timeout")?
    .map_err(|_| "asr_connection_lost")
}

async fn append_audio(socket: &mut RealtimeSocket, bytes: &[u8]) -> StreamResult<()> {
    send_upstream(
        socket,
        &json!({
            "type": "input_audio_buffer.append",
            "audio": STANDARD.encode(bytes),
        }),
    )
    .await
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum RealtimeEvent {
    #[serde(rename = "session.updated")]
    SessionUpdated,
    #[serde(rename = "conversation.item.input_audio_transcription.delta")]
    Delta { item_id: String, delta: String },
    #[serde(rename = "input_audio_buffer.committed")]
    Committed { item_id: String },
    #[serde(rename = "conversation.item.input_audio_transcription.completed")]
    Completed { item_id: String, transcript: String },
    #[serde(rename = "conversation.item.input_audio_transcription.failed")]
    Failed,
    #[serde(rename = "error")]
    Error,
    #[serde(other)]
    Other,
}

async fn read_upstream(socket: &mut RealtimeSocket) -> StreamResult<RealtimeEvent> {
    loop {
        match socket.next().await {
            Some(Ok(UpstreamMessage::Text(text))) => {
                let event = serde_json::from_str(&text).map_err(|_| "asr_invalid_response")?;
                return match event {
                    RealtimeEvent::Failed | RealtimeEvent::Error => {
                        Err("asr_realtime_upstream_error")
                    }
                    event => Ok(event),
                };
            }
            Some(Ok(UpstreamMessage::Ping(_) | UpstreamMessage::Pong(_))) => {}
            Some(Ok(UpstreamMessage::Close(_))) | Some(Err(_)) | None => {
                return Err("asr_connection_lost");
            }
            _ => return Err("asr_invalid_response"),
        }
    }
}

async fn await_transcript(socket: &mut RealtimeSocket) -> StreamResult<String> {
    let mut committed_id = None;
    let mut pending = HashMap::<String, String>::new();
    loop {
        match read_upstream(socket).await? {
            RealtimeEvent::Committed { item_id } if committed_id.is_none() => {
                if let Some(transcript) = pending.remove(&item_id) {
                    return Ok(transcript.trim().to_owned());
                }
                pending.clear();
                committed_id = Some(item_id);
            }
            RealtimeEvent::Completed {
                item_id,
                transcript,
            } => {
                if transcript.len() > MAX_TRANSCRIPT_BYTES {
                    return Err("asr_transcript_too_large");
                }
                match &committed_id {
                    Some(committed) if committed == &item_id => {
                        return Ok(transcript.trim().to_owned());
                    }
                    None => {
                        if pending.len() >= MAX_PENDING_TRANSCRIPTS
                            && !pending.contains_key(&item_id)
                        {
                            return Err("asr_unexpected_transcript_items");
                        }
                        pending.insert(item_id, transcript);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
