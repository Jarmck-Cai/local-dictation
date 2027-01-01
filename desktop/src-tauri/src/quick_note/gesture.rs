//! Hold-to-record gesture for the independent `quick_note` binding.
//!
//! Handy-keys already collapses a combo into press/release edges. This state
//! machine still tracks auto-repeat, early release during Preparing, and the
//! post-stop full-release gate so a leftover key cannot start a second note.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GesturePhase {
    Idle,
    Preparing,
    Recording,
    AwaitRelease,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GestureOutput {
    None,
    Start,
    AbortPreparing,
    Stop,
}

#[derive(Debug, Clone)]
pub struct HoldGesture {
    phase: GesturePhase,
    held: bool,
}

impl Default for HoldGesture {
    fn default() -> Self {
        Self {
            phase: GesturePhase::Idle,
            held: false,
        }
    }
}

impl HoldGesture {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn phase(&self) -> GesturePhase {
        self.phase
    }

    pub fn on_press(&mut self) -> GestureOutput {
        if self.held {
            return GestureOutput::None;
        }
        self.held = true;
        match self.phase {
            GesturePhase::Idle => {
                self.phase = GesturePhase::Preparing;
                GestureOutput::Start
            }
            GesturePhase::Preparing | GesturePhase::Recording | GesturePhase::AwaitRelease => {
                GestureOutput::None
            }
        }
    }

    pub fn on_release(&mut self) -> GestureOutput {
        if !self.held {
            return GestureOutput::None;
        }
        self.held = false;
        match self.phase {
            GesturePhase::Preparing => {
                self.phase = GesturePhase::AwaitRelease;
                GestureOutput::AbortPreparing
            }
            GesturePhase::Recording => {
                self.phase = GesturePhase::AwaitRelease;
                GestureOutput::Stop
            }
            GesturePhase::Idle | GesturePhase::AwaitRelease => {
                if self.phase == GesturePhase::AwaitRelease {
                    self.phase = GesturePhase::Idle;
                }
                GestureOutput::None
            }
        }
    }

    /// Capture actually started; ignore if the user already released.
    pub fn mark_recording(&mut self) -> bool {
        if self.phase == GesturePhase::Preparing && self.held {
            self.phase = GesturePhase::Recording;
            true
        } else {
            false
        }
    }

    /// Start failed or preparing was aborted after the key already went up.
    pub fn mark_idle_if_released(&mut self) {
        if !self.held {
            self.phase = GesturePhase::Idle;
        } else if self.phase == GesturePhase::Preparing {
            self.phase = GesturePhase::AwaitRelease;
        }
    }

    pub fn mark_stopped(&mut self) {
        self.phase = if self.held {
            GesturePhase::AwaitRelease
        } else {
            GesturePhase::Idle
        };
    }

    /// In-page hold button uses the same machine without a global hotkey.
    pub fn force_preparing(&mut self) -> GestureOutput {
        if self.phase != GesturePhase::Idle || self.held {
            return GestureOutput::None;
        }
        self.held = true;
        self.phase = GesturePhase::Preparing;
        GestureOutput::Start
    }

    pub fn force_release(&mut self) -> GestureOutput {
        self.held = true;
        self.on_release()
    }
}

/// Conservative speech-energy gate. Duration is never used as a cutoff so a
/// short word is kept while a silent accidental tap is discarded.
pub fn has_speech_energy(samples: &[f32]) -> bool {
    const FRAME: usize = 320;
    const FRAME_RMS: f32 = 0.008;
    const PEAK: f32 = 0.02;
    if samples.is_empty() {
        return false;
    }
    let mut peak = 0.0f32;
    let mut voiced_frames = 0usize;
    for chunk in samples.chunks(FRAME) {
        let mut sum_sq = 0.0f64;
        let mut frame_peak = 0.0f32;
        for sample in chunk {
            let value = if sample.is_finite() { *sample } else { 0.0 };
            peak = peak.max(value.abs());
            frame_peak = frame_peak.max(value.abs());
            sum_sq += f64::from(value) * f64::from(value);
        }
        let rms = (sum_sq / chunk.len() as f64).sqrt() as f32;
        if rms >= FRAME_RMS || frame_peak >= PEAK {
            voiced_frames += 1;
        }
    }
    peak >= PEAK || voiced_frames >= 2
}

pub fn duration_ms(sample_count: usize) -> u64 {
    ((sample_count as u64) * 1000) / 16_000
}
