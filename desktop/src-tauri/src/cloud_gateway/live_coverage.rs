//! Conservative live-ASR coverage guard.
//!
//! Live WebSocket success is not rechecked against the recorded WAV today.
//! When a long recording with substantial speech returns abnormally sparse
//! text, the desktop can retry the same samples through batch `/v1/dictate`
//! and adopt that result only when it is materially more complete.

const SAMPLE_RATE_HZ: f32 = 16_000.0;
const FRAME_MS: usize = 25;
const FRAME_SAMPLES: usize = 16_000 * FRAME_MS / 1_000;
/// Conservative normalized RMS floor. Quiet room tone stays below this;
/// ordinary speech at 16 kHz mono sits above it.
const SPEECH_RMS_FLOOR: f32 = 0.02;

const MIN_AUDIO_S_FOR_SPARSE_CHECK: f32 = 30.0;
const MIN_VOICED_S_FOR_SPARSE_CHECK: f32 = 20.0;
const MIN_VOICED_S_FOR_EMPTY_LIVE: f32 = 3.0;
const CJK_CHARS_PER_VOICED_SEC: f32 = 2.3;
const LATIN_WORDS_PER_VOICED_SEC: f32 = 1.0;
const BATCH_UNIT_ADOPT_RATIO: f32 = 1.25;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CoverageStats {
    pub audio_s: f32,
    pub voiced_s: f32,
    pub live_units: u32,
}

pub fn audio_duration_s(samples: &[f32]) -> f32 {
    samples.len() as f32 / SAMPLE_RATE_HZ
}

pub fn voiced_duration_s(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut voiced_samples = 0usize;
    for chunk in samples.chunks(FRAME_SAMPLES) {
        if frame_rms(chunk) >= SPEECH_RMS_FLOOR {
            voiced_samples += chunk.len();
        }
    }
    voiced_samples as f32 / SAMPLE_RATE_HZ
}

fn frame_rms(frame: &[f32]) -> f32 {
    if frame.is_empty() {
        return 0.0;
    }
    let mut sum_sq = 0.0f32;
    for &sample in frame {
        let value = if sample.is_finite() { sample } else { 0.0 };
        sum_sq += value * value;
    }
    (sum_sq / frame.len() as f32).sqrt()
}

pub fn cjk_char_count(text: &str) -> u32 {
    text.chars().filter(|ch| is_cjk_char(*ch)).count() as u32
}

pub fn latin_word_count(text: &str) -> u32 {
    let mut count = 0u32;
    let mut in_word = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            if !in_word {
                count += 1;
                in_word = true;
            }
        } else {
            in_word = false;
        }
    }
    count
}

pub fn effective_units(text: &str) -> u32 {
    cjk_char_count(text).saturating_add(latin_word_count(text))
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{3040}'..='\u{30FF}'
            | '\u{AC00}'..='\u{D7AF}'
            | '\u{20000}'..='\u{2A6DF}'
    )
}

fn is_cjk_dominant(text: &str) -> bool {
    cjk_char_count(text) >= latin_word_count(text)
}

pub fn coverage_stats(samples: &[f32], live_text: &str) -> CoverageStats {
    CoverageStats {
        audio_s: audio_duration_s(samples),
        voiced_s: voiced_duration_s(samples),
        live_units: effective_units(live_text),
    }
}

/// Returns true when live text is empty or abnormally sparse relative to
/// voiced duration, so a batch retry is warranted.
pub fn should_fallback_to_batch(audio_s: f32, voiced_s: f32, live_text: &str) -> bool {
    let trimmed = live_text.trim();
    if trimmed.is_empty() {
        return voiced_s >= MIN_VOICED_S_FOR_EMPTY_LIVE;
    }
    if audio_s < MIN_AUDIO_S_FOR_SPARSE_CHECK || voiced_s < MIN_VOICED_S_FOR_SPARSE_CHECK {
        return false;
    }
    if is_cjk_dominant(trimmed) {
        (cjk_char_count(trimmed) as f32 / voiced_s) < CJK_CHARS_PER_VOICED_SEC
    } else {
        (latin_word_count(trimmed) as f32 / voiced_s) < LATIN_WORDS_PER_VOICED_SEC
    }
}

