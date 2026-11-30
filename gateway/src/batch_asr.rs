use crate::auth::SecretString;
use crate::upstream::{self, AudioPayload, OpenAiAsrRequest};
use crate::vocab::VocabularyStore;
use crate::{AppState, DictateContext, DEFAULT_OPENAI_ASR_MODEL, DEFAULT_OPENAI_BASE_URL};
use std::future::Future;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const CLOUDFLARE_MODEL: &str = "@cf/openai/whisper-large-v3-turbo";
const DEFAULT_CLOUDFLARE_DAILY_SECONDS: i64 = 12_000;
const DEFAULT_OPENAI_BUDGET_CENTS: i64 = 5_000;
const OPENAI_MICRODOLLARS_PER_SECOND: i64 = 75;
const MAX_ROUTED_TIMEOUT: Duration = Duration::from_secs(11);
const MAX_PRIMARY_TIMEOUT: Duration = Duration::from_millis(5_500);
const MAX_OPENAI_TIMEOUT: Duration = Duration::from_millis(3_500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Provider {
    Cloudflare,
    OpenAi,
    DeepSeek,
}

impl Provider {
    fn name(self) -> &'static str {
        match self {
            Self::Cloudflare => "cloudflare",
            Self::OpenAi => "openai",
            Self::DeepSeek => "deepseek",
        }
    }
}

pub struct BatchAsrConfig {
    cloudflare_url: String,
    cloudflare_key: SecretString,
    deepseek_key: SecretString,
    cloudflare_daily_seconds: i64,
    openai_budget_micros: i64,
}

impl BatchAsrConfig {
    pub(crate) fn from_env() -> Result<Option<Self>, String> {
        match std::env::var("GATEWAY_BATCH_ASR_MODE").as_deref() {
            Err(std::env::VarError::NotPresent) | Ok("" | "openai") => return Ok(None),
            Ok("cloudflare_first") => {}
            _ => return Err("invalid GATEWAY_BATCH_ASR_MODE".into()),
        }
        let account = std::env::var("CLOUDFLARE_ACCOUNT_ID").unwrap_or_default();
        if account.len() != 32 || !account.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("invalid CLOUDFLARE_ACCOUNT_ID for cloudflare_first".into());
        }
        Ok(Some(Self {
            cloudflare_url: format!(
                "https://api.cloudflare.com/client/v4/accounts/{account}/ai/run/{CLOUDFLARE_MODEL}"
            ),
            cloudflare_key: secret_from_env("CLOUDFLARE_API_TOKEN")?,
            deepseek_key: secret_from_env("DEEPSEEK_API_KEY")?,
            cloudflare_daily_seconds: limit_from_env(
                "GATEWAY_CLOUDFLARE_DAILY_SECONDS",
                DEFAULT_CLOUDFLARE_DAILY_SECONDS,
            )?,
            openai_budget_micros: limit_from_env(
                "GATEWAY_OPENAI_BATCH_BUDGET_CENTS",
                DEFAULT_OPENAI_BUDGET_CENTS,
            )? * 10_000,
        }))
    }

    pub(crate) fn validate_openai(&self, config: &crate::GatewayConfig) -> Result<(), String> {
        if self.openai_budget_micros > 0
            && (config.openai_api_key.is_none()
                || config.openai_asr_model != DEFAULT_OPENAI_ASR_MODEL
                || config.openai_base_url.trim_end_matches('/') != DEFAULT_OPENAI_BASE_URL)
        {
            return Err("budgeted batch fallback requires official OpenAI gpt-transcribe".into());
        }
        Ok(())
    }
}

fn secret_from_env(name: &str) -> Result<SecretString, String> {
    std::env::var(name)
        .ok()
        .and_then(SecretString::new)
        .ok_or_else(|| format!("missing or invalid {name} for cloudflare_first"))
}

fn limit_from_env(name: &str, maximum: i64) -> Result<i64, String> {
    match std::env::var(name) {
        Err(std::env::VarError::NotPresent) => Ok(maximum),
        Ok(value) => value
            .parse::<i64>()
            .ok()
            .filter(|&limit| (0..=maximum).contains(&limit))
            .ok_or_else(|| format!("{name} must be between 0 and {maximum}")),
        Err(_) => Err(format!("invalid {name}")),
    }
}

