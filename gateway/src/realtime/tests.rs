use super::*;
use crate::{
    auth::{SecretString, TokenRegistry},
    batch_asr::BatchAsrConfig,
    build_router,
    monthly_budget::MonthlyBudget,
    vocab::VocabularyStore,
    GatewayConfig,
};
use axum::{
    extract::Multipart,
    routing::{get, post},
    Json, Router,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::{net::TcpListener, sync::Notify};

async fn serve(router: Router) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    address
}

#[tokio::test]
async fn a_stalled_realtime_handshake_or_final_reuses_the_same_recording_on_cloudflare() {
    tokio::join!(
        expect_realtime_replay(true, false),
        expect_realtime_replay(false, false)
    );
}

#[tokio::test]
async fn with_cloudflare_paused_a_stalled_desktop_realtime_uses_openai_batch_in_the_same_socket() {
    expect_realtime_replay(false, true).await;
}

async fn expect_realtime_replay(stall_handshake: bool, openai_first: bool) {
    let pcm = [0, 0]
        .repeat(600)
        .into_iter()
        .chain([1, 0].repeat(2_400))
        .collect::<Vec<_>>();
    let wav = pcm_to_wav(&pcm);
    let call_audio = STANDARD.encode(&wav);
    let reached = Arc::new(Notify::new());
    let batch_calls = Arc::new(AtomicUsize::new(0));
    let commits = Arc::new(AtomicUsize::new(0));
    let upstream = serve(
        Router::new()
            .route(
                "/v1/realtime",
                get({
                    let reached = reached.clone();
                    let commits = commits.clone();
                    move |ws: WebSocketUpgrade| async move {
                        ws.on_upgrade(move |mut ws| async move {
                            assert!(matches!(
                                ws.recv().await.unwrap().unwrap(),
                                Message::Text(_)
                            ));
                            if !stall_handshake {
                                ws.send(Message::Text(r#"{"type":"session.updated"}"#.into()))
                                    .await
                                    .unwrap();
                            }
                            reached.notify_one();
                            while let Some(Ok(Message::Text(text))) = ws.recv().await {
                                let event: Value = serde_json::from_str(&text).unwrap();
                                if event["type"] == "input_audio_buffer.commit" {
                                    commits.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                        })
                    }
                }),
            )
            .route(
                "/cloudflare",
                post({
                    let batch_calls = batch_calls.clone();
                    move |Json(request): Json<Value>| async move {
                        assert!(!openai_first, "Cloudflare is paused");
                        assert_eq!(request["audio"], call_audio);
                        batch_calls.fetch_add(1, Ordering::Relaxed);
                        Json(json!({"success":true,"result":{"text":"synthetic fallback"}}))
                    }
                }),
            )
            .route(
                "/v1/audio/transcriptions",
                post({
                    let batch_calls = batch_calls.clone();
                    move |mut request: Multipart| async move {
                        assert!(openai_first);
                        let mut audio_verified = false;
                        while let Some(field) = request.next_field().await.unwrap() {
                            if field.name() == Some("file") {
                                assert_eq!(&field.bytes().await.unwrap()[..], &wav);
                                audio_verified = true;
                            }
                        }
                        assert!(audio_verified);
                        batch_calls.fetch_add(1, Ordering::Relaxed);
                        Json(json!({"text":"synthetic fallback"}))
                    }
                }),
            ),
    )
    .await;
    let token = "mock-laptop-token-for-trial";
    let device = if openai_first { "desktop" } else { "laptop" };
    let config = GatewayConfig {
        bind_addr: "127.0.0.1:0".into(),
        db_path: ":memory:".into(),
        tokens: TokenRegistry::parse(&format!("{device}={token}")).unwrap(),
        openai_api_key: SecretString::new("mock-openai"),
        openai_base_url: format!("http://{upstream}/v1"),
        openai_asr_model: crate::DEFAULT_OPENAI_ASR_MODEL.into(),
        openai_realtime_asr_model: Some(crate::DEFAULT_OPENAI_REALTIME_ASR_MODEL.into()),
        openai_cleanup_model: None,
        openai_cleanup_service_tier: crate::DEFAULT_OPENAI_CLEANUP_SERVICE_TIER.into(),
        batch_asr: Some(if openai_first {
            BatchAsrConfig::with_mock_openai_first()
        } else {
            BatchAsrConfig::with_mock_cloudflare(format!("http://{upstream}/cloudflare"))
        }),
        openai_monthly_budget: MonthlyBudget::from_values(Some("5000"), None, None).unwrap(),
        internal_trial: true,
        max_audio_bytes: DEFAULT_MAX_AUDIO_BYTES,
        asr_timeout_ms: 10_000,
        cleanup_timeout_ms: 1_000,
        note_cleanup_timeout_ms: crate::DEFAULT_NOTE_CLEANUP_TIMEOUT_MS,
    };
    let state = AppState::new(config, VocabularyStore::open_in_memory().unwrap()).unwrap();
    let gateway = serve(build_router(state)).await;
    let mut request = format!("ws://{gateway}/v1/dictate/stream")
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        header::AUTHORIZATION,
        format!("Bearer {token}").parse().unwrap(),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    ws.send(UpstreamMessage::Text(
        r#"{"language":"en","cleanup_enabled":false}"#.into(),
    ))
    .await
    .unwrap();
    assert!(ws
        .next()
        .await
        .unwrap()
        .unwrap()
        .to_text()
        .unwrap()
        .contains("ready"));
    ws.send(UpstreamMessage::Binary(pcm[..1200].to_vec().into()))
        .await
        .unwrap();
    ws.send(UpstreamMessage::Binary(pcm[1200..].to_vec().into()))
        .await
        .unwrap();
    timeout(Duration::from_secs(2), reached.notified())
        .await
        .unwrap();
    let finished = Instant::now();
    ws.send(UpstreamMessage::Text(r#"{"type":"finish"}"#.into()))
        .await
        .unwrap();
    let response = timeout(Duration::from_secs(4), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let final_text: Value = serde_json::from_str(response.to_text().unwrap()).unwrap();
    assert_eq!(final_text["raw_text"], "synthetic fallback");
    assert!(finished.elapsed() >= TRIAL_REALTIME_TIMEOUT);
    assert_eq!(batch_calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        commits.load(Ordering::Relaxed),
        usize::from(!stall_handshake)
    );
}
