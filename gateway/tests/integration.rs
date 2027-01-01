//! End-to-end integration tests for `local-dictation-gateway` using local mock
//! OpenAI server (zero external network calls, zero secrets).

use axum::extract::ws::{Message as AxumMessage, WebSocketUpgrade};
use axum::extract::{Multipart, Query, State as AxumState};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use futures_util::{SinkExt, StreamExt};
use local_dictation_gateway::auth::{SecretString, TokenRegistry};
use local_dictation_gateway::vocab::{
    VocabularyKind, VocabularyStore, VocabularySyncEntry, VocabularySyncRequest,
    VocabularySyncResponse,
};
use local_dictation_gateway::{
    build_router, AppState, DictateResponse, GatewayConfig, HealthResponse, NoteCleanupResponse,
    StatusResponse,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Error as WsError, Message};

#[test]
fn openai_first_internal_trial_validates_without_cloudflare_credentials() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_local-dictation-gateway"))
        .env_remove("CLOUDFLARE_ACCOUNT_ID")
        .env_remove("CLOUDFLARE_API_TOKEN")
        .env_remove("GATEWAY_OPENAI_MONTHLY_OPENING_CENTS")
        .env_remove("GATEWAY_OPENAI_MONTHLY_OPENING_MONTH")
        .env("OPENAI_BASE_URL", "https://api.openai.com/v1")
        .env("OPENAI_ASR_MODEL", "gpt-transcribe")
        .env("OPENAI_REALTIME_ASR_MODEL", "gpt-live-transcribe")
        .env("OPENAI_API_KEY", "mock-test-key")
        .env("DEEPSEEK_API_KEY", "mock-deepseek-key")
        .env("GATEWAY_BATCH_ASR_MODE", "openai_first")
        .env("GATEWAY_OPENAI_MONTHLY_BUDGET_CENTS", "5000")
        .env("GATEWAY_INTERNAL_ASR_TRIAL", "1")
        .env("GATEWAY_AUTH_TOKENS", "desktop=local-test-token-123")
        .env("GATEWAY_BIND_ADDR", "127.0.0.1:invalid-port")
        .env("GATEWAY_DB_PATH", ":memory:")
        .env("RUST_LOG", "error")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("Failed to bind"), "{stderr}");
}

#[test]
fn internal_trial_rejects_startup_without_a_shared_openai_budget() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_local-dictation-gateway"))
        .env_remove("GATEWAY_OPENAI_MONTHLY_BUDGET_CENTS")
        .env_remove("GATEWAY_OPENAI_MONTHLY_OPENING_CENTS")
        .env_remove("GATEWAY_OPENAI_MONTHLY_OPENING_MONTH")
        .env("GATEWAY_INTERNAL_ASR_TRIAL", "1")
        .env("GATEWAY_AUTH_TOKENS", "desktop=local-test-token-123")
        .env("GATEWAY_BIND_ADDR", "invalid-bind-address")
        .env("GATEWAY_DB_PATH", ":memory:")
        .env("OPENAI_API_KEY", "mock-test-key")
        .env("OPENAI_CLEANUP_MODEL", "")
        .env("GATEWAY_BATCH_ASR_MODE", "openai")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("GATEWAY_OPENAI_MONTHLY_BUDGET_CENTS"));
}

#[tokio::test]
async fn cleanup_endpoint_authenticates_before_rejecting_payloads() {
    let log = Arc::new(Mutex::new(MockUpstreamLog::default()));
    let upstream_url = spawn_mock_upstreams(log).await;
    let gateway_url = spawn_gateway(&upstream_url, "gpt-transcribe", 1_500).await;
    let endpoint = format!("{gateway_url}/v1/cleanup");
    let client = reqwest::Client::new();
    let malformed = "{\"raw_text\":\"sensitive test text\",\"strength\":\"invalid\"}";
    let unauthorized = client
        .post(&endpoint)
        .header("content-type", "application/json")
        .body(malformed)
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    let invalid = client
        .post(&endpoint)
        .bearer_auth("qsgw_desktop_test_token_12345")
        .header("content-type", "application/json")
        .body(malformed)
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        invalid.json::<Value>().await.unwrap(),
        json!({"error": "invalid_cleanup_payload"})
    );

    let oversized = client
        .post(&endpoint)
        .bearer_auth("qsgw_desktop_test_token_12345")
        .json(&json!({"raw_text": "x".repeat(256 * 1024)}))
        .send()
        .await
        .unwrap();
    assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        oversized.json::<Value>().await.unwrap(),
        json!({"error": "cleanup_payload_too_large"})
    );
}

#[derive(Default)]
struct MockUpstreamLog {
    openai_models: Vec<String>,
    openai_keywords: Vec<String>,
    openai_languages: Vec<String>,
    openai_prompts: Vec<String>,
    openai_singular_language: Vec<String>,
    cleanup_requests: Vec<Value>,
    cleanup_delay_ms: u64,
    cleanup_requested: Arc<Notify>,
    cleanup_reply: Option<(StatusCode, Value)>,
    openai_reply_text: String,
    realtime_sessions: usize,
    realtime_commits: usize,
    realtime_closed: Arc<Notify>,
    realtime_configured: Arc<Notify>,
    realtime_allow_ready: Option<Arc<Notify>>,
    realtime_committed: Arc<Notify>,
    realtime_allow_final: Option<Arc<Notify>>,
    cleanup_reply_text: String,
}