pub(crate) async fn transcribe(
    state: &AppState,
    context: &DictateContext,
    audio: AudioPayload,
) -> Result<(String, &'static str), &'static str> {
    let Some(routing) = &state.config.batch_asr else {
        let text = transcribe_openai(state, context, audio, state.config.asr_timeout_ms).await?;
        return Ok((text, "openai"));
    };
    let seconds = wav_seconds(&audio.bytes).ok_or("asr_routed_pcm_wav_required")?;
    let day = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "asr_clock_invalid")?
        .as_secs() as i64
        / 86_400;
    let total = Duration::from_millis(state.config.asr_timeout_ms).min(MAX_ROUTED_TIMEOUT);
    route_batch(
        &state.vocab,
        routing,
        day,
        seconds,
        total,
        |provider, timeout| {
            let audio = &audio;
            async move {
                match provider {
                    Provider::Cloudflare => {
                        upstream::transcribe_cloudflare(
                            &state.http,
                            &routing.cloudflare_url,
                            &routing.cloudflare_key,
                            audio,
                            context.meta.language.as_deref(),
                            &context.prompt_terms,
                            timeout,
                        )
                        .await
                    }
                    Provider::OpenAi => {
                        transcribe_openai(state, context, audio.clone(), timeout.as_millis() as u64)
                            .await
                    }
                    Provider::DeepSeek => {
                        upstream::transcribe_deepseek(
                            &state.http,
                            &routing.deepseek_key,
                            audio.clone(),
                            timeout,
                        )
                        .await
                    }
                }
            }
        },
    )
    .await
    .map(|(text, provider)| (text, provider.name()))
}

async fn route_batch<F, Fut>(
    usage: &VocabularyStore,
    routing: &BatchAsrConfig,
    day: i64,
    seconds: i64,
    total: Duration,
    mut send: F,
) -> Result<(String, Provider), &'static str>
where
    F: FnMut(Provider, Duration) -> Fut,
    Fut: Future<Output = Result<String, &'static str>>,
{
    let started = Instant::now();

    if usage.reserve_asr_usage("cloudflare", day, seconds, routing.cloudflare_daily_seconds)? {
        let timeout = total
            .saturating_sub(started.elapsed())
            .min(MAX_PRIMARY_TIMEOUT);
        match send(Provider::Cloudflare, timeout).await {
            Ok(text) => return Ok((text, Provider::Cloudflare)),
            Err(code) => {
                log::warn!("batch_asr_try_failed provider=cloudflare reason={code}");
                if code == "asr_cloudflare_daily_limit" {
                    usage.exhaust_asr_quota("cloudflare", day, routing.cloudflare_daily_seconds)?;
                }
            }
        }
    }

    let remaining = total.saturating_sub(started.elapsed());
    if remaining >= Duration::from_secs(1)
        && usage.reserve_asr_usage(
            "openai_batch",
            0,
            seconds * OPENAI_MICRODOLLARS_PER_SECOND,
            routing.openai_budget_micros,
        )?
    {
        let timeout = (remaining / 2).min(MAX_OPENAI_TIMEOUT);
        match send(Provider::OpenAi, timeout).await {
            Ok(text) => return Ok((text, Provider::OpenAi)),
            Err(code) => log::warn!("batch_asr_try_failed provider=openai reason={code}"),
        }
    }

    let timeout = total.saturating_sub(started.elapsed());
    if timeout.is_zero() {
        return Err("asr_timeout");
    }
    send(Provider::DeepSeek, timeout)
        .await
        .map(|text| (text, Provider::DeepSeek))
}

async fn transcribe_openai(
    state: &AppState,
    context: &DictateContext,
    audio: AudioPayload,
    timeout_ms: u64,
) -> Result<String, &'static str> {
    upstream::transcribe_openai(
        &state.http,
        OpenAiAsrRequest {
            base_url: &state.config.openai_base_url,
            api_key: state
                .config
                .openai_api_key
                .as_ref()
                .ok_or("asr_not_configured")?,
            model: &state.config.openai_asr_model,
            audio,
            language: context.meta.language.as_deref(),
            prompt_terms: &context.prompt_terms,
            timeout_ms,
        },
    )
    .await
}

