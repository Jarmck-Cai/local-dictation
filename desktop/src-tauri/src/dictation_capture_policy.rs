//! Non-privacy capture routing for ordinary dictation.
//!
//! Cloud-first uploads keep the untrimmed microphone frames. Local-only
//! recordings still follow the existing VAD setting.

use crate::audio_toolkit::VadPolicy;

pub(crate) const CLOUD_FIRST_RELEASE_TAIL_MS: u64 = 220;
const SAMPLE_RATE: usize = 16_000;
const WINDOW_MS: usize = 20;
const SILENCE_RMS: f32 = 0.01;

pub(crate) fn recording_vad_policy(
    vad_enabled: bool,
    cloud_gateway_active: bool,
    model_supports_streaming: bool,
) -> VadPolicy {
    if cloud_gateway_active || !vad_enabled {
        VadPolicy::Disabled
    } else if model_supports_streaming {
        VadPolicy::Streaming
    } else {
        VadPolicy::Offline
    }
}

pub(crate) fn effective_release_buffer_ms(configured_ms: u64, cloud_first_ordinary: bool) -> u64 {
    if configured_ms > 0 {
        configured_ms
    } else if cloud_first_ordinary {
        CLOUD_FIRST_RELEASE_TAIL_MS
    } else {
        0
    }
}

pub(crate) fn vad_policy_name(policy: VadPolicy) -> &'static str {
    match policy {
        VadPolicy::Disabled => "disabled",
        VadPolicy::Offline => "offline",
        VadPolicy::Streaming => "streaming",
    }
}

pub(crate) fn silence_edges_ms(samples: &[f32]) -> (u64, u64) {
    if samples.is_empty() {
        return (0, 0);
    }
    let window = (SAMPLE_RATE * WINDOW_MS / 1000).max(1);
    let leading = leading_silence_windows(samples, window) * WINDOW_MS as u64;
    let trailing = trailing_silence_windows(samples, window) * WINDOW_MS as u64;
    (leading, trailing)
}

fn window_is_silent(window: &[f32]) -> bool {
    if window.is_empty() {
        return true;
    }
    let energy = window
        .iter()
        .map(|sample| {
            let value = if sample.is_finite() { *sample } else { 0.0 };
            value * value
        })
        .sum::<f32>()
        / window.len() as f32;
    energy.sqrt() < SILENCE_RMS
}

fn leading_silence_windows(samples: &[f32], window: usize) -> u64 {
    let mut silent = 0;
    let mut offset = 0;
    while offset < samples.len() {
        let end = (offset + window).min(samples.len());
        if !window_is_silent(&samples[offset..end]) {
            break;
        }
        silent += 1;
        offset = end;
    }
    silent
}

fn trailing_silence_windows(samples: &[f32], window: usize) -> u64 {
    let mut silent = 0;
    let mut end = samples.len();
    while end > 0 {
        let start = end.saturating_sub(window);
        if !window_is_silent(&samples[start..end]) {
            break;
        }
        silent += 1;
        end = start;
    }
    silent
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_first_disables_offline_vad_even_when_vad_is_enabled() {
        assert_eq!(recording_vad_policy(true, true, false), VadPolicy::Disabled);
        assert_eq!(recording_vad_policy(true, false, false), VadPolicy::Offline);
        assert_eq!(
            recording_vad_policy(true, false, true),
            VadPolicy::Streaming
        );
        assert_eq!(
            recording_vad_policy(false, false, true),
            VadPolicy::Disabled
        );
    }

    #[test]
    fn cloud_first_zero_buffer_keeps_a_short_release_tail() {
        assert_eq!(effective_release_buffer_ms(0, true), 220);
        assert_eq!(effective_release_buffer_ms(0, false), 0);
        assert_eq!(effective_release_buffer_ms(400, true), 400);
        assert_eq!(effective_release_buffer_ms(150, false), 150);
    }

    #[test]
    fn silence_edges_measure_quiet_heads_and_tails_without_text() {
        let mut samples = vec![0.0; 16_000];
        for sample in samples.iter_mut().skip(3_200).take(9_600) {
            *sample = 0.2;
        }
        let (leading, trailing) = silence_edges_ms(&samples);
        assert_eq!(leading, 200);
        assert_eq!(trailing, 200);
        assert_eq!(silence_edges_ms(&[]), (0, 0));
    }
}
