//! Lightweight stateless-audio dictation and SQLite vocabulary sync gateway.

pub mod auth;
pub mod batch_asr;
mod experiment;
pub mod monthly_budget;
pub mod note_cleanup;
pub mod note_policy;
pub mod policy;
mod realtime;
pub mod upstream;
pub mod vocab;

use crate::auth::{SecretString, TokenRegistry};
use crate::upstream::{AudioPayload, CleanupStrength};
use crate::vocab::{VocabularyStore, VocabularySyncRequest, VocabularySyncResponse};
use axum::extract::{DefaultBodyLimit, FromRequest, Multipart, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub const DEFAULT_OPENAI_ASR_MODEL: &str = "gpt-transcribe";
pub const DEFAULT_OPENAI_REALTIME_ASR_MODEL: &str = "gpt-live-transcribe";
pub const DEFAULT_OPENAI_CLEANUP_MODEL: &str = "gpt-6-luna";
pub const DEFAULT_OPENAI_CLEANUP_SERVICE_TIER: &str = "fast";
pub const DEFAULT_MAX_AUDIO_BYTES: usize = 16 * 1024 * 1024;
pub const DEFAULT_ASR_TIMEOUT_MS: u64 = 20_000;
pub const DEFAULT_CLEANUP_TIMEOUT_MS: u64 = 8_000;
pub const DEFAULT_NOTE_CLEANUP_TIMEOUT_MS: u64 = 20_000;
const MAX_CLEANUP_BODY_BYTES: usize = 256 * 1024;
const MAX_CLEANUP_RAW_BYTES: usize = 64 * 1024;
const MAX_NOTE_CLEANUP_BODY_BYTES: usize = 512 * 1024;
const MAX_NOTE_CLEANUP_RAW_BYTES: usize = 128 * 1024;

fn parse_env_flag(name: &str) -> Result<bool, String> {
    match std::env::var(name).as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("0" | "") => Ok(false),
        Ok("1") => Ok(true),
        _ => Err(format!("{name} must be 0 or 1")),
    }
}

/// Internal ASR trial/grouping stays independent from cloud cleanup.
/// Cleanup is withheld only when the trial is on *and* the operator explicitly
/// sets `GATEWAY_TRIAL_DISABLE_CLEANUP=1`.
pub fn parse_cleanup_service_tier(raw: Option<&str>) -> Result<String, String> {
    let value = raw
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_OPENAI_CLEANUP_SERVICE_TIER);
    match value {
        "default" | "fast" | "priority" => Ok(value.to_string()),
        _ => Err("OPENAI_CLEANUP_SERVICE_TIER must be default, fast, or priority".into()),
    }
}