/// The Windows batch client sends 16 kHz mono PCM16. Calculate the reservation
/// from actual sample bytes, with one verified format and one data chunk.
fn wav_seconds(audio: &[u8]) -> Option<i64> {
    const PCM_FORMAT: [u8; 16] = [1, 0, 1, 0, 128, 62, 0, 0, 0, 125, 0, 0, 2, 0, 16, 0];
    let riff_size = u32::from_le_bytes(audio.get(4..8)?.try_into().ok()?) as usize;
    if audio.get(..4)? != b"RIFF"
        || audio.get(8..12)? != b"WAVE"
        || riff_size.checked_add(8)? != audio.len()
    {
        return None;
    }
    let mut remaining = audio.get(12..)?;
    let mut has_format = false;
    let mut seconds = None;
    while !remaining.is_empty() {
        let name = remaining.get(..4)?;
        let size = u32::from_le_bytes(remaining.get(4..8)?.try_into().ok()?) as usize;
        let data = remaining.get(8..)?;
        let chunk = data.get(..size)?;
        match name {
            b"fmt " if !has_format && chunk.starts_with(&PCM_FORMAT) => has_format = true,
            b"data" if has_format && seconds.is_none() && size > 0 && size.is_multiple_of(2) => {
                seconds = Some(size.div_ceil(32_000) as i64);
            }
            b"fmt " | b"data" => return None,
            _ => {}
        }
        remaining = data.get(size.checked_add(size % 2)?..)?;
    }
    seconds
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::ready;

    fn wav(samples: u32) -> Vec<u8> {
        let bytes = samples * 2;
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + bytes).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend([1, 0, 1, 0, 128, 62, 0, 0, 0, 125, 0, 0, 2, 0, 16, 0]);
        wav.extend(b"data");
        wav.extend(bytes.to_le_bytes());
        wav.resize(44 + bytes as usize, 0);
        wav
    }

    #[test]
    fn reservation_rounds_up_and_rejects_invalid_audio_sizes_and_formats() {
        assert_eq!(wav_seconds(&wav(16_001)), Some(2));
        assert_eq!(wav_seconds(&wav(16_000)), Some(1));
        assert_eq!(wav_seconds(&wav(0)), None);
        let mut invalid = wav(4);
        invalid[24] = 0;
        assert_eq!(wav_seconds(&invalid), None);
        assert_eq!(wav_seconds(&wav(4)[..45]), None);
    }

    fn routing() -> BatchAsrConfig {
        BatchAsrConfig {
            cloudflare_url: String::new(),
            cloudflare_key: SecretString::new("mock-cloudflare").unwrap(),
            deepseek_key: SecretString::new("mock-deepseek").unwrap(),
            cloudflare_daily_seconds: 10,
            openai_budget_micros: 10 * OPENAI_MICRODOLLARS_PER_SECOND,
        }
    }

    #[tokio::test]
    async fn routes_once_per_provider_and_resets_only_the_free_pool_at_utc_midnight() {
        let usage = VocabularyStore::open_in_memory().unwrap();
        let config = routing();
        let mut calls = Vec::new();
        for (day, expected) in [
            (10, Provider::Cloudflare),
            (10, Provider::OpenAi),
            (10, Provider::DeepSeek),
            (11, Provider::Cloudflare),
            (11, Provider::DeepSeek),
        ] {
            calls.clear();
            let (_, chosen) = route_batch(
                &usage,
                &config,
                day,
                10,
                MAX_ROUTED_TIMEOUT,
                |provider, timeout| {
                    assert!(timeout <= MAX_ROUTED_TIMEOUT);
                    calls.push(provider);
                    ready(Ok("test".to_owned()))
                },
            )
            .await
            .unwrap();
            assert_eq!(chosen, expected);
            assert_eq!(calls, [expected]);
        }
    }

    #[tokio::test]
    async fn upstream_failures_fall_back_in_order_and_keep_the_cost_reservation() {
        let usage = VocabularyStore::open_in_memory().unwrap();
        let config = routing();
        let mut calls = Vec::new();
        let (_, chosen) = route_batch(
            &usage,
            &config,
            10,
            10,
            MAX_ROUTED_TIMEOUT,
            |provider, _| {
                calls.push(provider);
                ready(if provider == Provider::DeepSeek {
                    Ok("test".to_owned())
                } else {
                    Err("asr_upstream_error")
                })
            },
        )
        .await
        .unwrap();
        assert_eq!(chosen, Provider::DeepSeek);
        assert_eq!(
            calls,
            [Provider::Cloudflare, Provider::OpenAi, Provider::DeepSeek]
        );
        assert!(!usage
            .reserve_asr_usage("openai_batch", 0, 1, config.openai_budget_micros)
            .unwrap());
    }

    #[tokio::test]
    async fn provider_reports_free_pool_exhaustion_before_the_local_count() {
        let usage = VocabularyStore::open_in_memory().unwrap();
        let config = routing();
        let mut calls = Vec::new();
        for day in [10, 10, 11] {
            route_batch(
                &usage,
                &config,
                day,
                1,
                MAX_ROUTED_TIMEOUT,
                |provider, _| {
                    calls.push(provider);
                    ready(if provider == Provider::Cloudflare {
                        Err("asr_cloudflare_daily_limit")
                    } else {
                        Ok("test".to_owned())
                    })
                },
            )
            .await
            .unwrap();
        }
        assert_eq!(
            calls,
            [
                Provider::Cloudflare,
                Provider::OpenAi,
                Provider::OpenAi,
                Provider::Cloudflare,
                Provider::OpenAi
            ]
        );
    }

    #[test]
    fn concurrent_reservations_share_a_persistent_limit() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let db =
            std::env::temp_dir().join(format!("qingshu-budget-{}-{stamp}.db", std::process::id()));
        let first = VocabularyStore::open(&db).unwrap();
        let second = VocabularyStore::open(&db).unwrap();
        let accepted = std::thread::scope(|scope| {
            let a =
                scope.spawn(move || first.reserve_asr_usage("openai_batch", 0, 60, 100).unwrap());
            let b = scope.spawn(move || {
                second
                    .reserve_asr_usage("openai_batch", 0, 60, 100)
                    .unwrap()
            });
            [a.join().unwrap(), b.join().unwrap()]
        });
        assert_eq!(accepted.into_iter().filter(|&ok| ok).count(), 1);
        let reopened = VocabularyStore::open(&db).unwrap();
        assert!(!reopened
            .reserve_asr_usage("openai_batch", 0, 41, 100)
            .unwrap());
        assert!(reopened
            .reserve_asr_usage("openai_batch", 0, 40, 100)
            .unwrap());
        drop(reopened);
        std::fs::remove_file(db).unwrap();
    }
}
