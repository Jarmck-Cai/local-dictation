//! Shared capture state machine for the hold shortcut, the toggle shortcut
//! and the in-page button. Exactly one source owns a capture at a time.
//!
//! The machine performs no I/O. The runtime keeps it together with the
//! capture resources under one lock and executes the returned effects.

use std::time::Duration;

/// Absorbs double-sent presses from macro and remapping tools.
pub const TOGGLE_DEBOUNCE: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureSource {
    Hold,
    Toggle,
    Ui,
}

impl CaptureSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hold => "hold",
            Self::Toggle => "toggle",
            Self::Ui => "ui",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapturePhase {
    Idle,
    Starting,
    Recording,
    Stopping,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureInput {
    Press(CaptureSource),
    Release(CaptureSource),
    /// Explicit "stop and save" from the overlay, page or tray.
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureEffect {
    None,
    Start {
        session: u64,
        source: CaptureSource,
    },
    Abort {
        session: u64,
    },
    Stop {
        session: u64,
    },
    /// Another source tried to act on a capture it does not own.
    Ignored {
        session: u64,
    },
}

#[derive(Debug, Clone)]
pub struct CaptureMachine {
    phase: CapturePhase,
    owner: Option<CaptureSource>,
    session: u64,
    hold_down: bool,
    toggle_down: bool,
    last_toggle: Option<Duration>,
}

impl Default for CaptureMachine {
    fn default() -> Self {
        Self {
            phase: CapturePhase::Idle,
            owner: None,
            session: 0,
            hold_down: false,
            toggle_down: false,
            last_toggle: None,
        }
    }
}

impl CaptureMachine {
    pub fn phase(&self) -> CapturePhase {
        self.phase
    }

    pub fn owner(&self) -> Option<CaptureSource> {
        self.owner
    }

    pub fn session(&self) -> u64 {
        self.session
    }

    pub fn is_active(&self) -> bool {
        self.phase != CapturePhase::Idle
    }

    /// `now` is a monotonic timestamp taken when the input arrived.
    pub fn handle(&mut self, input: CaptureInput, now: Duration) -> CaptureEffect {
        match input {
            CaptureInput::Press(CaptureSource::Hold) => {
                if std::mem::replace(&mut self.hold_down, true) {
                    return CaptureEffect::None;
                }
                self.press(CaptureSource::Hold)
            }
            CaptureInput::Release(CaptureSource::Hold) => {
                if !std::mem::replace(&mut self.hold_down, false) {
                    return CaptureEffect::None;
                }
                self.release(CaptureSource::Hold)
            }
            CaptureInput::Press(CaptureSource::Toggle) => {
                if std::mem::replace(&mut self.toggle_down, true) {
                    return CaptureEffect::None;
                }
                if self
                    .last_toggle
                    .is_some_and(|last| now.saturating_sub(last) < TOGGLE_DEBOUNCE)
                {
                    return CaptureEffect::None;
                }
                let effect = if self.owner == Some(CaptureSource::Toggle) {
                    self.release(CaptureSource::Toggle)
                } else {
                    self.press(CaptureSource::Toggle)
                };
                if !matches!(effect, CaptureEffect::None | CaptureEffect::Ignored { .. }) {
                    self.last_toggle = Some(now);
                }
                effect
            }
            CaptureInput::Release(CaptureSource::Toggle) => {
                self.toggle_down = false;
                CaptureEffect::None
            }
            CaptureInput::Press(CaptureSource::Ui) => self.press(CaptureSource::Ui),
            CaptureInput::Release(CaptureSource::Ui) => self.release(CaptureSource::Ui),
            CaptureInput::Stop => match self.owner {
                Some(owner) => self.release(owner),
                None => CaptureEffect::None,
            },
        }
    }

    fn press(&mut self, source: CaptureSource) -> CaptureEffect {
        match self.phase {
            CapturePhase::Idle => {
                self.session += 1;
                self.phase = CapturePhase::Starting;
                self.owner = Some(source);
                CaptureEffect::Start {
                    session: self.session,
                    source,
                }
            }
            CapturePhase::Starting | CapturePhase::Recording if self.owner != Some(source) => {
                CaptureEffect::Ignored {
                    session: self.session,
                }
            }
            _ => CaptureEffect::None,
        }
    }

    fn release(&mut self, source: CaptureSource) -> CaptureEffect {
        if self.owner != Some(source) {
            return CaptureEffect::None;
        }
        let session = self.session;
        let effect = match self.phase {
            CapturePhase::Starting => CaptureEffect::Abort { session },
            CapturePhase::Recording => CaptureEffect::Stop { session },
            CapturePhase::Idle | CapturePhase::Stopping => return CaptureEffect::None,
        };
        self.phase = CapturePhase::Stopping;
        effect
    }

    /// The microphone opened. False when this start was already abandoned.
    pub fn started(&mut self, session: u64) -> bool {
        if self.session == session && self.phase == CapturePhase::Starting {
            self.phase = CapturePhase::Recording;
            true
        } else {
            false
        }
    }

    /// Watchdog or shutdown stop. Only the first stop of a session succeeds.
    pub fn force_stop(&mut self, session: u64) -> bool {
        if self.session == session && self.phase == CapturePhase::Recording {
            self.phase = CapturePhase::Stopping;
            true
        } else {
            false
        }
    }

    /// Keys still held stay latched, so they cannot start another capture
    /// until released.
    pub fn finish(&mut self, session: u64) {
        if self.session == session {
            self.phase = CapturePhase::Idle;
            self.owner = None;
        }
    }

    /// Shortcuts were unregistered, so pending releases will never arrive.
    /// A hold capture is saved; a toggle capture keeps running.
    pub fn reset_keys(&mut self) -> CaptureEffect {
        self.toggle_down = false;
        self.handle(CaptureInput::Release(CaptureSource::Hold), Duration::ZERO)
    }
}

pub const MAX_RECORDING: Duration = Duration::from_secs(10 * 60);
pub const LIMIT_WARNING: Duration = Duration::from_secs(30);
pub const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(8);
/// The watchdog ticks every 200 ms; a gap this long means the system slept.
pub const SLEEP_GAP: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    User,
    MaxDuration,
    DeviceLost,
    SystemSleep,
    NoAudio,
    AppExit,
}

impl EndReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::MaxDuration => "max_duration",
            Self::DeviceLost => "device_lost",
            Self::SystemSleep => "system_sleep",
            Self::NoAudio => "no_audio",
            Self::AppExit => "app_exit",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchdogVerdict {
    Continue,
    WarnLimit,
    Stop(EndReason),
}

#[derive(Debug, Default)]
pub struct Watchdog {
    warned: bool,
}

impl Watchdog {
    pub fn check(
        &mut self,
        elapsed: Duration,
        wall_gap: Duration,
        ready: bool,
        device_failed: bool,
    ) -> WatchdogVerdict {
        if wall_gap >= SLEEP_GAP {
            return WatchdogVerdict::Stop(EndReason::SystemSleep);
        }
        if device_failed {
            return WatchdogVerdict::Stop(EndReason::DeviceLost);
        }
        if !ready && elapsed >= FIRST_FRAME_TIMEOUT {
            return WatchdogVerdict::Stop(EndReason::NoAudio);
        }
        if elapsed >= MAX_RECORDING {
            return WatchdogVerdict::Stop(EndReason::MaxDuration);
        }
        if !self.warned && elapsed >= MAX_RECORDING - LIMIT_WARNING {
            self.warned = true;
            return WatchdogVerdict::WarnLimit;
        }
        WatchdogVerdict::Continue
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