pub(crate) fn cleanup_model_from_trial(
    internal_trial: bool,
    trial_disable_cleanup: bool,
    configured_model: &str,
) -> Option<String> {
    let trimmed = configured_model.trim();
    if trimmed.is_empty() || (internal_trial && trial_disable_cleanup) {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

pub struct GatewayConfig {
    pub bind_addr: String,
    pub db_path: PathBuf,
    pub tokens: TokenRegistry,
    pub openai_api_key: Option<SecretString>,
    pub openai_base_url: String,
    pub openai_asr_model: String,
    pub openai_realtime_asr_model: Option<String>,
    pub openai_cleanup_model: Option<String>,
    pub openai_cleanup_service_tier: String,
    pub batch_asr: Option<batch_asr::BatchAsrConfig>,
    pub openai_monthly_budget: Option<monthly_budget::MonthlyBudget>,
    pub internal_trial: bool,
    pub max_audio_bytes: usize,
    pub asr_timeout_ms: u64,
    pub cleanup_timeout_ms: u64,
    pub note_cleanup_timeout_ms: u64,
}

impl GatewayConfig {
    pub fn from_env() -> Result<Self, String> {
        let bind_addr =
            std::env::var("GATEWAY_BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:8787".to_string());
        let db_path = PathBuf::from(
            std::env::var("GATEWAY_DB_PATH").unwrap_or_else(|_| "./data/gateway.db".to_string()),
        );
        let raw_tokens = std::env::var("GATEWAY_AUTH_TOKENS")
            .map_err(|_| "GATEWAY_AUTH_TOKENS environment variable is required".to_string())?;
        let tokens = TokenRegistry::parse(&raw_tokens)
            .map_err(|code| format!("invalid GATEWAY_AUTH_TOKENS: {code}"))?;

        let openai_api_key = std::env::var("OPENAI_API_KEY")
            .ok()
            .and_then(SecretString::new);
        let openai_base_url = std::env::var("OPENAI_BASE_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_OPENAI_BASE_URL.to_string());
        let openai_asr_model = std::env::var("OPENAI_ASR_MODEL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_OPENAI_ASR_MODEL.to_string());
        let openai_realtime_asr_model = std::env::var("OPENAI_REALTIME_ASR_MODEL")
            .unwrap_or_else(|_| DEFAULT_OPENAI_REALTIME_ASR_MODEL.to_string());
        let openai_realtime_asr_model = (!openai_realtime_asr_model.trim().is_empty())
            .then(|| openai_realtime_asr_model.trim().to_owned());

        let internal_trial = match std::env::var("GATEWAY_INTERNAL_ASR_TRIAL").as_deref() {
            Err(std::env::VarError::NotPresent) | Ok("0" | "") => false,
            Ok("1") => true,
            _ => return Err("GATEWAY_INTERNAL_ASR_TRIAL must be 0 or 1".into()),
        };
        let trial_disable_cleanup = parse_env_flag("GATEWAY_TRIAL_DISABLE_CLEANUP")?;
        let openai_cleanup_model = std::env::var("OPENAI_CLEANUP_MODEL")
            .unwrap_or_else(|_| DEFAULT_OPENAI_CLEANUP_MODEL.to_string());
        let openai_cleanup_model =
            cleanup_model_from_trial(internal_trial, trial_disable_cleanup, &openai_cleanup_model);
        let openai_monthly_budget = monthly_budget::MonthlyBudget::from_env()?;
        let openai_cleanup_service_tier = parse_cleanup_service_tier(
            std::env::var("OPENAI_CLEANUP_SERVICE_TIER").ok().as_deref(),
        )?;

        let max_audio_bytes = std::env::var("GATEWAY_MAX_AUDIO_BYTES")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .map(|v| v.clamp(64 * 1024, 25 * 1024 * 1024))
            .unwrap_or(DEFAULT_MAX_AUDIO_BYTES);
        let asr_timeout_ms = std::env::var("GATEWAY_ASR_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(|v| v.clamp(2_000, 120_000))
            .unwrap_or(DEFAULT_ASR_TIMEOUT_MS);
        let cleanup_timeout_ms = std::env::var("GATEWAY_CLEANUP_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(|v| v.clamp(1_000, 30_000))
            .unwrap_or(DEFAULT_CLEANUP_TIMEOUT_MS);
        let note_cleanup_timeout_ms = std::env::var("GATEWAY_NOTE_CLEANUP_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(|v| v.clamp(1_000, 120_000))
            .unwrap_or(DEFAULT_NOTE_CLEANUP_TIMEOUT_MS);

        let config = Self {
            bind_addr,
            db_path,
            tokens,
            openai_api_key,
            openai_base_url,
            openai_asr_model,
            openai_realtime_asr_model,
            openai_cleanup_model,
            openai_cleanup_service_tier,
            batch_asr: batch_asr::BatchAsrConfig::from_env()?,
            openai_monthly_budget,
            internal_trial,
            max_audio_bytes,
            asr_timeout_ms,
            cleanup_timeout_ms,
            note_cleanup_timeout_ms,
        };
        if let Some(batch_asr) = &config.batch_asr {
            batch_asr.validate_openai(&config)?;
        }
        config.validate_trial_and_budget()?;
        Ok(config)
    }

    fn validate_trial_and_budget(&self) -> Result<(), String> {
        if self.internal_trial {
            if self.openai_monthly_budget.is_none() {
                return Err(
                    "internal ASR trial requires GATEWAY_OPENAI_MONTHLY_BUDGET_CENTS".into(),
                );
            }
            if self.batch_asr.is_none()
                || self.openai_api_key.is_none()
                || self.openai_realtime_asr_model.is_none()
            {
                return Err(
                    "internal ASR trial requires routed batch ASR and OpenAI realtime".into(),
                );
            }
        }
        if self.openai_monthly_budget.is_some()
            && (self.openai_api_key.is_none()
                || self.openai_base_url.trim_end_matches('/') != DEFAULT_OPENAI_BASE_URL
                || self.openai_asr_model != DEFAULT_OPENAI_ASR_MODEL
                || self
                    .openai_realtime_asr_model
                    .as_deref()
                    .is_some_and(|model| model != DEFAULT_OPENAI_REALTIME_ASR_MODEL)
                || self
                    .openai_cleanup_model
                    .as_deref()
                    .is_some_and(|model| model != DEFAULT_OPENAI_CLEANUP_MODEL))
        {
            return Err(
                "the shared OpenAI budget requires the official API and the priced gateway models"
                    .into(),
            );
        }
        Ok(())
    }

    pub fn cleanup_configured(&self) -> bool {
        self.openai_api_key.is_some() && self.openai_cleanup_model.is_some()
    }

    pub fn batch_asr_configured(&self) -> bool {
        self.batch_asr.is_some() || self.openai_api_key.is_some()
    }

    pub fn batch_asr_model(&self) -> &str {
        if self.cloudflare_asr_enabled() {
            batch_asr::CLOUDFLARE_MODEL
        } else {
            &self.openai_asr_model
        }
    }

    fn cloudflare_asr_enabled(&self) -> bool {
        self.batch_asr
            .as_ref()
            .is_some_and(batch_asr::BatchAsrConfig::cloudflare_enabled)
    }
}

pub struct AppState {
    pub config: GatewayConfig,
    pub vocab: VocabularyStore,
    pub http: reqwest::Client,
}

impl AppState {
    pub fn new(config: GatewayConfig, vocab: VocabularyStore) -> Result<Arc<Self>, String> {
        if let Some(budget) = &config.openai_monthly_budget {
            budget.apply_opening_spend(&vocab).map_err(str::to_owned)?;
        }
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(4))
            .pool_idle_timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| format!("failed to build HTTP client: {e}"))?;
        Ok(Arc::new(Self {
            config,
            vocab,
            http,
        }))
    }

    pub(crate) fn reserve_openai(&self, micros: u64) -> Result<(), &'static str> {
        match &self.config.openai_monthly_budget {
            Some(budget) => budget.reserve(&self.vocab, micros),
            None => Ok(()),
        }
    }
}

pub fn build_router(state: Arc<AppState>) -> Router {
    // Allow 512 KiB multipart envelope headroom above max_audio_bytes.
    let body_limit = state.config.max_audio_bytes.saturating_add(512 * 1024);
    Router::new()
        .route("/healthz", get(handle_healthz))
        .route("/v1/status", get(handle_status))
        .route("/v1/vocabulary", get(handle_get_vocabulary))
        .route("/v1/vocabulary/sync", post(handle_sync_vocabulary))
        .route("/v1/dictate", post(handle_dictate))
        .route("/v1/dictate/stream", get(realtime::handle_stream))
        .route(
            "/v1/cleanup",
            post(handle_cleanup).layer(DefaultBodyLimit::max(MAX_CLEANUP_BODY_BYTES)),
        )
        .route(
            "/v1/notes/cleanup",
            post(handle_note_cleanup).layer(DefaultBodyLimit::max(MAX_NOTE_CLEANUP_BODY_BYTES)),
        )
        .layer(DefaultBodyLimit::max(body_limit))
        .with_state(state)
}

#[derive(Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub service: String,
    pub version: String,
}

#[derive(Serialize, Deserialize)]
pub struct StatusResponse {
    pub status: String,
    pub version: String,
    pub device_id: String,
    pub asr_ready: bool,
    pub cleanup_ready: bool,
    #[serde(default)]
    pub cleanup_configured: bool,
    pub asr_model: String,
    pub realtime_asr_model: Option<String>,
    pub cleanup_model: String,
    pub vocabulary_revision: i64,
    pub vocabulary_count: u32,
}

#[derive(Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: String,
}

struct ApiError {
    status: StatusCode,
    code: &'static str,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ErrorBody {
                error: self.code.to_string(),
            }),
        )
            .into_response()
    }
}

