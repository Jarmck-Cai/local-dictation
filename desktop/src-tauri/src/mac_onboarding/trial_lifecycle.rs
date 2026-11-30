#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Armed,
    Starting,
    Running,
    Complete,
    Closing,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Close {
    Done,
    WaitForStartup,
    Cancel,
}

#[derive(Default)]
pub(super) struct Trial {
    sequence: u32,
    current: Option<(u32, Phase)>,
}

impl Trial {
    pub(super) fn token(&self) -> Option<u32> {
        self.current.map(|(token, _)| token)
    }

    pub(super) fn arm(&mut self) -> Option<u32> {
        if self.current.is_some() {
            return None;
        }
        self.sequence = self.sequence.checked_add(1)?;
        self.current = Some((self.sequence, Phase::Armed));
        Some(self.sequence)
    }

    pub(super) fn start(&mut self, token: u32) -> bool {
        self.advance(token, Phase::Armed, Phase::Starting)
    }

    /// Return true when closing raced with startup and capture must be sealed.
    pub(super) fn started(&mut self, token: u32) -> bool {
        !self.advance(token, Phase::Starting, Phase::Running)
            && self.current == Some((token, Phase::Closing))
    }

    pub(super) fn start_failed(&mut self, token: u32) -> bool {
        if self.current == Some((token, Phase::Closing)) {
            self.current = None;
            return false;
        }
        self.advance(token, Phase::Starting, Phase::Complete)
    }

    pub(super) fn listening(&self, token: u32) -> bool {
        matches!(self.current, Some((id, Phase::Starting | Phase::Running)) if id == token)
    }

    pub(super) fn running(&self, token: u32) -> bool {
        self.current == Some((token, Phase::Running))
    }

    pub(super) fn complete(&mut self, token: u32) -> bool {
        self.advance(token, Phase::Running, Phase::Complete)
    }

    pub(super) fn close(&mut self, token: u32) -> Option<Close> {
        let (active, phase) = self.current?;
        if active != token {
            return None;
        }
        match phase {
            Phase::Armed | Phase::Complete => {
                self.current = None;
                Some(Close::Done)
            }
            Phase::Starting | Phase::Running => {
                self.current = Some((token, Phase::Closing));
                Some(if phase == Phase::Starting {
                    Close::WaitForStartup
                } else {
                    Close::Cancel
                })
            }
            Phase::Closing => None,
        }
    }

    pub(super) fn end_close(&mut self, token: u32) {
        if self.current == Some((token, Phase::Closing)) {
            self.current = None;
        }
    }

    fn advance(&mut self, token: u32, from: Phase, to: Phase) -> bool {
        if self.current != Some((token, from)) {
            return false;
        }
        self.current = Some((token, to));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{Close, Trial};

    #[test]
    fn stale_attempt_cannot_claim_capture_or_publish_to_rearmed_trial() {
        let mut trial = Trial::default();
        let first = trial.arm().unwrap();
        assert!(trial.start(first));
        assert!(trial.listening(first));
        assert_eq!(trial.close(first), Some(Close::WaitForStartup));
        assert!(!trial.listening(first));
        assert!(trial.started(first));
        assert_eq!(trial.arm(), None);
        trial.end_close(first);

        let next = trial.arm().unwrap();
        assert_ne!(first, next);
        assert!(!trial.start(first));
        assert!(!trial.complete(first));
        assert!(trial.start(next));
        assert!(!trial.started(next));
        assert!(trial.running(next));
        assert!(trial.complete(next));
        assert!(!trial.complete(next));
        assert_eq!(trial.close(next), Some(Close::Done));
    }

    #[test]
    fn close_racing_with_a_failed_start_releases_the_attempt() {
        let mut trial = Trial::default();
        let token = trial.arm().unwrap();
        assert!(trial.start(token));
        assert_eq!(trial.close(token), Some(Close::WaitForStartup));
        assert!(!trial.start_failed(token));
        assert_eq!(trial.token(), None);
    }

    #[test]
    fn closing_before_key_press_does_not_cancel_an_unrelated_recording() {
        let mut trial = Trial::default();
        let token = trial.arm().unwrap();
        assert_eq!(trial.close(token), Some(Close::Done));
        assert!(!trial.start(token));
        trial.end_close(token);
        assert_eq!(trial.token(), None);
    }
}
