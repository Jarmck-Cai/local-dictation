use crate::auth::SecretString;
use crate::monthly_budget::EXHAUSTED;
use crate::upstream::{self, AudioPayload, OpenAiAsrRequest, ReserveOpenAiBudget};
use crate::vocab::VocabularyStore;
use crate::{AppState, DictateContext, DEFAULT_OPENAI_ASR_MODEL, DEFAULT_OPENAI_BASE_URL};
use std::future::Future;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::{timeout, timeout_at, Instant};

pub const CLOUDFLARE_MODEL: &str = "@cf/openai/whisper-large-v3-turbo";
const DEFAULT_CLOUDFLARE_DAILY_SECONDS: i64 = 12_000;
const DEFAULT_OPENAI_BUDGET_CENTS: i64 = 5_000;
const OPENAI_MICRODOLLARS_PER_SECOND: i64 = 75;
const MAX_ROUTED_TIMEOUT: Duration = Duration::from_secs(11);
const MAX_PRIMARY_TIMEOUT: Duration = Duration::from_millis(5_500);
const MAX_OPENAI_TIMEOUT: Duration = Duration::from_millis(3_500);
const MIN_BACKUP_TIME: Duration = Duration::from_secs(1);

#[derive(Clone, Copy)]
pub(crate) enum BatchPolicy {
    Standard,
    TrialInitial { cloudflare_timeout: Duration },
    TrialAfterRealtime,
}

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

#[derive(Debug, Default)]
pub(crate) struct BatchAttemptStats {
    pub(crate) last_provider: Option<&'static str>,
    pub(crate) openai_reserved_micros: u64,
    pub(crate) cloudflare_attempted: bool,
    pub(crate) cloudflare_failure: Option<&'static str>,
    pub(crate) openai_attempted: bool,
    pub(crate) deepseek_attempted: bool,
}

impl BatchAttemptStats {
    fn record_attempt(&mut self, provider: Provider) {
        self.last_provider = Some(provider.name());
        match provider {
            Provider::Cloudflare => self.cloudflare_attempted = true,
            Provider::OpenAi => self.openai_attempted = true,
            Provider::DeepSeek => self.deepseek_attempted = true,
        }
    }
}

struct CloudflareConfig {
    url: String,
    key: SecretString,
    daily_seconds: i64,
}

pub struct BatchAsrConfig {
    cloudflare: Option<CloudflareConfig>,
    deepseek_key: SecretString,
    openai_budget_micros: i64,
}

impl BatchAsrConfig {
    #[cfg(test)]
    pub(crate) fn with_mock_cloudflare(endpoint: String) -> Self {
        Self {
            cloudflare: Some(CloudflareConfig {
                url: endpoint,
                key: SecretString::new("mock-cloudflare").unwrap(),
                daily_seconds: 60,
            }),
            ..Self::with_mock_openai_first()
        }
    }

    #[cfg(test)]
    pub(crate) fn with_mock_openai_first() -> Self {
        Self {
            cloudflare: None,
            deepseek_key: SecretString::new("unused-mock-key").unwrap(),
            openai_budget_micros: 0,
        }
    }

    pub(crate) fn from_env() -> Result<Option<Self>, String> {
        let cloudflare = match std::env::var("GATEWAY_BATCH_ASR_MODE").as_deref() {
            Err(std::env::VarError::NotPresent) | Ok("" | "openai") => return Ok(None),
            Ok("openai_first") => None,
            Ok("cloudflare_first") => Some(CloudflareConfig::from_env()?),
            _ => return Err("invalid GATEWAY_BATCH_ASR_MODE".into()),
        };
        Ok(Some(Self {
            cloudflare,
            deepseek_key: secret_from_env("DEEPSEEK_API_KEY")?,
            openai_budget_micros: limit_from_env(
                "GATEWAY_OPENAI_BATCH_BUDGET_CENTS",
                DEFAULT_OPENAI_BUDGET_CENTS,
            )? * 10_000,
        }))
    }

