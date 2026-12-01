use crate::batch_asr::BatchAttemptStats;
use serde_json::Value;
use std::ops::Range;
use std::time::Duration;
use tokio::time::Instant;

pub(super) const PCM_BYTES_PER_SECOND: usize = 48_000;
const REALTIME_MICRODOLLARS_PER_SECOND: u64 = 284;

pub(super) fn trial_cloudflare_timeout(audio_bytes: usize) -> Duration {
    // 40 ms per second of audio, plus a fixed allowance. Bound it to leave
    // time for the next provider under the same finalization deadline.
    let audio_ms = audio_bytes as u64 * 1_000 / PCM_BYTES_PER_SECOND as u64;
    Duration::from_millis((2_500 + audio_ms / 25).clamp(3_000, 3_800))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Assignment {
    Unenrolled,
    FixedLive,
    DesktopLive,
    DesktopBatch,
    LaptopLive,
}

impl Assignment {
    pub(super) fn choose(
        enabled: bool,
        cloudflare: bool,
        device_id: &str,
        flip: impl FnOnce() -> bool,
    ) -> Self {
        match (enabled, cloudflare, device_id) {
            (true, false, "desktop" | "laptop") => Self::FixedLive,
            (true, true, "desktop") if flip() => Self::DesktopBatch,
            (true, true, "desktop") => Self::DesktopLive,
            (true, true, "laptop") => Self::LaptopLive,
            _ => Self::Unenrolled,
        }
    }
}

pub(super) struct TrialStats {
    pub(super) assignment: Assignment,
    pub(super) audio_bytes: usize,
    pub(super) realtime_attempted: bool,
    pub(super) realtime_failure: Option<&'static str>,
    pub(super) realtime_cost: RealtimeEstimate,
    pub(super) batch: BatchAttemptStats,
    pub(super) finish_started: Option<Instant>,
    pub(super) asr_ms: Option<u64>,
    pub(super) primary_timeout: Option<Duration>,
    pub(super) empty_result: bool,
}

impl TrialStats {
    pub(super) fn new(assignment: Assignment) -> Self {
        Self {
            assignment,
            audio_bytes: 0,
            realtime_attempted: false,
            realtime_failure: None,
            realtime_cost: RealtimeEstimate::default(),
            batch: BatchAttemptStats::default(),
            finish_started: None,
            asr_ms: None,
            primary_timeout: None,
            empty_result: false,
        }
    }

    pub(super) fn log(&self, device_id: &str, result: Result<(), &'static str>) {
        if let Some(record) = self.journal_record(device_id, result) {
            log::info!("dictate_asr_trial {record}");
        }
    }

    fn journal_record(&self, device_id: &str, result: Result<(), &'static str>) -> Option<Value> {
        let (group, assigned_route) = match self.assignment {
            Assignment::Unenrolled => return None,
            Assignment::FixedLive => ("realtime_fixed", "openai_realtime"),
            Assignment::DesktopLive => ("desktop_randomized", "openai_realtime"),
            Assignment::DesktopBatch => ("desktop_randomized", "cloudflare_batch"),
            Assignment::LaptopLive => ("laptop_control", "openai_realtime"),
        };
        let provider = self
            .batch
            .last_provider
            .or(self.realtime_attempted.then_some("openai_realtime"));
        let outcome = match result {
            Err(_) => "error",
            Ok(()) if self.empty_result => "empty",
            Ok(()) => "ok",
        };
        Some(serde_json::json!({
            "device": device_id,
            "group": group,
            "assigned_route": assigned_route,
            "provider": provider,
            "audio_ms": self.audio_bytes as u64 * 1_000 / PCM_BYTES_PER_SECOND as u64,
            "asr_ms": self.asr_ms,
            "finish_ms": self.finish_started.map(|started| started.elapsed().as_millis() as u64),
            "result": outcome,
            "failure": result.err(),
            "primary_timeout_ms": self.primary_timeout.map(|limit| limit.as_millis() as u64),
            "realtime_failure": self.realtime_failure,
            "cloudflare_attempted": self.batch.cloudflare_attempted,
            "cloudflare_failure": self.batch.cloudflare_failure,
            "openai_batch_attempted": self.batch.openai_attempted,
            "deepseek_attempted": self.batch.deepseek_attempted,
            "openai_asr_estimate_micros": self.realtime_cost.reserved_micros + self.batch.openai_reserved_micros,
        }))
    }
}

#[derive(Default)]
pub(super) struct RealtimeEstimate {
    pub(super) reserved_micros: u64,
    covered_pcm_bytes: usize,
    day_pcm_bytes: usize,
    utc_day: Option<u64>,
}

impl RealtimeEstimate {
    pub(super) fn cover(
        &mut self,
        frame: Range<usize>,
        utc_day: Option<u64>,
        reserve: impl FnOnce(u64) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        // A recording that straddles UTC midnight starts a new rounding
        // interval, so a prior month's reservation cannot cover new audio.
        let (covered_today, new_bytes) = if self.utc_day == utc_day {
            (
                self.day_pcm_bytes,
                frame
                    .end
                    .saturating_sub(frame.start.max(self.covered_pcm_bytes)),
            )
        } else {
            (0, frame.len())
        };
        let today_bytes = covered_today + new_bytes;
        let extra_seconds = today_bytes.div_ceil(PCM_BYTES_PER_SECOND)
            - covered_today.div_ceil(PCM_BYTES_PER_SECOND);
        if extra_seconds > 0 {
            let micros = extra_seconds as u64 * REALTIME_MICRODOLLARS_PER_SECOND;
            reserve(micros)?;
            self.reserved_micros += micros;
        }
        self.covered_pcm_bytes = frame.end;
        self.day_pcm_bytes = today_bytes;
        self.utc_day = utc_day;
        Ok(())
    }
}

pub(super) fn pcm_to_wav(pcm: &[u8]) -> Vec<u8> {
    let data_len = ((pcm.len() / 2 * 2).div_ceil(3) * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00");
    wav.extend_from_slice(&16_000u32.to_le_bytes());
    wav.extend_from_slice(&32_000u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());

    // The Windows live client interpolates from 16 kHz to 24 kHz. Each
    // pair of output samples uses positions 0 and 1.5 in three input samples.
    for group in pcm.chunks(6) {
        wav.extend_from_slice(&group[..2]);
        if group.len() >= 4 {
            let first = i32::from(i16::from_le_bytes([group[2], group[3]]));
            let second = group.get(4..6).map_or(first, |tail| {
                i32::from(i16::from_le_bytes([tail[0], tail[1]]))
            });
            wav.extend_from_slice(&(((first + second) / 2) as i16).to_le_bytes());
        }
    }
    wav
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_enrolled_desktop_uses_the_coin_flip() {
        let unused = || panic!("these recordings cannot be randomized");
        assert_eq!(
            Assignment::choose(false, true, "desktop", unused),
            Assignment::Unenrolled
        );
        assert_eq!(
            Assignment::choose(true, true, "other", unused),
            Assignment::Unenrolled
        );
        assert_eq!(
            Assignment::choose(true, true, "laptop", unused),
            Assignment::LaptopLive
        );
        assert_eq!(
            Assignment::choose(true, true, "desktop", || false),
            Assignment::DesktopLive
        );
        assert_eq!(
            Assignment::choose(true, true, "desktop", || true),
            Assignment::DesktopBatch
        );
    }

    #[test]
    fn pausing_cloudflare_fixes_both_devices_to_realtime() {
        for device in ["desktop", "laptop"] {
            let assignment = Assignment::choose(true, false, device, || {
                panic!("fixed route must not randomize")
            });
            assert_eq!(assignment, Assignment::FixedLive);
            let log = TrialStats::new(assignment)
                .journal_record(device, Ok(()))
                .unwrap();
            assert_eq!(log["group"], "realtime_fixed");
            assert_eq!(log["assigned_route"], "openai_realtime");
        }
    }

    #[test]
    fn reserves_only_uncovered_whole_seconds_before_forwarding_audio() {
        let mut estimate = RealtimeEstimate::default();
        let mut reservations = Vec::new();
        for frame in [
            0..2,
            0..2,
            2..4_800,
            4_800..47_998,
            47_998..48_000,
            48_000..48_002,
            48_002..96_002,
        ] {
            estimate
                .cover(frame, Some(1), |cost| {
                    reservations.push(cost);
                    Ok(())
                })
                .unwrap();
        }
        assert_eq!(reservations, [284, 284, 284]);
        assert_eq!(estimate.reserved_micros, 852);
    }

    #[test]
    fn budget_denial_leaves_the_uncovered_bytes_unfunded() {
        let mut estimate = RealtimeEstimate::default();
        estimate.cover(0..48_000, Some(1), |_| Ok(())).unwrap();
        assert_eq!(
            estimate.cover(48_000..48_002, Some(1), |_| Err(
                "openai_monthly_budget_exhausted"
            )),
            Err("openai_monthly_budget_exhausted")
        );
        assert_eq!(estimate.reserved_micros, 284);
    }

    #[test]
    fn audio_after_a_utc_day_boundary_is_covered_even_within_a_rounded_second() {
        let mut estimate = RealtimeEstimate::default();
        estimate
            .cover(0..2, Some(1), |cost| {
                assert_eq!(cost, 284);
                Ok(())
            })
            .unwrap();
        estimate
            .cover(2..4, Some(2), |cost| {
                assert_eq!(cost, 284);
                Ok(())
            })
            .unwrap();
        assert_eq!(estimate.reserved_micros, 568);
    }

    #[test]
    fn startup_audio_reserved_before_midnight_is_rechecked_before_delivery() {
        let mut estimate = RealtimeEstimate::default();
        estimate.cover(0..2, Some(1), |_| Ok(())).unwrap();
        assert_eq!(
            estimate.cover(0..2, Some(2), |_| Err("openai_monthly_budget_exhausted")),
            Err("openai_monthly_budget_exhausted")
        );
    }

    #[test]
    fn converts_little_endian_audio_to_mono_16khz_wav_with_the_tail() {
        let pcm: Vec<u8> = [0i16, 200, 400, 600, 800, 1000, 1200, 1400]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        let wav = pcm_to_wav(&pcm);
        assert_eq!(wav.len(), 56);
        assert_eq!(&wav[..12], b"RIFF\x30\x00\x00\x00WAVE");
        assert_eq!(
            &wav[12..36],
            b"fmt \x10\x00\x00\x00\x01\x00\x01\x00\x80\x3e\x00\x00\x00\x7d\x00\x00\x02\x00\x10\x00"
        );
        assert_eq!(&wav[36..44], b"data\x0c\x00\x00\x00");
        let samples: Vec<_> = wav[44..]
            .chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        assert_eq!(samples, [0, 300, 600, 900, 1200, 1400]);
    }

    #[test]
    fn cloudflare_timeout_accounts_for_duration_and_keeps_its_bounds() {
        for (seconds, expected_ms) in [
            (2, 3_000),
            (15, 3_100),
            (30, 3_700),
            (37, 3_800),
            (600, 3_800),
        ] {
            assert_eq!(
                trial_cloudflare_timeout(seconds * PCM_BYTES_PER_SECOND),
                Duration::from_millis(expected_ms)
            );
        }
    }

    #[test]
    fn trial_journal_prefers_the_provider_used_after_realtime() {
        let mut stats = TrialStats::new(Assignment::LaptopLive);
        stats.realtime_attempted = true;
        stats.batch.last_provider = Some("cloudflare");
        let row = stats.journal_record("laptop", Ok(())).unwrap();
        assert_eq!(row["assigned_route"], "openai_realtime");
        assert_eq!(row["provider"], "cloudflare");
    }

    #[test]
    fn trial_journal_distinguishes_assignment_and_actual_provider_on_failure() {
        let mut stats = TrialStats::new(Assignment::DesktopBatch);
        stats.audio_bytes = 96_000;
        stats.asr_ms = Some(143);
        stats.batch.cloudflare_attempted = true;
        stats.batch.openai_attempted = true;
        stats.batch.last_provider = Some("openai");
        stats.batch.openai_reserved_micros = 150;
        assert_eq!(
            stats.journal_record("desktop", Err("asr_timeout")),
            Some(serde_json::json!({
                "device": "desktop",
                "group": "desktop_randomized",
                "assigned_route": "cloudflare_batch",
                "provider": "openai",
                "audio_ms": 2_000,
                "asr_ms": 143,
                "finish_ms": null,
                "result": "error",
                "failure": "asr_timeout",
                "primary_timeout_ms": null,
                "realtime_failure": null,
                "cloudflare_attempted": true,
                "cloudflare_failure": null,
                "openai_batch_attempted": true,
                "deepseek_attempted": false,
                "openai_asr_estimate_micros": 150
            }))
        );
        assert_eq!(
            TrialStats::new(Assignment::Unenrolled).journal_record("other", Ok(())),
            None
        );
    }
}