fn authenticate<'a>(state: &'a AppState, headers: &HeaderMap) -> Result<&'a str, ApiError> {
    let header = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .ok_or(ApiError {
            status: StatusCode::UNAUTHORIZED,
            code: "missing_authorization",
        })?;
    state
        .config
        .tokens
        .verify_authorization_header(header)
        .ok_or(ApiError {
            status: StatusCode::UNAUTHORIZED,
            code: "invalid_device_token",
        })
}

async fn handle_healthz() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".into(),
        service: "local-dictation-gateway".into(),
        version: env!("CARGO_PKG_VERSION").into(),
    })
}

async fn handle_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<StatusResponse>, ApiError> {
    let device_id = authenticate(&state, &headers)?;
    let (vocabulary_revision, vocabulary_count) =
        state.vocab.summary().map_err(|code| ApiError {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code,
        })?;
    Ok(Json(StatusResponse {
        status: "ok".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        device_id: device_id.to_string(),
        asr_ready: state.config.batch_asr_configured(),
        cleanup_ready: false,
        cleanup_configured: state.config.cleanup_configured(),
        asr_model: state.config.batch_asr_model().to_owned(),
        realtime_asr_model: state.config.openai_realtime_asr_model.clone(),
        cleanup_model: String::new(),
        vocabulary_revision,
        vocabulary_count,
    }))
}

#[derive(Default, Deserialize)]
struct VocabularyQuery {
    #[serde(default)]
    since_revision: i64,
}

async fn handle_get_vocabulary(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<VocabularyQuery>,
) -> Result<Json<VocabularySyncResponse>, ApiError> {
    let _device_id = authenticate(&state, &headers)?;
    let response = state
        .vocab
        .list_since(query.since_revision)
        .map_err(|code| ApiError {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code,
        })?;
    Ok(Json(response))
}