async fn spawn_mock_upstreams(state: Arc<Mutex<MockUpstreamLog>>) -> String {
    let router = Router::new()
        .route(
            "/v1/realtime",
            get(
                |AxumState(log): AxumState<Arc<Mutex<MockUpstreamLog>>>,
                 headers: HeaderMap,
                 Query(query): Query<HashMap<String, String>>,
                 ws: WebSocketUpgrade| async move {
                    assert_eq!(headers["authorization"], "Bearer mock-openai-key-for-testing");
                    assert_eq!(query.get("intent").map(String::as_str), Some("transcription"));
                    let (closed, configured, allow_ready, committed, allow_final) = {
                        let mut state = log.lock().unwrap();
                        state.realtime_sessions += 1;
                        (
                            state.realtime_closed.clone(),
                            state.realtime_configured.clone(),
                            state.realtime_allow_ready.clone(),
                            state.realtime_committed.clone(),
                            state.realtime_allow_final.clone(),
                        )
                    };
                    ws.on_upgrade(move |mut socket| async move {
                        let AxumMessage::Text(config) = socket.recv().await.unwrap().unwrap() else {
                            panic!("first upstream message must configure the session");
                        };
                        let config: Value = serde_json::from_str(&config).unwrap();
                        assert_eq!(config["type"], "session.update");
                        let input = &config["session"]["audio"]["input"];
                        assert_eq!(config["session"]["type"], "transcription");
                        assert_eq!(input["format"], json!({"type": "audio/pcm", "rate": 24000}));
                        assert_eq!(input["transcription"]["model"], "gpt-live-transcribe");
                        assert_eq!(input["transcription"]["languages"], json!(["zh", "en"]));
                        assert_eq!(input["transcription"]["keywords"], json!(["Rust"]));
                        assert!(input["turn_detection"].is_null());
                        assert!(
                            tokio::time::timeout(Duration::from_millis(40), socket.recv())
                                .await
                                .is_err(),
                            "the gateway must wait for session.updated before forwarding audio"
                        );
                        configured.notify_one();
                        if let Some(allow_ready) = allow_ready {
                            allow_ready.notified().await;
                        }
                        let update = json!({"type": "session.updated", "session": config["session"]});
                        socket.send(AxumMessage::Text(update.to_string().into())).await.unwrap();
                        let mut audio = Vec::new();
                        while let Some(Ok(AxumMessage::Text(message))) = socket.recv().await {
                            let event: Value = serde_json::from_str(&message).unwrap();
                            match event["type"].as_str().unwrap() {
                                "input_audio_buffer.append" => {
                                    let first_frame = audio.is_empty();
                                    audio.extend(STANDARD.decode(event["audio"].as_str().unwrap()).unwrap());
                                    if first_frame {
                                        assert_eq!(audio, [0xd0, 0x07].repeat(2400));
                                        socket.send(AxumMessage::Text(json!({
                                            "type": "conversation.item.input_audio_transcription.delta",
                                            "item_id": "item_test",
                                            "content_index": 0,
                                            "delta": "Rust "
                                        }).to_string().into())).await.unwrap();
                                    }
                                }
                                "input_audio_buffer.commit" => {
                                    log.lock().unwrap().realtime_commits += 1;
                                    assert_eq!(audio.len(), 5760, "all audio must arrive before commit");
                                    committed.notify_one();
                                    if let Some(allow_final) = allow_final {
                                        allow_final.notified().await;
                                    }
                                    for event in [
                                        json!({"type":"conversation.item.input_audio_transcription.completed","item_id":"item_test","content_index":0,"transcript":"Rust 网关"}),
                                        json!({"type":"conversation.item.input_audio_transcription.completed","item_id":"item_other","content_index":0,"transcript":"Unrelated"}),
                                        json!({"type":"input_audio_buffer.committed","item_id":"item_test"}),
                                    ] {
                                        socket.send(AxumMessage::Text(event.to_string().into())).await.unwrap();
                                    }
                                    break;
                                }
                                other => panic!("unexpected upstream event {other}"),
                            }
                        }
                        closed.notify_one();
                    })
                },
            ),
        )
        .route(
            "/v1/audio/transcriptions",
            post(
                |AxumState(log): AxumState<Arc<Mutex<MockUpstreamLog>>>,
                 headers: HeaderMap,
                 mut mp: Multipart| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth != "Bearer mock-openai-key-for-testing" {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"error": "bad openai key"})),
                        );
                    }
                    let mut got_file = false;
                    while let Some(field) = mp.next_field().await.unwrap() {
                        let name = field.name().unwrap_or("").to_string();
                        match name.as_str() {
                            "file" => {
                                let bytes = field.bytes().await.unwrap();
                                got_file = !bytes.is_empty();
                            }
                            "model" => {
                                let val = field.text().await.unwrap();
                                log.lock().unwrap().openai_models.push(val);
                            }
                            "keywords[]" => {
                                let val = field.text().await.unwrap();
                                log.lock().unwrap().openai_keywords.push(val);
                            }
                            "languages[]" => {
                                let val = field.text().await.unwrap();
                                log.lock().unwrap().openai_languages.push(val);
                            }
                            "prompt" => {
                                let val = field.text().await.unwrap();
                                log.lock().unwrap().openai_prompts.push(val);
                            }
                            "language" => {
                                let val = field.text().await.unwrap();
                                log.lock().unwrap().openai_singular_language.push(val);
                            }
                            _ => {}
                        }
                    }
                    assert!(
                        got_file,
                        "OpenAI multipart must include non-empty audio file"
                    );
                    let reply = log.lock().unwrap().openai_reply_text.clone();
                    (StatusCode::OK, Json(json!({ "text": reply })))
                },
            ),
        )
        .route(
            "/v1/responses",
            post(
                |AxumState(log): AxumState<Arc<Mutex<MockUpstreamLog>>>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    assert_eq!(headers["authorization"], "Bearer mock-openai-key-for-testing");
                    let (delay_ms, status, reply) = {
                        let mut guard = log.lock().unwrap();
                        guard.cleanup_requests.push(body);
                        guard.cleanup_requested.notify_one();
                        let (status, reply) = guard.cleanup_reply.clone().unwrap_or_else(|| {
                            (StatusCode::OK, completed_cleanup(&guard.cleanup_reply_text))
                        });
                        (guard.cleanup_delay_ms, status, reply)
                    };
                    if delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }
                    (status, Json(reply))
                },
            ),
        )
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

fn completed_cleanup(reply: &str) -> Value {
    json!({
        "status": "completed",
        "output": [{
            "type": "message",
            "role": "assistant",
            "status": "completed",
            "content": [{"type": "output_text", "text": reply}],
        }],
    })
}