/// Adopt batch text only when it is strictly more complete than live text.
pub fn should_adopt_batch(live_text: &str, batch_text: Result<&str, ()>) -> bool {
    let Ok(batch_text) = batch_text else {
        return false;
    };
    let live_units = effective_units(live_text);
    let batch_units = effective_units(batch_text);
    if live_text.trim().is_empty() {
        return batch_units > 0;
    }
    (batch_units as f32) >= (live_units as f32) * BATCH_UNIT_ADOPT_RATIO
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_samples(seconds: f32, amplitude: f32) -> Vec<f32> {
        let count = (seconds * SAMPLE_RATE_HZ) as usize;
        (0..count)
            .map(|i| {
                let t = i as f32 / SAMPLE_RATE_HZ;
                (t * 220.0 * std::f32::consts::TAU).sin() * amplitude
            })
            .collect()
    }

    fn recording_with_voiced_prefix(total_s: f32, voiced_s: f32) -> Vec<f32> {
        let mut samples = sine_samples(voiced_s, 0.18);
        let total = (total_s * SAMPLE_RATE_HZ) as usize;
        samples.resize(total, 0.0);
        samples
    }

    fn cjk_text(chars: usize) -> String {
        "测".repeat(chars)
    }

    fn english_words(words: usize) -> String {
        (0..words)
            .map(|i| format!("word{i}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn truncated_cjk_180s_62s_123_chars_triggers_fallback() {
        let samples = recording_with_voiced_prefix(180.0, 62.0);
        let live = cjk_text(123);
        let stats = coverage_stats(&samples, &live);
        assert!((stats.audio_s - 180.0).abs() < 0.05, "{}", stats.audio_s);
        assert!((stats.voiced_s - 62.0).abs() < 0.1, "{}", stats.voiced_s);
        assert_eq!(stats.live_units, 123);
        let density = 123.0 / stats.voiced_s;
        assert!(density < 2.0, "calibrated case density {density}");
        assert!(should_fallback_to_batch(
            stats.audio_s,
            stats.voiced_s,
            &live
        ));
    }

    #[test]
    fn normal_cjk_long_speech_does_not_trigger() {
        let samples = recording_with_voiced_prefix(180.0, 62.0);
        let live = cjk_text(200);
        let stats = coverage_stats(&samples, &live);
        assert!(
            (200.0 / stats.voiced_s) > CJK_CHARS_PER_VOICED_SEC,
            "normal CJK density should sit above the sparse floor"
        );
        assert!(!should_fallback_to_batch(
            stats.audio_s,
            stats.voiced_s,
            &live
        ));
    }

    #[test]
    fn normal_english_long_speech_does_not_trigger() {
        let samples = recording_with_voiced_prefix(180.0, 62.0);
        let live = english_words(90);
        let stats = coverage_stats(&samples, &live);
        assert!(
            (90.0 / stats.voiced_s) > LATIN_WORDS_PER_VOICED_SEC,
            "normal English density should sit above the sparse floor"
        );
        assert!(!should_fallback_to_batch(
            stats.audio_s,
            stats.voiced_s,
            &live
        ));
    }

    #[test]
    fn long_mostly_silent_recording_does_not_trigger() {
        let samples = recording_with_voiced_prefix(180.0, 10.0);
        let live = cjk_text(12);
        let stats = coverage_stats(&samples, &live);
        assert!(stats.audio_s >= 30.0);
        assert!(stats.voiced_s < 20.0, "{}", stats.voiced_s);
        assert!(!should_fallback_to_batch(
            stats.audio_s,
            stats.voiced_s,
            &live
        ));
    }

    #[test]
    fn short_recording_does_not_trigger_sparse_check() {
        assert!(!should_fallback_to_batch(18.0, 16.0, &cjk_text(8)));
    }

    #[test]
    fn empty_live_result_with_substantial_speech_triggers() {
        assert!(should_fallback_to_batch(12.0, 3.0, "   "));
        assert!(!should_fallback_to_batch(12.0, 2.5, ""));
    }

    #[test]
    fn batch_error_or_shorter_batch_keeps_live_text() {
        let live = cjk_text(123);
        assert!(!should_adopt_batch(&live, Err(())));
        assert!(!should_adopt_batch(&live, Ok(&cjk_text(123))));
        assert!(!should_adopt_batch(&live, Ok(&cjk_text(140))));
        assert!(!should_adopt_batch(&live, Ok("")));
    }

    #[test]
    fn longer_batch_adopts_batch_text() {
        let live = cjk_text(123);
        assert!(should_adopt_batch(&live, Ok(&cjk_text(385))));
        assert!(should_adopt_batch("", Ok(&cjk_text(20))));
        assert!(!should_adopt_batch("", Ok("")));
    }

    #[test]
    fn sparse_english_long_speech_triggers() {
        let samples = recording_with_voiced_prefix(90.0, 40.0);
        let live = english_words(20);
        let stats = coverage_stats(&samples, &live);
        assert!(should_fallback_to_batch(
            stats.audio_s,
            stats.voiced_s,
            &live
        ));
    }
}