async fn handle_sync_vocabulary(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(payload): Json<VocabularySyncRequest>,
) -> Result<Json<VocabularySyncResponse>, ApiError> {
    let device_id = authenticate(&state, &headers)?;
    let response = state.vocab.sync(device_id, payload).map_err(|code| {
        let status = match code {
            "vocabulary_sync_batch_too_large" | "vocabulary_capacity_exceeded" => {
                StatusCode::PAYLOAD_TOO_LARGE
            }
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        ApiError { status, code }
    })?;
    log::info!(
        "vocabulary_sync device={} upserted={} revision={} total_active={}",
        device_id,
        response.upserted,
        response.revision,
        response.total_active
    );
    Ok(Json(response))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DictateMetadata {
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default = "default_true")]
    pub cleanup_enabled: bool,
    #[serde(default)]
    pub strength: CleanupStrength,
    #[serde(default = "default_true")]
    pub natural_paragraphs: bool,
    #[serde(default)]
    pub hint_terms: Vec<String>,
}

fn default_true() -> bool {
    true
}

impl Default for DictateMetadata {
    fn default() -> Self {
        Self {
            language: None,
            cleanup_enabled: true,
            strength: CleanupStrength::Light,
            natural_paragraphs: true,
            hint_terms: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DictateResponse {
    pub raw_text: String,
    pub formatted_text: String,
    pub cleanup_applied: bool,
    pub fallback_reason: Option<String>,
    pub asr_ms: u64,
    pub cleanup_ms: u64,
    pub vocabulary_revision: i64,
}

async fn handle_dictate(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Json<DictateResponse>, ApiError> {
    let device_id = authenticate(&state, &headers)?.to_string();
    if !state.config.batch_asr_configured() {
        return Err(ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "asr_not_configured",
        });
    }

    let mut audio_bytes: Option<Vec<u8>> = None;
    let mut upload_name: Option<String> = None;
    let mut upload_content_type: Option<String> = None;
    let mut meta = DictateMetadata::default();

    while let Some(field) = multipart.next_field().await.map_err(|_| ApiError {
        status: StatusCode::BAD_REQUEST,
        code: "invalid_multipart_payload",
    })? {
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "audio" | "file" => {
                upload_name = field.file_name().map(str::to_string);
                upload_content_type = field.content_type().map(str::to_string);
                let data = field.bytes().await.map_err(|_| ApiError {
                    status: StatusCode::PAYLOAD_TOO_LARGE,
                    code: "audio_too_large",
                })?;
                if data.len() > state.config.max_audio_bytes {
                    return Err(ApiError {
                        status: StatusCode::PAYLOAD_TOO_LARGE,
                        code: "audio_too_large",
                    });
                }
                audio_bytes = Some(data.to_vec());
            }
            "metadata" => {
                let text = field.text().await.map_err(|_| ApiError {
                    status: StatusCode::BAD_REQUEST,
                    code: "invalid_metadata_field",
                })?;
                if text.len() > 65_536 {
                    return Err(ApiError {
                        status: StatusCode::BAD_REQUEST,
                        code: "metadata_too_large",
                    });
                }
                meta = serde_json::from_str(&text).map_err(|_| ApiError {
                    status: StatusCode::BAD_REQUEST,
                    code: "invalid_metadata_json",
                })?;
            }
            "language" => {
                if let Ok(val) = field.text().await {
                    meta.language = Some(val);
                }
            }
            "cleanup_enabled" => {
                if let Ok(val) = field.text().await {
                    meta.cleanup_enabled = matches!(
                        val.trim().to_ascii_lowercase().as_str(),
                        "1" | "true" | "yes" | "on"
                    );
                }
            }
            "strength" => {
                if let Ok(val) = field.text().await {
                    meta.strength = match val.trim().to_ascii_lowercase().as_str() {
                        "faithful" => CleanupStrength::Faithful,
                        "clear" => CleanupStrength::Clear,
                        _ => CleanupStrength::Light,
                    };
                }
            }
            "natural_paragraphs" => {
                if let Ok(val) = field.text().await {
                    meta.natural_paragraphs = !matches!(
                        val.trim().to_ascii_lowercase().as_str(),
                        "0" | "false" | "no" | "off"
                    );
                }
            }
            "hint_terms" => {
                if let Ok(val) = field.text().await {
                    if let Ok(parsed) = serde_json::from_str::<Vec<String>>(&val) {
                        meta.hint_terms.extend(parsed);
                    } else {
                        meta.hint_terms.extend(
                            val.split(',')
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string),
                        );
                    }
                }
            }
            _ => {}
        }
    }

    let raw_audio = audio_bytes.ok_or(ApiError {
        status: StatusCode::BAD_REQUEST,
        code: "missing_audio_field",
    })?;
    let audio_len = raw_audio.len();
    let audio_payload = AudioPayload::validate(
        raw_audio,
        upload_name.as_deref(),
        upload_content_type.as_deref(),
        state.config.max_audio_bytes,
    )
    .map_err(|code| ApiError {
        status: if code == "audio_too_large" {
            StatusCode::PAYLOAD_TOO_LARGE
        } else {
            StatusCode::BAD_REQUEST
        },
        code,
    })?;

    let context = DictateContext::new(&state, device_id, meta);

    let asr_started = Instant::now();
    let (raw_text, provider) = batch_asr::transcribe(&state, &context, audio_payload)
        .await
        .map_err(|code| {
            log::warn!(
                "dictate_asr_failed device={} audio_bytes={} reason={}",
                context.device_id,
                audio_len,
                code
            );
            ApiError {
                status: match code {
                    "asr_routed_pcm_wav_required" => StatusCode::BAD_REQUEST,
                    "openai_monthly_budget_exhausted" => StatusCode::TOO_MANY_REQUESTS,
                    _ => StatusCode::BAD_GATEWAY,
                },
                code,
            }
        })?;
    let asr_ms = asr_started.elapsed().as_millis().min(u64::MAX as u128) as u64;

    log::info!(
        "dictate_ok device={} audio_bytes={} asr_ms={} provider={provider}",
        context.device_id,
        audio_len,
        asr_ms
    );
    let mut response = DictateResponse::recognition(raw_text, asr_ms, context.vocabulary_revision);
    response.report_legacy_cleanup(context.meta.cleanup_enabled);
    Ok(Json(response))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CleanupRequest {
    raw_text: String,
    #[serde(default)]
    strength: CleanupStrength,
    #[serde(default = "default_true")]
    natural_paragraphs: bool,
    #[serde(default)]
    hint_terms: Vec<String>,
}

async fn handle_cleanup(
    State(state): State<Arc<AppState>>,
    request: Request,
) -> Result<Json<DictateResponse>, ApiError> {
    let device_id = authenticate(&state, request.headers())?;
    let Json(payload) = Json::<CleanupRequest>::from_request(request, &state)
        .await
        .map_err(|error| {
            if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                cleanup_payload_too_large()
            } else {
                ApiError {
                    status: StatusCode::BAD_REQUEST,
                    code: "invalid_cleanup_payload",
                }
            }
        })?;
    if payload.raw_text.len() > MAX_CLEANUP_RAW_BYTES {
        return Err(cleanup_payload_too_large());
    }
    let revision = state.vocab.summary().map(|(rev, _)| rev).unwrap_or(0);
    let mut response = DictateResponse::recognition(payload.raw_text, 0, revision);
    response
        .apply_cleanup(
            &state,
            device_id,
            payload.strength,
            payload.natural_paragraphs,
            &payload.hint_terms,
        )
        .await;
    Ok(Json(response))
}

fn cleanup_payload_too_large() -> ApiError {
    ApiError {
        status: StatusCode::PAYLOAD_TOO_LARGE,
        code: "cleanup_payload_too_large",
    }
}

#[derive(Deserialize)]
pub struct NoteCleanupRequest {
    raw_text: String,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    hint_terms: Option<Vec<String>>,
    #[serde(default)]
    duration_ms: Option<u64>,
    #[serde(default)]
    recorded_at: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NoteCleanupResponse {
    pub title: String,
    pub faithful_markdown: String,
    pub ai_notes_markdown: String,
    pub provider: String,
    pub model: String,
    pub cleanup_ms: u64,
    pub fallback_used: bool,
    pub fallback_reason: Option<String>,
}

async fn handle_note_cleanup(
    State(state): State<Arc<AppState>>,
    request: Request,
) -> Result<Json<NoteCleanupResponse>, ApiError> {
    let device_id = authenticate(&state, request.headers())?.to_string();
    let Json(payload) = Json::<NoteCleanupRequest>::from_request(request, &state)
        .await
        .map_err(|error| {
            if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                note_cleanup_payload_too_large()
            } else {
                ApiError {
                    status: StatusCode::BAD_REQUEST,
                    code: "invalid_note_cleanup_payload",
                }
            }
        })?;
    if payload.raw_text.len() > MAX_NOTE_CLEANUP_RAW_BYTES {
        return Err(note_cleanup_payload_too_large());
    }
    if payload.raw_text.trim().is_empty() {
        return Err(ApiError {
            status: StatusCode::BAD_REQUEST,
            code: "empty_note_raw_text",
        });
    }
    Ok(Json(apply_note_cleanup(&state, &device_id, payload).await))
}

fn note_cleanup_payload_too_large() -> ApiError {
    ApiError {
        status: StatusCode::PAYLOAD_TOO_LARGE,
        code: "note_cleanup_payload_too_large",
    }
}

async fn apply_note_cleanup(
    state: &AppState,
    device_id: &str,
    payload: NoteCleanupRequest,
) -> NoteCleanupResponse {
    let model = state
        .config
        .openai_cleanup_model
        .clone()
        .unwrap_or_default();
    let provider = if state.config.cleanup_configured() {
        "openai".to_string()
    } else {
        String::new()
    };
    let fallback =
        |reason: &str, cleanup_ms: u64, provider: String, model: String| NoteCleanupResponse {
            title: note_policy::fallback_title(&payload.raw_text),
            faithful_markdown: payload.raw_text.clone(),
            ai_notes_markdown: String::new(),
            provider,
            model,
            cleanup_ms,
            fallback_used: true,
            fallback_reason: Some(reason.into()),
        };

    if !state.config.cleanup_configured() {
        log::info!(
            "note_cleanup_fallback device={device_id} cleanup_ms=0 reason=cleanup_not_configured raw_bytes={}",
            payload.raw_text.len()
        );
        return fallback("cleanup_not_configured", 0, provider, model);
    }

    let (Some(api_key), Some(cleanup_model)) = (
        state.config.openai_api_key.as_ref(),
        state.config.openai_cleanup_model.as_deref(),
    ) else {
        return fallback("cleanup_not_configured", 0, provider, model);
    };

    let hint_terms = payload.hint_terms.clone().unwrap_or_default();
    let terms = state
        .vocab
        .select_cleanup_terms(&payload.raw_text, &hint_terms, 48);
    let language = note_cleanup::sanitize_note_language(payload.language.as_deref());
    let recorded_at = note_cleanup::sanitize_recorded_at(payload.recorded_at.as_deref());
    let reserve_budget = |micros| state.reserve_openai(micros);
    let cleanup_started = Instant::now();
    let cleanup_result = note_cleanup::cleanup_note_openai(
        &state.http,
        note_cleanup::OpenAiNoteCleanupRequest {
            base_url: &state.config.openai_base_url,
            api_key,
            model: cleanup_model,
            raw: &payload.raw_text,
            language: language.as_deref(),
            terms: &terms,
            duration_ms: payload.duration_ms,
            recorded_at: recorded_at.as_deref(),
            timeout_ms: state.config.note_cleanup_timeout_ms,
            service_tier: &state.config.openai_cleanup_service_tier,
            reserve_budget: state
                .config
                .openai_monthly_budget
                .as_ref()
                .map(|_| &reserve_budget as &(dyn Fn(u64) -> Result<(), &'static str> + Sync)),
        },
    )
    .await;
    let cleanup_ms = cleanup_started.elapsed().as_millis().min(u64::MAX as u128) as u64;

    match cleanup_result {
        Ok(parsed) => {
            log::info!(
                "note_cleanup_ok device={device_id} cleanup_ms={cleanup_ms} raw_bytes={}",
                payload.raw_text.len()
            );
            NoteCleanupResponse {
                title: parsed.title,
                faithful_markdown: parsed.faithful_markdown,
                ai_notes_markdown: parsed.ai_notes_markdown,
                provider,
                model,
                cleanup_ms,
                fallback_used: false,
                fallback_reason: None,
            }
        }
        Err(reason) => {
            log::warn!(
                "note_cleanup_fallback device={device_id} cleanup_ms={cleanup_ms} reason={reason} raw_bytes={}",
                payload.raw_text.len()
            );
            fallback(reason, cleanup_ms, provider, model)
        }
    }
}

struct DictateContext {
    device_id: String,
    meta: DictateMetadata,
    prompt_terms: Vec<String>,
    vocabulary_revision: i64,
}

impl DictateContext {
    fn new(state: &AppState, device_id: String, meta: DictateMetadata) -> Self {
        Self {
            prompt_terms: state.vocab.select_prompt_terms(&meta.hint_terms, 64),
            vocabulary_revision: state.vocab.summary().map(|(rev, _)| rev).unwrap_or(0),
            device_id,
            meta,
        }
    }
}

impl DictateResponse {
    fn recognition(raw_text: String, asr_ms: u64, vocabulary_revision: i64) -> Self {
        Self {
            formatted_text: raw_text.clone(),
            raw_text,
            cleanup_applied: false,
            fallback_reason: None,
            asr_ms,
            cleanup_ms: 0,
            vocabulary_revision,
        }
    }

    fn report_legacy_cleanup(&mut self, requested: bool) {
        if requested && !self.raw_text.trim().is_empty() {
            self.fallback_reason = Some("cleanup_not_configured".into());
        }
    }

    async fn apply_cleanup(
        &mut self,
        state: &AppState,
        device_id: &str,
        strength: CleanupStrength,
        natural_paragraphs: bool,
        hint_terms: &[String],
    ) {
        if self.raw_text.trim().is_empty() {
            return;
        }
        if self.raw_text.len() > MAX_CLEANUP_RAW_BYTES {
            self.fallback_reason = Some("cleanup_payload_too_large".into());
            return;
        }
        if !state.config.cleanup_configured() {
            self.fallback_reason = Some("cleanup_not_configured".into());
            return;
        }
        if policy::short_utterance_fast_path_for_strength(
            match strength {
                CleanupStrength::Faithful => "faithful",
                CleanupStrength::Light => "light",
                CleanupStrength::Clear => "clear",
            },
            &self.raw_text,
        ) {
            self.cleanup_ms = 0;
            self.fallback_reason = Some("short_utterance_fast_path".into());
            log::info!(
                "dictate_cleanup_skip device={device_id} cleanup_ms=0 reason=short_utterance_fast_path"
            );
            return;
        }

        let (Some(api_key), Some(model)) = (
            state.config.openai_api_key.as_ref(),
            state.config.openai_cleanup_model.as_deref(),
        ) else {
            self.fallback_reason = Some("cleanup_not_configured".into());
            return;
        };

        let cleanup_started = Instant::now();
        let terms = state
            .vocab
            .select_cleanup_terms(&self.raw_text, hint_terms, 48);
        let reserve_budget = |micros| state.reserve_openai(micros);
        let cleanup_result =
            upstream::cleanup_openai(
                &state.http,
                upstream::OpenAiCleanupRequest {
                    base_url: &state.config.openai_base_url,
                    api_key,
                    model,
                    raw: &self.raw_text,
                    strength,
                    natural_paragraphs,
                    terms: &terms,
                    max_budget_ms: state.config.cleanup_timeout_ms,
                    service_tier: &state.config.openai_cleanup_service_tier,
                    reserve_budget: state.config.openai_monthly_budget.as_ref().map(|_| {
                        &reserve_budget as &(dyn Fn(u64) -> Result<(), &'static str> + Sync)
                    }),
                },
            )
            .await;
        self.cleanup_ms = cleanup_started.elapsed().as_millis().min(u64::MAX as u128) as u64;

        match cleanup_result {
            Ok(formatted_text) => {
                log::info!(
                    "dictate_cleanup_ok device={device_id} cleanup_ms={}",
                    self.cleanup_ms
                );
                self.formatted_text = formatted_text;
                self.cleanup_applied = true;
            }
            Err(reason) => {
                log::warn!(
                    "dictate_cleanup_fallback device={device_id} cleanup_ms={} reason={reason}",
                    self.cleanup_ms
                );
                self.fallback_reason = Some(reason.into());
            }
        }
    }
}

#[cfg(test)]
mod monthly_gateway_tests {
    use super::*;
    use axum::routing::any;
    use futures_util::{SinkExt, StreamExt};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

    #[tokio::test]
    async fn exhausted_shared_budget_blocks_all_openai_egress() {
        let calls = Arc::new(AtomicUsize::new(0));
        let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_address = upstream_listener.local_addr().unwrap();
        let observed = Arc::clone(&calls);
        let upstream = Router::new().fallback(any(move || async move {
            observed.fetch_add(1, Ordering::Relaxed);
            StatusCode::INTERNAL_SERVER_ERROR
        }));
        tokio::spawn(async move { axum::serve(upstream_listener, upstream).await.unwrap() });

        let token = "qsgw_monthly_budget_test";
        let registry = TokenRegistry::parse(&format!("desktop={token}")).unwrap();
        let state = AppState::new(
            GatewayConfig {
                bind_addr: "127.0.0.1:0".into(),
                db_path: ":memory:".into(),
                tokens: registry,
                openai_api_key: SecretString::new("fake-openai-key"),
                openai_base_url: format!("http://{upstream_address}/v1"),
                openai_asr_model: DEFAULT_OPENAI_ASR_MODEL.into(),
                openai_realtime_asr_model: Some(DEFAULT_OPENAI_REALTIME_ASR_MODEL.into()),
                openai_cleanup_model: Some(DEFAULT_OPENAI_CLEANUP_MODEL.into()),
                openai_cleanup_service_tier: DEFAULT_OPENAI_CLEANUP_SERVICE_TIER.into(),
                batch_asr: None,
                openai_monthly_budget: monthly_budget::MonthlyBudget::from_values(
                    Some("0"),
                    None,
                    None,
                )
                .unwrap(),
                internal_trial: false,
                max_audio_bytes: DEFAULT_MAX_AUDIO_BYTES,
                asr_timeout_ms: DEFAULT_ASR_TIMEOUT_MS,
                cleanup_timeout_ms: DEFAULT_CLEANUP_TIMEOUT_MS,
                note_cleanup_timeout_ms: DEFAULT_NOTE_CLEANUP_TIMEOUT_MS,
            },
            VocabularyStore::open_in_memory().unwrap(),
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway_address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let batch = http
            .post(format!("http://{gateway_address}/v1/dictate"))
            .bearer_auth(token)
            .multipart(
                reqwest::multipart::Form::new().part(
                    "audio",
                    reqwest::multipart::Part::bytes(experiment::pcm_to_wav(
                        &[0x12, 0x00].repeat(2400),
                    ))
                    .file_name("synthetic.wav")
                    .mime_str("audio/wav")
                    .unwrap(),
                ),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(batch.status(), StatusCode::TOO_MANY_REQUESTS);

        let cleanup = http
            .post(format!("http://{gateway_address}/v1/cleanup"))
            .bearer_auth(token)
            .json(&serde_json::json!({"raw_text": "Synthetic cleanup input for budget."}))
            .send()
            .await
            .unwrap()
            .json::<DictateResponse>()
            .await
            .unwrap();
        assert_eq!(
            cleanup.fallback_reason.as_deref(),
            Some("openai_monthly_budget_exhausted")
        );
        assert_eq!(cleanup.formatted_text, cleanup.raw_text);

        let mut request = format!("ws://{gateway_address}/v1/dictate/stream")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        socket
            .send(Message::Text(r#"{"cleanup_enabled":false}"#.into()))
            .await
            .unwrap();
        let ready = socket.next().await.unwrap().unwrap();
        assert!(ready.to_text().unwrap().contains("ready"));
        socket
            .send(Message::Binary([1u8, 0].repeat(2400).into()))
            .await
            .unwrap();
        let end = tokio::time::timeout(Duration::from_secs(2), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(end
            .to_text()
            .unwrap()
            .contains("openai_monthly_budget_exhausted"));
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }
}

#[cfg(test)]
mod cleanup_trial_decoupling_tests {
    use super::*;

    #[test]
    fn internal_trial_keeps_cleanup_unless_explicitly_disabled() {
        assert_eq!(
            cleanup_model_from_trial(true, false, "gpt-6-luna").as_deref(),
            Some("gpt-6-luna")
        );
        assert_eq!(cleanup_model_from_trial(true, true, "gpt-6-luna"), None);
        assert_eq!(
            cleanup_model_from_trial(false, true, "gpt-6-luna").as_deref(),
            Some("gpt-6-luna")
        );
        assert_eq!(cleanup_model_from_trial(false, false, "  "), None);
    }

    #[test]
    fn cleanup_service_tier_defaults_to_fast_and_accepts_known_values() {
        assert_eq!(parse_cleanup_service_tier(None).as_deref(), Ok("fast"));
        assert_eq!(parse_cleanup_service_tier(Some("")).as_deref(), Ok("fast"));
        assert_eq!(
            parse_cleanup_service_tier(Some(" default ")).as_deref(),
            Ok("default")
        );
        assert_eq!(
            parse_cleanup_service_tier(Some("priority")).as_deref(),
            Ok("priority")
        );
        assert!(parse_cleanup_service_tier(Some("flex")).is_err());
    }

    #[test]
    fn cleanup_configured_ignores_internal_trial_flag() {
        let registry = TokenRegistry::parse("desktop=qsgw_desktop_test_token_12345").unwrap();
        let config = GatewayConfig {
            bind_addr: "127.0.0.1:0".into(),
            db_path: ":memory:".into(),
            tokens: registry,
            openai_api_key: SecretString::new("fake-openai-key"),
            openai_base_url: DEFAULT_OPENAI_BASE_URL.into(),
            openai_asr_model: DEFAULT_OPENAI_ASR_MODEL.into(),
            openai_realtime_asr_model: Some(DEFAULT_OPENAI_REALTIME_ASR_MODEL.into()),
            openai_cleanup_model: Some(DEFAULT_OPENAI_CLEANUP_MODEL.into()),
            openai_cleanup_service_tier: DEFAULT_OPENAI_CLEANUP_SERVICE_TIER.into(),
            batch_asr: None,
            openai_monthly_budget: None,
            internal_trial: true,
            max_audio_bytes: DEFAULT_MAX_AUDIO_BYTES,
            asr_timeout_ms: DEFAULT_ASR_TIMEOUT_MS,
            cleanup_timeout_ms: DEFAULT_CLEANUP_TIMEOUT_MS,
            note_cleanup_timeout_ms: DEFAULT_NOTE_CLEANUP_TIMEOUT_MS,
        };
        assert!(config.cleanup_configured());
    }
}
