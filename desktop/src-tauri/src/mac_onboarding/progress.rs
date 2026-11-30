#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Progress {
    Pending,
    Permissions,
    Shortcut,
    Completed,
    Deferred,
}

impl Progress {
    pub(super) fn initial(existing_settings: bool) -> Self {
        if existing_settings {
            Self::Completed
        } else {
            Self::Pending
        }
    }

    pub(super) fn is_in_progress(self) -> bool {
        matches!(self, Self::Pending | Self::Permissions | Self::Shortcut)
    }

    pub(super) fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "permissions" => Some(Self::Permissions),
            "shortcut" => Some(Self::Shortcut),
            "completed" => Some(Self::Completed),
            "deferred" => Some(Self::Deferred),
            _ => None,
        }
    }

    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Permissions => "permissions",
            Self::Shortcut => "shortcut",
            Self::Completed => "completed",
            Self::Deferred => "deferred",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Progress;

    #[test]
    fn fresh_install_starts_pending_and_existing_install_goes_to_home() {
        assert_eq!(Progress::initial(false), Progress::Pending);
        assert_eq!(Progress::initial(true), Progress::Completed);
    }

    #[test]
    fn persisted_step_names_round_trip() {
        for value in [
            "pending",
            "permissions",
            "shortcut",
            "completed",
            "deferred",
        ] {
            assert_eq!(Progress::parse(value).unwrap().key(), value);
        }
        assert!(Progress::parse("unrecognized").is_none());
    }

    #[test]
    fn initial_setup_can_resume_but_completion_and_deferral_go_to_home() {
        assert!(Progress::Permissions.is_in_progress());
        assert!(Progress::Shortcut.is_in_progress());
        assert!(!Progress::Completed.is_in_progress());
        assert!(!Progress::Deferred.is_in_progress());
    }
}