    pub(crate) fn cloudflare_enabled(&self) -> bool {
        self.cloudflare.is_some()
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

impl CloudflareConfig {
    fn from_env() -> Result<Self, String> {
        let account = std::env::var("CLOUDFLARE_ACCOUNT_ID").unwrap_or_default();
        if account.len() != 32 || !account.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("invalid CLOUDFLARE_ACCOUNT_ID for cloudflare_first".into());
        }
        Ok(Self {
            url: format!(
                "https://api.cloudflare.com/client/v4/accounts/{account}/ai/run/{CLOUDFLARE_MODEL}"
            ),
            key: secret_from_env("CLOUDFLARE_API_TOKEN")?,
            daily_seconds: limit_from_env(
                "GATEWAY_CLOUDFLARE_DAILY_SECONDS",
                DEFAULT_CLOUDFLARE_DAILY_SECONDS,
            )?,
        })
    }
}

fn secret_from_env(name: &str) -> Result<SecretString, String> {
    std::env::var(name)
        .ok()
        .and_then(SecretString::new)
        .ok_or_else(|| format!("missing or invalid {name} for routed batch ASR"))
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
    transcribe_observed(
        state,
        context,
        audio,
        None,
        BatchPolicy::Standard,
        &mut BatchAttemptStats::default(),
    )
    .await
}

pub(crate) async fn transcribe_observed(
    state: &AppState,
    context: &DictateContext,
    audio: AudioPayload,
    limit: Option<Instant>,
    policy: BatchPolicy,
    stats: &mut BatchAttemptStats,
) -> Result<(String, &'static str), &'static str> {
    let mut total = Duration::from_millis(state.config.asr_timeout_ms);
    let routing = state.config.batch_asr.as_ref();
    if routing.is_some() {
        total = total.min(MAX_ROUTED_TIMEOUT);
    }
    let now = Instant::now();
    let deadline = limit.map_or(now + total, |limit| limit.min(now + total));
    if deadline <= now {
        return Err("asr_timeout");
    }
    let reserve_openai = |micros| state.reserve_openai(micros);
    let monthly_reservation = state
        .config
        .openai_monthly_budget
        .as_ref()
        .map(|_| &reserve_openai as &ReserveOpenAiBudget<'_>);

    let attempt = async {
        let Some(routing) = routing else {
            if matches!(policy, BatchPolicy::TrialAfterRealtime) {
                return Err("asr_not_configured");
            }
            if let Some(reserve) = monthly_reservation {
                let cost = openai_monthly_cost(&audio.bytes)?;
                reserve(cost)?;
                stats.openai_reserved_micros = cost;
            }
            let timeout = deadline.saturating_duration_since(Instant::now());
            if timeout.is_zero() {
                return Err("asr_timeout");
            }
            stats.record_attempt(Provider::OpenAi);
            let text = transcribe_openai(state, context, audio, timeout.as_millis() as u64).await?;
            return Ok((text, Provider::OpenAi));
        };
        let seconds = wav_seconds(&audio.bytes).ok_or("asr_routed_pcm_wav_required")?;
        let day = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "asr_clock_invalid")?
            .as_secs() as i64
            / 86_400;
        route_batch(
            BatchUsage {
                store: &state.vocab,
                day,
                seconds,
                monthly_reservation,
            },
            routing,
            deadline,
            policy,
            stats,
            |provider, timeout| {
                let audio = &audio;
                async move {
                    match provider {
                        Provider::Cloudflare => {
                            let cloudflare =
                                routing.cloudflare.as_ref().ok_or("asr_not_configured")?;
                            upstream::transcribe_cloudflare(
                                &state.http,
                                &cloudflare.url,
                                &cloudflare.key,
                                audio,
                                context.meta.language.as_deref(),
                                &context.prompt_terms,
                                timeout,
                            )
                            .await
                        }
                        Provider::OpenAi => {
                            transcribe_openai(
                                state,
                                context,
                                audio.clone(),
                                timeout.as_millis() as u64,
                            )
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
    };
    timeout_at(deadline, attempt)
        .await
        .map_err(|_| "asr_timeout")?
        .map(|(text, provider)| (text, provider.name()))
}

struct BatchUsage<'a> {
    store: &'a VocabularyStore,
    day: i64,
    seconds: i64,
    monthly_reservation: Option<&'a ReserveOpenAiBudget<'a>>,
}

async fn route_batch<F, Fut>(
    usage: BatchUsage<'_>,
    routing: &BatchAsrConfig,
    deadline: Instant,
    policy: BatchPolicy,
    stats: &mut BatchAttemptStats,
    mut send: F,
) -> Result<(String, Provider), &'static str>
where
    F: FnMut(Provider, Duration) -> Fut,
    Fut: Future<Output = Result<String, &'static str>>,
{
    if let Some(cloudflare) = routing.cloudflare.as_ref() {
        let max_cloudflare_timeout = match policy {
            BatchPolicy::TrialInitial { cloudflare_timeout } => cloudflare_timeout,
            _ => MAX_PRIMARY_TIMEOUT,
        };
        let allowed = deadline
            .saturating_duration_since(Instant::now())
            .min(max_cloudflare_timeout);
        if allowed.is_zero() {
            return Err("asr_timeout");
        }
        if usage.store.reserve_asr_usage(
            "cloudflare",
            usage.day,
            usage.seconds,
            cloudflare.daily_seconds,
        )? {
            stats.record_attempt(Provider::Cloudflare);
            match timeout(allowed, send(Provider::Cloudflare, allowed))
                .await
                .unwrap_or(Err("asr_timeout"))
            {
                Ok(text) => return Ok((text, Provider::Cloudflare)),
                Err(code) => {
                    stats.cloudflare_failure = Some(code);
                    log::warn!("batch_asr_try_failed provider=cloudflare reason={code}");
                    if code == "asr_cloudflare_daily_limit" {
                        usage.store.exhaust_asr_quota(
                            "cloudflare",
                            usage.day,
                            cloudflare.daily_seconds,
                        )?;
                    }
                }
            }
        }
    }

    let remaining = deadline.saturating_duration_since(Instant::now());
    let try_openai = if matches!(policy, BatchPolicy::TrialAfterRealtime) {
        // When only a single backup fits, give that time to the other provider.
        !routing.cloudflare_enabled() && remaining >= MIN_BACKUP_TIME * 2
    } else {
        remaining >= MIN_BACKUP_TIME
    };
    if try_openai {
        let cost = usage.seconds * OPENAI_MICRODOLLARS_PER_SECOND;
        let reserved = match usage.monthly_reservation {
            Some(reserve) => match reserve(cost as u64) {
                Ok(()) => true,
                Err(EXHAUSTED) => false,
                Err(code) => return Err(code),
            },
            None => usage.store.reserve_asr_usage(
                "openai_batch",
                0,
                cost,
                routing.openai_budget_micros,
            )?,
        };
        if reserved {
            stats.openai_reserved_micros = cost as u64;
            let remaining = deadline.saturating_duration_since(Instant::now());
            let timeout =
                if matches!(policy, BatchPolicy::Standard) || !routing.cloudflare_enabled() {
                    remaining / 2
                } else {
                    remaining
                }
                .min(MAX_OPENAI_TIMEOUT);
            if timeout.is_zero() {
                return Err("asr_timeout");
            }
            stats.record_attempt(Provider::OpenAi);
            match send(Provider::OpenAi, timeout).await {
                Ok(text) => return Ok((text, Provider::OpenAi)),
                Err(code) => log::warn!("batch_asr_try_failed provider=openai reason={code}"),
            }
        }
    }

    let timeout = deadline.saturating_duration_since(Instant::now());
    if timeout.is_zero() || (!matches!(policy, BatchPolicy::Standard) && timeout < MIN_BACKUP_TIME)
    {
        return Err("asr_timeout");
    }
    stats.record_attempt(Provider::DeepSeek);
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

fn openai_monthly_cost(audio: &[u8]) -> Result<u64, &'static str> {
    let seconds = wav_seconds(audio).ok_or("asr_routed_pcm_wav_required")?;
    Ok((seconds * OPENAI_MICRODOLLARS_PER_SECOND) as u64)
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

    #[test]
    fn openai_monthly_batch_reserves_each_started_audio_second() {
        assert_eq!(openai_monthly_cost(&wav(1)), Ok(75));
        assert_eq!(openai_monthly_cost(&wav(16_000)), Ok(75));
        assert_eq!(openai_monthly_cost(&wav(16_001)), Ok(150));
        assert_eq!(
            openai_monthly_cost(b"invalid"),
            Err("asr_routed_pcm_wav_required")
        );
    }

    fn routing() -> BatchAsrConfig {
        BatchAsrConfig {
            cloudflare: Some(CloudflareConfig {
                url: String::new(),
                key: SecretString::new("mock-cloudflare").unwrap(),
                daily_seconds: 10,
            }),
            openai_budget_micros: 10 * OPENAI_MICRODOLLARS_PER_SECOND,
            ..BatchAsrConfig::with_mock_openai_first()
        }
    }

    fn legacy_usage(store: &VocabularyStore, day: i64, seconds: i64) -> BatchUsage<'_> {
        BatchUsage {
            store,
            day,
            seconds,
            monthly_reservation: None,
        }
    }

    #[tokio::test]
    async fn stalled_trial_cloudflare_leaves_the_shared_deadline_for_openai() {
        let store = VocabularyStore::open_in_memory().unwrap();
        let mut calls = Vec::new();
        let mut stats = BatchAttemptStats::default();
        let deadline = Instant::now() + Duration::from_secs(2);
        let (_, provider) = route_batch(
            legacy_usage(&store, 10, 2),
            &routing(),
            deadline,
            BatchPolicy::TrialInitial {
                cloudflare_timeout: Duration::from_millis(15),
            },
            &mut stats,
            |provider, timeout| {
                calls.push((provider, timeout));
                async move {
                    match provider {
                        Provider::Cloudflare => std::future::pending().await,
                        Provider::OpenAi => Ok("fallback transcript".into()),
                        Provider::DeepSeek => panic!("OpenAI succeeded"),
                    }
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(provider, Provider::OpenAi);
        assert_eq!(calls[0], (Provider::Cloudflare, Duration::from_millis(15)));
        assert_eq!(calls[1].0, Provider::OpenAi);
        assert!(calls[1].1 > Duration::from_millis(1_200) && calls[1].1 < Duration::from_secs(2));
        assert_eq!(stats.cloudflare_failure, Some("asr_timeout"));
        assert_eq!(stats.openai_reserved_micros, 150);
        assert!(Instant::now() < deadline);
    }

    #[tokio::test]
    async fn realtime_replay_goes_to_deepseek_when_there_is_only_time_for_one_backup() {
        let store = VocabularyStore::open_in_memory().unwrap();
        let config = BatchAsrConfig::with_mock_openai_first();
        let mut stats = BatchAttemptStats::default();
        let reserve = |_| Ok(());
        let (_, provider) = route_batch(
            BatchUsage {
                monthly_reservation: Some(&reserve),
                ..legacy_usage(&store, 10, 2)
            },
            &config,
            Instant::now() + Duration::from_millis(1_750),
            BatchPolicy::TrialAfterRealtime,
            &mut stats,
            |provider, _| {
                ready(match provider {
                    Provider::DeepSeek => Ok("backup transcript".into()),
                    _ => panic!("one backup window must go to DeepSeek"),
                })
            },
        )
        .await
        .unwrap();
        assert_eq!(provider, Provider::DeepSeek);
        assert_eq!(stats.openai_reserved_micros, 0);
    }

    #[tokio::test]
    async fn openai_first_can_use_deepseek_after_openai_fails_or_has_no_budget() {
        let store = VocabularyStore::open_in_memory().unwrap();
        let config = BatchAsrConfig::with_mock_openai_first();
        for policy in [BatchPolicy::Standard, BatchPolicy::TrialAfterRealtime] {
            for budget_available in [true, false] {
                let reserve = |amount| {
                    assert_eq!(amount, 150);
                    if budget_available {
                        Ok(())
                    } else {
                        Err(EXHAUSTED)
                    }
                };
                let mut stats = BatchAttemptStats::default();
                let mut calls = Vec::new();
                let (_, provider) = route_batch(
                    BatchUsage {
                        monthly_reservation: Some(&reserve),
                        ..legacy_usage(&store, 10, 2)
                    },
                    &config,
                    Instant::now() + Duration::from_secs(4),
                    policy,
                    &mut stats,
                    |provider, timeout| {
                        calls.push(provider);
                        ready(match provider {
                            Provider::OpenAi => {
                                assert!(timeout <= Duration::from_secs(2));
                                Err("asr_timeout")
                            }
                            Provider::DeepSeek => Ok("synthetic fallback".into()),
                            Provider::Cloudflare => panic!("Cloudflare is paused"),
                        })
                    },
                )
                .await
                .unwrap();
                assert_eq!(provider, Provider::DeepSeek);
                if budget_available {
                    assert_eq!(calls, [Provider::OpenAi, Provider::DeepSeek]);
                    assert_eq!(stats.openai_reserved_micros, 150);
                } else {
                    assert_eq!(calls, [Provider::DeepSeek]);
                    assert_eq!(stats.openai_reserved_micros, 0);
                }
                assert!(!stats.cloudflare_attempted && stats.deepseek_attempted);
            }
        }
        assert!(store.reserve_asr_usage("cloudflare", 10, 1, 1).unwrap());
    }

    #[tokio::test]
    async fn monthly_budget_replaces_legacy_cap_and_skips_only_exhaustion() {
        let store = VocabularyStore::open_in_memory().unwrap();
        let config = BatchAsrConfig::with_mock_openai_first();

        for (reservation, expected) in [
            (Ok(()), Ok(Provider::OpenAi)),
            (
                Err("openai_monthly_budget_exhausted"),
                Ok(Provider::DeepSeek),
            ),
            (
                Err("openai_budget_store_unavailable"),
                Err("openai_budget_store_unavailable"),
            ),
        ] {
            let reserve = |micros| {
                assert_eq!(micros, 150);
                reservation
            };
            let mut stats = BatchAttemptStats::default();
            let result = route_batch(
                BatchUsage {
                    monthly_reservation: Some(&reserve),
                    ..legacy_usage(&store, 10, wav_seconds(&wav(16_001)).unwrap())
                },
                &config,
                Instant::now() + MAX_ROUTED_TIMEOUT,
                BatchPolicy::Standard,
                &mut stats,
                |_, _| ready(Ok("test".to_owned())),
            )
            .await;

            assert_eq!(result.map(|(_, provider)| provider), expected);
            assert_eq!(stats.last_provider, expected.ok().map(Provider::name));
            assert!(!stats.cloudflare_attempted);
            assert_eq!(stats.openai_attempted, expected == Ok(Provider::OpenAi));
            assert_eq!(stats.deepseek_attempted, expected == Ok(Provider::DeepSeek));
            assert_eq!(
                stats.openai_reserved_micros,
                if reservation.is_ok() { 150 } else { 0 }
            );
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
                legacy_usage(&usage, day, 10),
                &config,
                Instant::now() + MAX_ROUTED_TIMEOUT,
                BatchPolicy::Standard,
                &mut BatchAttemptStats::default(),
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
            legacy_usage(&usage, 10, 10),
            &config,
            Instant::now() + MAX_ROUTED_TIMEOUT,
            BatchPolicy::Standard,
            &mut BatchAttemptStats::default(),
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
                legacy_usage(&usage, day, 1),
                &config,
                Instant::now() + MAX_ROUTED_TIMEOUT,
                BatchPolicy::Standard,
                &mut BatchAttemptStats::default(),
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