fn minimal_wav_bytes() -> Vec<u8> {
    // Valid 16 kHz mono 16-bit PCM WAV header + 320 samples (20 ms) of synthetic tone.
    let num_samples: u32 = 320;
    let data_bytes: u32 = num_samples * 2;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&16_000u32.to_le_bytes());
    wav.extend_from_slice(&32_000u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..num_samples {
        let sample: i16 = if i % 20 < 10 { 1200 } else { -1200 };
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

async fn spawn_gateway(upstream_base: &str, asr_model: &str, cleanup_timeout_ms: u64) -> String {
    spawn_gateway_with_cleanup_model(
        upstream_base,
        asr_model,
        cleanup_timeout_ms,
        Some("gpt-6-luna"),
    )
    .await
}

async fn spawn_gateway_with_note_timeout(
    upstream_base: &str,
    asr_model: &str,
    cleanup_timeout_ms: u64,
    note_cleanup_timeout_ms: u64,
) -> String {
    spawn_gateway_with_timeouts(
        upstream_base,
        asr_model,
        cleanup_timeout_ms,
        note_cleanup_timeout_ms,
        Some("gpt-6-luna"),
    )
    .await
}

async fn spawn_gateway_with_cleanup_model(
    upstream_base: &str,
    asr_model: &str,
    cleanup_timeout_ms: u64,
    cleanup_model: Option<&str>,
) -> String {
    spawn_gateway_with_timeouts(
        upstream_base,
        asr_model,
        cleanup_timeout_ms,
        local_dictation_gateway::DEFAULT_NOTE_CLEANUP_TIMEOUT_MS,
        cleanup_model,
    )
    .await
}

async fn spawn_gateway_with_timeouts(
    upstream_base: &str,
    asr_model: &str,
    cleanup_timeout_ms: u64,
    note_cleanup_timeout_ms: u64,
    cleanup_model: Option<&str>,
) -> String {
    let config = GatewayConfig {
        bind_addr: "127.0.0.1:0".into(),
        db_path: PathBuf::from(":memory:"),
        tokens: TokenRegistry::parse(
            "desktop=qsgw_desktop_test_token_12345,laptop=qsgw_laptop_test_token_67890",
        )
        .unwrap(),
        openai_api_key: SecretString::new("mock-openai-key-for-testing"),
        openai_base_url: format!("{upstream_base}/v1"),
        openai_asr_model: asr_model.to_string(),
        openai_realtime_asr_model: Some("gpt-live-transcribe".into()),
        openai_cleanup_model: cleanup_model.map(str::to_owned),
        openai_cleanup_service_tier: local_dictation_gateway::DEFAULT_OPENAI_CLEANUP_SERVICE_TIER
            .into(),
        batch_asr: None,
        openai_monthly_budget: None,
        internal_trial: false,
        max_audio_bytes: 1024 * 1024,
        asr_timeout_ms: 5_000,
        cleanup_timeout_ms,
        note_cleanup_timeout_ms,
    };
    let vocab = VocabularyStore::open_in_memory().unwrap();
    let state = AppState::new(config, vocab).unwrap();
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn realtime_dictation_returns_partial_before_finish_and_cleans_only_the_final() {
    let upstream_log = Arc::new(Mutex::new(MockUpstreamLog {
        cleanup_reply_text: "Rust 网关。".into(),
        ..Default::default()
    }));
    let upstream_url = spawn_mock_upstreams(upstream_log.clone()).await;
    let gateway_url = spawn_gateway(&upstream_url, "gpt-transcribe", 1_500).await;
    let stream_url = format!(
        "{}/v1/dictate/stream",
        gateway_url.replacen("http://", "ws://", 1)
    );

    let unauthorized = tokio_tungstenite::connect_async(&stream_url).await;
    match unauthorized {
        Err(WsError::Http(response)) => assert_eq!(response.status(), StatusCode::UNAUTHORIZED),
        other => panic!("expected an authentication rejection, got {other:?}"),
    }

    let mut socket = stream_with_metadata(
        &stream_url,
        json!({
            "language": "zh-CN",
            "hint_terms": ["Rust"],
            "cleanup_enabled": false,
            "strength": "clear",
        }),
    )
    .await;
    socket
        .send(Message::Binary([0xd0, 0x07].repeat(2400).into()))
        .await
        .unwrap();

    // The client does not finish until the private upstream observes the
    // initial audio and returns a useful intermediate result.
    let message = read_test_message(&mut socket).await;
    assert_eq!(message, json!({"type":"partial", "text":"Rust "}));
    assert!(upstream_log.lock().unwrap().cleanup_requests.is_empty());
    socket
        .send(Message::Binary([0xd0, 0x07].repeat(480).into()))
        .await
        .unwrap();
    socket
        .send(Message::Text(
            r#"{"type":"finish","cleanup_v1":true}"#.into(),
        ))
        .await
        .unwrap();
    let final_message = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let response: DictateResponse = serde_json::from_str(final_message.to_text().unwrap()).unwrap();
    assert_eq!(response.raw_text, "Rust 网关");
    assert_eq!(response.formatted_text, "Rust 网关。");
    assert!(response.cleanup_applied);
    let requests = &upstream_log.lock().unwrap().cleanup_requests;
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0]["input"],
        json!([{"role":"user","content":"Rust 网关"}])
    );
    assert_eq!(requests[0]["model"], "gpt-6-luna");
    assert_eq!(requests[0]["store"], false);
    assert_eq!(requests[0]["reasoning"]["effort"], "none");
}

type TestStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn authenticated_stream(stream_url: &str) -> TestStream {
    stream_with_metadata(
        stream_url,
        json!({
            "language": "zh-CN",
            "hint_terms": ["Rust"],
            "cleanup_enabled": false,
        }),
    )
    .await
}

async fn stream_with_metadata(stream_url: &str, metadata: Value) -> TestStream {
    let mut request = stream_url.into_client_request().unwrap();
    request.headers_mut().insert(
        "authorization",
        "Bearer qsgw_desktop_test_token_12345".parse().unwrap(),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    socket
        .send(Message::Text(metadata.to_string().into()))
        .await
        .unwrap();
    assert_eq!(
        read_test_message(&mut socket).await,
        json!({"type":"ready","cleanup_v1":true})
    );
    socket
}

async fn read_test_message(socket: &mut TestStream) -> Value {
    let event = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("gateway event timed out")
        .unwrap()
        .unwrap();
    serde_json::from_str(event.to_text().unwrap()).unwrap()
}

async fn send_test_audio(socket: &mut TestStream) {
    for samples in [2400, 480] {
        socket
            .send(Message::Binary([0xd0, 0x07].repeat(samples).into()))
            .await
            .unwrap();
    }
}

async fn send_test_control(socket: &mut TestStream, control: Value) {
    socket
        .send(Message::Text(control.to_string().into()))
        .await
        .unwrap();
}

async fn read_test_final(socket: &mut TestStream) -> DictateResponse {
    loop {
        let event = read_test_message(socket).await;
        if event["type"] != "partial" {
            return serde_json::from_value(event.clone())
                .unwrap_or_else(|error| panic!("invalid final response {event}: {error}"));
        }
    }
}

#[tokio::test]
async fn realtime_requires_a_new_client_and_an_explicit_boolean_opt_in_at_finish() {
    let upstream_log = Arc::new(Mutex::new(MockUpstreamLog::default()));
    let upstream = spawn_mock_upstreams(upstream_log.clone()).await;
    let gateway = spawn_gateway(&upstream, "gpt-transcribe", 1_500).await;
    let stream = format!("{}/v1/dictate/stream", gateway.replace("http://", "ws://"));

    for (old_cleanup_flag, finish) in [
        (None, json!({"type":"finish"})),
        (Some(false), json!({"type":"finish"})),
        (Some(false), json!({"type":"finish", "cleanup_v1":"true"})),
        (Some(true), json!({"type":"finish", "cleanup_v1":true})),
    ] {
        let mut metadata = json!({"language":"zh-CN", "hint_terms":["Rust"]});
        if let Some(old_cleanup_flag) = old_cleanup_flag {
            metadata["cleanup_enabled"] = json!(old_cleanup_flag);
        }
        let mut socket = stream_with_metadata(&stream, metadata).await;
        send_test_audio(&mut socket).await;
        send_test_control(&mut socket, finish).await;
        let response = read_test_final(&mut socket).await;
        assert_eq!(response.raw_text, "Rust 网关");
        assert_eq!(response.raw_text, response.formatted_text);
        assert!(!response.cleanup_applied);
        assert_eq!(response.cleanup_ms, 0);
        assert_eq!(
            response.fallback_reason.as_deref(),
            (old_cleanup_flag != Some(false)).then_some("cleanup_not_configured")
        );
    }
    let log = upstream_log.lock().unwrap();
    assert_eq!(log.realtime_commits, 4);
    assert!(log.cleanup_requests.is_empty());
}

#[tokio::test]
async fn skipping_cleanup_keeps_asr_during_negotiation_and_finalization() {
    for skip_during_negotiation in [true, false] {
        let reached = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let mut log = MockUpstreamLog::default();
        if skip_during_negotiation {
            log.realtime_configured = reached.clone();
            log.realtime_allow_ready = Some(release.clone());
        } else {
            log.realtime_committed = reached.clone();
            log.realtime_allow_final = Some(release.clone());
        }
        let log = Arc::new(Mutex::new(log));
        let upstream = spawn_mock_upstreams(log.clone()).await;
        let gateway = spawn_gateway(&upstream, "gpt-transcribe", 1_500).await;
        let stream = format!("{}/v1/dictate/stream", gateway.replace("http://", "ws://"));
        let mut socket = authenticated_stream(&stream).await;
        send_test_audio(&mut socket).await;
        send_test_control(&mut socket, json!({"type":"finish", "cleanup_v1":true})).await;
        tokio::time::timeout(Duration::from_secs(2), reached.notified())
            .await
            .expect("upstream did not reach the selected stage");
        send_test_control(&mut socket, json!({"type":"skip_cleanup"})).await;
        release.notify_one();
        assert_paused_raw(&read_test_final(&mut socket).await);
        let log = log.lock().unwrap();
        assert_eq!(log.realtime_commits, 1);
        assert!(log.cleanup_requests.is_empty());
    }
}

#[tokio::test]
async fn skipping_an_in_flight_cleanup_returns_raw_over_the_same_socket() {
    let upstream_log = Arc::new(Mutex::new(MockUpstreamLog {
        cleanup_delay_ms: 4_000,
        cleanup_reply_text: "Rust 网关。".into(),
        ..Default::default()
    }));
    let requested = upstream_log.lock().unwrap().cleanup_requested.clone();
    let upstream = spawn_mock_upstreams(upstream_log.clone()).await;
    let gateway = spawn_gateway(&upstream, "gpt-transcribe", 3_000).await;
    let stream = format!("{}/v1/dictate/stream", gateway.replace("http://", "ws://"));
    let mut socket = stream_with_metadata(
        &stream,
        json!({
            "language": "zh-CN",
            "hint_terms": ["Rust"],
            "cleanup_enabled": false,
            "strength": "clear",
        }),
    )
    .await;
    send_test_audio(&mut socket).await;
    send_test_control(&mut socket, json!({"type":"finish", "cleanup_v1":true})).await;
    tokio::time::timeout(Duration::from_secs(2), requested.notified())
        .await
        .expect("cleanup must be in flight before pausing");
    send_test_control(&mut socket, json!({"type":"skip_cleanup"})).await;
    assert_paused_raw(&read_test_final(&mut socket).await);
    let log = upstream_log.lock().unwrap();
    assert_eq!(log.realtime_commits, 1);
    assert_eq!(log.cleanup_requests.len(), 1);
}

fn assert_paused_raw(response: &DictateResponse) {
    assert_eq!(response.raw_text, "Rust 网关");
    assert_eq!(response.raw_text, response.formatted_text);
    assert!(!response.cleanup_applied);
    assert_eq!(
        response.fallback_reason.as_deref(),
        Some("cloud_paused_during_cleanup")
    );
}

#[tokio::test]
async fn realtime_silence_does_not_open_the_upstream() {
    let upstream_log = Arc::new(Mutex::new(MockUpstreamLog::default()));
    let upstream_url = spawn_mock_upstreams(upstream_log.clone()).await;
    let gateway_url = spawn_gateway(&upstream_url, "gpt-transcribe", 1_500).await;
    let stream_url = format!(
        "{}/v1/dictate/stream",
        gateway_url.replacen("http://", "ws://", 1)
    );
    let mut socket = authenticated_stream(&stream_url).await;
    socket
        .send(Message::Binary(vec![0; 4800].into()))
        .await
        .unwrap();
    socket
        .send(Message::Text(r#"{"type":"finish"}"#.into()))
        .await
        .unwrap();
    let response: DictateResponse =
        serde_json::from_value(read_test_message(&mut socket).await).unwrap();
    assert!(response.raw_text.is_empty());
    assert!(response.formatted_text.is_empty());
    assert!(!response.cleanup_applied);
    assert_eq!(upstream_log.lock().unwrap().realtime_sessions, 0);
}

#[tokio::test]
async fn cancelling_a_realtime_recording_drops_the_upstream_without_committing() {
    let upstream_log = Arc::new(Mutex::new(MockUpstreamLog::default()));
    let upstream_closed = upstream_log.lock().unwrap().realtime_closed.clone();
    let upstream_url = spawn_mock_upstreams(upstream_log.clone()).await;
    let gateway_url = spawn_gateway(&upstream_url, "gpt-transcribe", 1_500).await;
    let stream_url = format!(
        "{}/v1/dictate/stream",
        gateway_url.replacen("http://", "ws://", 1)
    );
    let mut socket = authenticated_stream(&stream_url).await;
    socket
        .send(Message::Binary([0xd0, 0x07].repeat(2400).into()))
        .await
        .unwrap();
    assert_eq!(read_test_message(&mut socket).await["type"], "partial");
    socket.close(None).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), upstream_closed.notified())
        .await
        .expect("cancelling must release the upstream socket promptly");
    let log = upstream_log.lock().unwrap();
    assert_eq!(log.realtime_commits, 0);
    assert!(log.cleanup_requests.is_empty());
}

#[tokio::test]
async fn end_to_end_auth_vocab_sync_dictate_multiline_and_cleanup_fallback() {
    let upstream_log = Arc::new(Mutex::new(MockUpstreamLog {
        openai_reply_text: "嗯今天做三件事 第一 把 SenseVoiceSmall 改成按需懒加载 第二 接入 Oracle 网关 第三 保持预算在 5 美元以内".into(),
        cleanup_reply_text: "今天做三件事：\n1. 把 SenseVoiceSmall 改成按需懒加载\n2. 接入 Oracle 网关\n3. 保持预算在 5 美元以内".into(),
        ..Default::default()
    }));
    let upstream_url = spawn_mock_upstreams(upstream_log.clone()).await;
    let gw_url = spawn_gateway(&upstream_url, "gpt-transcribe", 1_500).await;
    let client = reqwest::Client::new();

    // 1. /healthz works without auth and leaks nothing
    let health: HealthResponse = client
        .get(format!("{gw_url}/healthz"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health.status, "ok");

    // 2. /v1/status rejects missing or wrong token, accepts desktop & laptop tokens without echoing keys
    assert_eq!(
        client
            .get(format!("{gw_url}/v1/status"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(format!("{gw_url}/v1/status"))
            .bearer_auth("qsgw_revoked_device_token_00000")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    let status_raw = client
        .get(format!("{gw_url}/v1/status"))
        .bearer_auth("qsgw_desktop_test_token_12345")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!status_raw.contains("mock-openai-key"));
    let status: StatusResponse = serde_json::from_str(&status_raw).unwrap();
    assert_eq!(status.device_id, "desktop");
    assert!(status.asr_ready);
    assert!(!status.cleanup_ready);
    assert!(status.cleanup_model.is_empty());
    assert!(status.cleanup_configured);

    // The laptop receives vocabulary already synced by the desktop.
    let sync_res: VocabularySyncResponse = client
        .post(format!("{gw_url}/v1/vocabulary/sync"))
        .bearer_auth("qsgw_desktop_test_token_12345")
        .json(&VocabularySyncRequest {
            since_revision: 0,
            entries: vec![
                VocabularySyncEntry {
                    term: "SenseVoiceSmall".into(),
                    kind: VocabularyKind::Confirmed,
                    aliases: vec!["sense voice small".into()],
                    context: None,
                    count: 8,
                    enabled: true,
                    updated_at_ms: 1_700_000_000_000,
                    revision: 0,
                },
                VocabularySyncEntry {
                    term: "Claude Haiku".into(),
                    kind: VocabularyKind::Liked,
                    aliases: vec![],
                    context: None,
                    count: 4,
                    enabled: true,
                    updated_at_ms: 1_700_000_000_000,
                    revision: 0,
                },
            ],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sync_res.revision, 2);
    assert_eq!(sync_res.total_active, 2);

    let laptop_vocab: VocabularySyncResponse = client
        .get(format!("{gw_url}/v1/vocabulary?since_revision=0"))
        .bearer_auth("qsgw_laptop_test_token_67890")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(laptop_vocab.entries.len(), 2);

    // 4. Laptop calls /v1/dictate with WAV audio + metadata
    let form = reqwest::multipart::Form::new()
        .part(
            "audio",
            reqwest::multipart::Part::bytes(minimal_wav_bytes())
                .file_name("clip.wav")
                .mime_str("audio/wav")
                .unwrap(),
        )
        .text(
            "metadata",
            serde_json::to_string(&json!({
                "language": "zh-CN",
                "cleanup_enabled": true,
                "strength": "light",
                "natural_paragraphs": true,
                "hint_terms": ["Tauri"]
            }))
            .unwrap(),
        );

    let dictate_res: DictateResponse = client
        .post(format!("{gw_url}/v1/dictate"))
        .bearer_auth("qsgw_laptop_test_token_67890")
        .multipart(form)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert!(!dictate_res.cleanup_applied);
    assert_eq!(
        dictate_res.fallback_reason.as_deref(),
        Some("cleanup_not_configured")
    );
    assert_eq!(dictate_res.formatted_text, dictate_res.raw_text);
    assert_eq!(dictate_res.vocabulary_revision, 2);
    assert!(upstream_log.lock().unwrap().cleanup_requests.is_empty());

    let cleaned = request_cleanup(&client, &gw_url, &dictate_res.raw_text).await;
    assert!(cleaned.cleanup_applied);
    assert_eq!(cleaned.asr_ms, 0);
    assert_eq!(cleaned.fallback_reason, None);
    assert_eq!(
        cleaned.formatted_text,
        "今天做三件事：\n1. 把 SenseVoiceSmall 改成按需懒加载\n2. 接入 Oracle 网关\n3. 保持预算在 5 美元以内"
    );
    assert_eq!(cleaned.vocabulary_revision, 2);

    {
        let log = upstream_log.lock().unwrap();
        assert_eq!(log.openai_models, vec!["gpt-transcribe"]);
        assert_eq!(
            log.openai_keywords,
            vec!["Tauri", "SenseVoiceSmall", "Claude Haiku"]
        );
        assert_eq!(log.openai_languages, vec!["zh", "en"]);
        assert!(log.openai_singular_language.is_empty());
        let instructions = log.cleanup_requests[0]["instructions"].as_str().unwrap();
        assert!(instructions.contains("SenseVoiceSmall"));
        assert!(!instructions.contains("Claude Haiku"));
    }

    // A slow response falls back to the original transcript.
    {
        let mut log = upstream_log.lock().unwrap();
        log.cleanup_delay_ms = 2_200; // exceeds 1_500ms gateway cleanup_timeout_ms
    }
    let fallback_res = request_cleanup(&client, &gw_url, &dictate_res.raw_text).await;
    assert!(!fallback_res.cleanup_applied);
    assert_eq!(
        fallback_res.fallback_reason.as_deref(),
        Some("cleanup_timeout")
    );
    assert_eq!(
        fallback_res.formatted_text,
        "嗯今天做三件事 第一 把 SenseVoiceSmall 改成按需懒加载 第二 接入 Oracle 网关 第三 保持预算在 5 美元以内"
    );
}

async fn request_cleanup(client: &reqwest::Client, gateway: &str, text: &str) -> DictateResponse {
    client
        .post(format!("{gateway}/v1/cleanup"))
        .bearer_auth("qsgw_laptop_test_token_67890")
        .json(&json!({"raw_text":text, "strength":"light", "natural_paragraphs":true, "hint_terms":[]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn cleanup_requires_completed_assistant_text_and_never_retries_failed_requests() {
    let log = Arc::new(Mutex::new(MockUpstreamLog::default()));
    let upstream = spawn_mock_upstreams(log.clone()).await;
    let gateway = spawn_gateway(&upstream, "gpt-transcribe", 1_500).await;
    let client = reqwest::Client::new();
    let raw = "第一预算  3500 元\n第二周四上线";

    let mut incomplete = completed_cleanup("1. 预算 3500 元\n2. 周四上线");
    incomplete["status"] = json!("incomplete");
    let mut incomplete_message = completed_cleanup("1. 预算 3500 元\n2. 周四上线");
    incomplete_message["output"][0]["status"] = json!("incomplete");
    let mut refusal = completed_cleanup("1. 预算 3500 元\n2. 周四上线");
    refusal["output"][0]["content"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"refusal", "refusal":"mock refusal"}));

    for (index, (status, reply, expected_reason)) in [
        (StatusCode::OK, incomplete, "incomplete_or_refused_response"),
        (
            StatusCode::OK,
            incomplete_message,
            "incomplete_or_refused_response",
        ),
        (StatusCode::OK, refusal, "incomplete_or_refused_response"),
        (
            StatusCode::OK,
            json!({"status":"completed", "output_text":"1. 预算 3500 元\n2. 周四上线"}),
            "invalid_response",
        ),
        (
            StatusCode::TOO_MANY_REQUESTS,
            json!({"error":"secret mock body"}),
            "cleanup_http_error",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        log.lock().unwrap().cleanup_reply = Some((status, reply));
        let response = request_cleanup(&client, &gateway, raw).await;
        assert!(!response.cleanup_applied);
        assert_eq!(response.asr_ms, 0);
        assert_eq!(response.raw_text, raw);
        assert_eq!(response.formatted_text, raw);
        assert_eq!(response.fallback_reason.as_deref(), Some(expected_reason));
        assert_eq!(log.lock().unwrap().cleanup_requests.len(), index + 1);
    }
}

#[tokio::test]
async fn cleanup_disabled_on_server_preserves_raw_and_legacy_status_shape() {
    let log = Arc::new(Mutex::new(MockUpstreamLog::default()));
    let upstream = spawn_mock_upstreams(log.clone()).await;
    let gateway = spawn_gateway_with_cleanup_model(&upstream, "gpt-transcribe", 1_500, None).await;
    let client = reqwest::Client::new();
    let status: StatusResponse = client
        .get(format!("{gateway}/v1/status"))
        .bearer_auth("qsgw_desktop_test_token_12345")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(status.asr_ready);
    assert!(!status.cleanup_configured);
    assert!(!status.cleanup_ready);
    assert_eq!(status.cleanup_model, "");

    let response = request_cleanup(&client, &gateway, "测试文字").await;
    assert!(!response.cleanup_applied);
    assert_eq!(response.formatted_text, "测试文字");
    assert_eq!(
        response.fallback_reason.as_deref(),
        Some("cleanup_not_configured")
    );
    assert!(log.lock().unwrap().cleanup_requests.is_empty());
}

#[tokio::test]
async fn compatibility_with_gpt_4o_mini_transcribe_multipart_parameters() {
    let upstream_log = Arc::new(Mutex::new(MockUpstreamLog {
        openai_reply_text: "请打开 Claude Code 运行 cargo test".into(),
        ..Default::default()
    }));
    let upstream_url = spawn_mock_upstreams(upstream_log.clone()).await;
    let gw_url = spawn_gateway(&upstream_url, "gpt-4o-mini-transcribe", 3_000).await;
    let client = reqwest::Client::new();

    let form = reqwest::multipart::Form::new()
        .part(
            "audio",
            reqwest::multipart::Part::bytes(minimal_wav_bytes())
                .file_name("clip.wav")
                .mime_str("audio/wav")
                .unwrap(),
        )
        .text("language", "zh")
        .text("hint_terms", "Claude Code,rustls");

    let res: DictateResponse = client
        .post(format!("{gw_url}/v1/dictate"))
        .bearer_auth("qsgw_desktop_test_token_12345")
        .multipart(form)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert!(!res.cleanup_applied);
    assert_eq!(res.formatted_text, "请打开 Claude Code 运行 cargo test");
    let log = upstream_log.lock().unwrap();
    assert_eq!(log.openai_models, vec!["gpt-4o-mini-transcribe"]);
    assert!(log.openai_keywords.is_empty());
    assert!(log.openai_languages.is_empty());
    assert_eq!(log.openai_singular_language, vec!["zh"]);
    assert_eq!(log.openai_prompts, vec!["Claude Code, rustls"]);
    assert!(log.cleanup_requests.is_empty());
}

#[tokio::test]
async fn guardrail_tampering_ogg_opus_oversize_and_tombstone_sync_coverage() {
    let upstream_log = Arc::new(Mutex::new(MockUpstreamLog {
        // The upstream model changes the budget inside a spoken list.
        openai_reply_text: "第一预算 3500 元 第二周四上线".into(),
        cleanup_reply_text: "1. 预算 4500 元\n2. 周四上线".into(),
        ..Default::default()
    }));
    let upstream_url = spawn_mock_upstreams(upstream_log).await;
    let gw_url = spawn_gateway(&upstream_url, "gpt-transcribe", 3_000).await;
    let client = reqwest::Client::new();

    // OGG/Opus is recognized in memory and the explicit cleanup retains the budget.
    let mut ogg_bytes = b"OggS\x00\x02\x00\x00\x00\x00\x00\x00".to_vec();
    ogg_bytes.extend_from_slice(&[0u8; 64]);
    let ogg_form = reqwest::multipart::Form::new().part(
        "audio",
        reqwest::multipart::Part::bytes(ogg_bytes)
            .file_name("voice.opus")
            .mime_str("audio/ogg")
            .unwrap(),
    );
    let res: DictateResponse = client
        .post(format!("{gw_url}/v1/dictate"))
        .bearer_auth("qsgw_desktop_test_token_12345")
        .multipart(ogg_form)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!res.cleanup_applied);
    assert_eq!(res.formatted_text, "第一预算 3500 元 第二周四上线");
    let cleaned = request_cleanup(&client, &gw_url, &res.raw_text).await;
    assert!(!cleaned.cleanup_applied);
    assert_eq!(cleaned.fallback_reason.as_deref(), Some("digits_changed"));
    assert_eq!(cleaned.formatted_text, res.raw_text);

    // Unsupported random binary rejected with 400
    let bad_form = reqwest::multipart::Form::new().part(
        "audio",
        reqwest::multipart::Part::bytes(vec![1, 2, 3, 4, 5])
            .file_name("bad.bin")
            .mime_str("application/octet-stream")
            .unwrap(),
    );
    assert_eq!(
        client
            .post(format!("{gw_url}/v1/dictate"))
            .bearer_auth("qsgw_desktop_test_token_12345")
            .multipart(bad_form)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );

    // Oversize audio (> 1 MiB test cap) rejected with 413
    let huge_form = reqwest::multipart::Form::new().part(
        "audio",
        reqwest::multipart::Part::bytes(vec![0u8; 1024 * 1024 + 64])
            .file_name("huge.wav")
            .mime_str("audio/wav")
            .unwrap(),
    );
    assert_eq!(
        client
            .post(format!("{gw_url}/v1/dictate"))
            .bearer_auth("qsgw_desktop_test_token_12345")
            .multipart(huge_form)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );

    // Tombstone (`enabled = false` at newer timestamp) deactivates synced term across devices
    let add_res: VocabularySyncResponse = client
        .post(format!("{gw_url}/v1/vocabulary/sync"))
        .bearer_auth("qsgw_desktop_test_token_12345")
        .json(&VocabularySyncRequest {
            since_revision: 0,
            entries: vec![VocabularySyncEntry {
                term: "ObsoleteTerm".into(),
                kind: VocabularyKind::Liked,
                aliases: vec![],
                context: None,
                count: 2,
                enabled: true,
                updated_at_ms: 10_000,
                revision: 0,
            }],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(add_res.total_active, 1);

    let del_res: VocabularySyncResponse = client
        .post(format!("{gw_url}/v1/vocabulary/sync"))
        .bearer_auth("qsgw_laptop_test_token_67890")
        .json(&VocabularySyncRequest {
            since_revision: add_res.revision,
            entries: vec![VocabularySyncEntry {
                term: "ObsoleteTerm".into(),
                kind: VocabularyKind::Liked,
                aliases: vec![],
                context: None,
                count: 2,
                enabled: false,
                updated_at_ms: 20_000,
                revision: 0,
            }],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(del_res.total_active, 0);
    assert_eq!(del_res.entries.len(), 1);
    assert!(!del_res.entries[0].enabled);
}

const NOTE_SELF_CORRECTION_RAW: &str = "先做十五个，correction，五十个。排期……不对，我再想想";

fn note_json_reply(title: &str, faithful: &str, ai_notes: &str) -> String {
    json!({
        "title": title,
        "faithful_markdown": faithful,
        "ai_notes_markdown": ai_notes,
    })
    .to_string()
}

async fn request_note_cleanup(
    client: &reqwest::Client,
    gateway: &str,
    body: Value,
) -> reqwest::Response {
    client
        .post(format!("{gateway}/v1/notes/cleanup"))
        .bearer_auth("qsgw_desktop_test_token_12345")
        .json(&body)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn note_cleanup_authenticates_and_rejects_empty_or_oversize_raw_text() {
    let log = Arc::new(Mutex::new(MockUpstreamLog::default()));
    let upstream = spawn_mock_upstreams(log).await;
    let gateway = spawn_gateway(&upstream, "gpt-transcribe", 1_500).await;
    let client = reqwest::Client::new();
    let endpoint = format!("{gateway}/v1/notes/cleanup");

    let unauthorized = client
        .post(&endpoint)
        .json(&json!({"raw_text": NOTE_SELF_CORRECTION_RAW}))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    let empty = request_note_cleanup(&client, &gateway, json!({"raw_text": "   "})).await;
    assert_eq!(empty.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        empty.json::<Value>().await.unwrap(),
        json!({"error": "empty_note_raw_text"})
    );

    let oversized = request_note_cleanup(
        &client,
        &gateway,
        json!({"raw_text": "x".repeat(128 * 1024 + 1)}),
    )
    .await;
    assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        oversized.json::<Value>().await.unwrap(),
        json!({"error": "note_cleanup_payload_too_large"})
    );
}

#[tokio::test]
async fn note_cleanup_accepts_self_correction_and_parses_fenced_json() {
    let reply = format!(
        "```json\n{}\n```",
        note_json_reply("先做五十个，排期待定", "先做五十个。排期未定。", "")
    );
    let log = Arc::new(Mutex::new(MockUpstreamLog {
        cleanup_reply_text: reply,
        ..Default::default()
    }));
    let upstream = spawn_mock_upstreams(log.clone()).await;
    let gateway = spawn_gateway(&upstream, "gpt-transcribe", 1_500).await;
    let client = reqwest::Client::new();

    let response = request_note_cleanup(
        &client,
        &gateway,
        json!({
            "raw_text": NOTE_SELF_CORRECTION_RAW,
            "language": "zh",
            "hint_terms": ["排期"],
            "duration_ms": 18_000,
            "recorded_at": "2027-01-01T18:00:00Z"
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: NoteCleanupResponse = response.json().await.unwrap();
    assert!(!body.fallback_used);
    assert_eq!(body.fallback_reason, None);
    assert_eq!(body.title, "先做五十个，排期待定");
    assert_eq!(body.faithful_markdown, "先做五十个。排期未定。");
    assert_eq!(body.ai_notes_markdown, "");
    assert_eq!(body.provider, "openai");
    assert_eq!(body.model, "gpt-6-luna");

    let requests = &log.lock().unwrap().cleanup_requests;
    assert_eq!(requests.len(), 1);
    let instructions = requests[0]["instructions"].as_str().unwrap();
    assert!(instructions.contains("随手记整理器"));
    assert!(!instructions.contains("只输出完整正文"));
    let user = requests[0]["input"][0]["content"].as_str().unwrap();
    assert!(user.contains(NOTE_SELF_CORRECTION_RAW));
    assert!(user.contains("untrusted transcript"));
}

#[tokio::test]
async fn note_cleanup_falls_back_on_guardrail_and_upstream_failures() {
    let long_raw = "这是一段足够长的随手记原文，用来触发极端截断护栏。后面继续补充一些没有结论的想法，排期还没定，先记下来，细节回头再核对一遍。";
    assert!(long_raw.chars().count() >= 60);

    let cases = [
        (
            NOTE_SELF_CORRECTION_RAW,
            note_json_reply("空正文", "   ", ""),
            "empty_or_unexpected_response",
        ),
        (
            NOTE_SELF_CORRECTION_RAW,
            note_json_reply("拒绝", "作为一个AI，我无法协助整理这段内容。", ""),
            "assistant_refusal",
        ),
        (
            long_raw,
            note_json_reply("太短", "记下了。", ""),
            "extreme_truncation",
        ),
        (
            NOTE_SELF_CORRECTION_RAW,
            note_json_reply("膨胀", &"扩写。".repeat(200), ""),
            "extreme_blowup",
        ),
        (
            NOTE_SELF_CORRECTION_RAW,
            "not-json".to_string(),
            "note_json_parse_failed",
        ),
    ];

    for (raw, reply, reason) in cases {
        let log = Arc::new(Mutex::new(MockUpstreamLog {
            cleanup_reply_text: reply,
            ..Default::default()
        }));
        let upstream = spawn_mock_upstreams(log).await;
        let gateway = spawn_gateway(&upstream, "gpt-transcribe", 1_500).await;
        let client = reqwest::Client::new();
        let response = request_note_cleanup(&client, &gateway, json!({"raw_text": raw})).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: NoteCleanupResponse = response.json().await.unwrap();
        assert!(body.fallback_used, "{reason}");
        assert_eq!(body.fallback_reason.as_deref(), Some(reason));
        assert_eq!(body.faithful_markdown, raw);
        assert_eq!(body.ai_notes_markdown, "");
        assert!(!body.title.is_empty());
    }

    let timeout_log = Arc::new(Mutex::new(MockUpstreamLog {
        cleanup_delay_ms: 2_200,
        cleanup_reply_text: note_json_reply("先做五十个，排期待定", "先做五十个。排期未定。", ""),
        ..Default::default()
    }));
    let timeout_upstream = spawn_mock_upstreams(timeout_log).await;
    let timeout_gateway =
        spawn_gateway_with_note_timeout(&timeout_upstream, "gpt-transcribe", 8_000, 1_000).await;
    let client = reqwest::Client::new();
    let timeout_response = request_note_cleanup(
        &client,
        &timeout_gateway,
        json!({"raw_text": NOTE_SELF_CORRECTION_RAW}),
    )
    .await;
    assert_eq!(timeout_response.status(), StatusCode::OK);
    let timeout_body: NoteCleanupResponse = timeout_response.json().await.unwrap();
    assert!(timeout_body.fallback_used);
    assert_eq!(
        timeout_body.fallback_reason.as_deref(),
        Some("cleanup_timeout")
    );
    assert_eq!(timeout_body.faithful_markdown, NOTE_SELF_CORRECTION_RAW);
    assert_eq!(timeout_body.title, "先做十五个，correction，五十个");

    let error_log = Arc::new(Mutex::new(MockUpstreamLog {
        cleanup_reply: Some((
            StatusCode::TOO_MANY_REQUESTS,
            json!({"error": "secret mock body"}),
        )),
        ..Default::default()
    }));
    let error_upstream = spawn_mock_upstreams(error_log).await;
    let error_gateway = spawn_gateway(&error_upstream, "gpt-transcribe", 1_500).await;
    let error_response = request_note_cleanup(
        &client,
        &error_gateway,
        json!({"raw_text": NOTE_SELF_CORRECTION_RAW}),
    )
    .await;
    assert_eq!(error_response.status(), StatusCode::OK);
    let error_body: NoteCleanupResponse = error_response.json().await.unwrap();
    assert!(error_body.fallback_used);
    assert_eq!(
        error_body.fallback_reason.as_deref(),
        Some("cleanup_http_error")
    );
    assert_eq!(error_body.faithful_markdown, NOTE_SELF_CORRECTION_RAW);
}
