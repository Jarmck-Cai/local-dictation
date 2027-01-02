//! Narrow Quick Note view of the dictation cleanup preference.
//!
//! Quick notes follow the same `DictationConfig`, manual pause and automatic
//! cooldown as dictation, and additionally require effective cloud
//! recognition. Their outcomes never feed the dictation circuit breaker, and
//! the short-utterance local cleanup path is never used for them.

use super::cloud_policy::CloudTicket;
use super::{
    cloud_now_ms, ensure_cloud_loaded, load_config, CleanupMode, CloudRuntime, CLOUD_RUNTIME,
    CONFIG_IO,
};
use crate::cloud_gateway::{NoteRecognitionRoute, TextCleanupGateway};
use crate::quick_note::{NoteCleanupRequest, NoteCleanupResponse};
use futures_util::future::{AbortHandle, AbortRegistration, Abortable};
use std::future::Future;
use std::sync::{Arc, Mutex};
use tauri::AppHandle;

/// Credential-free description of what the current settings allow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NotePolicyView {
    pub asr_cloud_allowed: bool,
    /// `off`, `local`, `cloud`, or `unavailable` when the config is unreadable.
    pub cleanup_mode: &'static str,
    pub cloud_allowed: bool,
    pub blocked_reason: Option<&'static str>,
}

#[derive(Debug)]
pub(crate) enum NoteCleanupOutcome {
    Response(NoteCleanupResponse),
    /// Nothing was sent because the gate closed before the request started.
    Blocked(&'static str),
    /// The user revoked cloud cleanup while the request was in flight.
    Aborted(&'static str),
    Failed(&'static str),
}

pub(super) struct NoteInFlight {
    id: u64,
    abort: AbortHandle,
    reason: Arc<Mutex<Option<&'static str>>>,
}

/// Opaque permission plus frozen credentials. Never persisted.
pub(crate) struct NotePolicy {
    pub view: NotePolicyView,
    ticket: Option<(CloudTicket, u64)>,
    gateway: Option<TextCleanupGateway>,
}

impl NotePolicy {
    /// Reason this permission postdates a revocation the caller did not see.
    pub(crate) fn revoked_since(&self, epoch: u64) -> Option<&'static str> {
        match self.ticket {
            Some((_, captured)) if captured != epoch => Some(note_revocation_reason()),
            _ => None,
        }
    }
}

impl CloudRuntime {
    pub(super) fn abort_notes(&mut self, reason: &'static str) {
        self.note_epoch = self.note_epoch.wrapping_add(1);
        self.note_abort_reason = Some(reason);
        for request in self.note_active.drain(..) {
            *request.reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason);
            request.abort.abort();
        }
    }
}

/// Monotonic counter bumped whenever the user revokes cloud cleanup.
pub(crate) fn note_revocation_epoch() -> u64 {
    CLOUD_RUNTIME
        .lock()
        .map(|runtime| runtime.note_epoch)
        .unwrap_or(u64::MAX)
}

pub(crate) fn note_revocation_reason() -> &'static str {
    CLOUD_RUNTIME
        .lock()
        .ok()
        .and_then(|runtime| runtime.note_abort_reason)
        .unwrap_or("cloud_paused_during_cleanup")
}

/// Called when effective cloud recognition is turned off or unconfigured.
pub(crate) fn revoke_note_cloud(reason: &'static str) {
    if let Ok(mut runtime) = CLOUD_RUNTIME.lock() {
        runtime.abort_notes(reason);
    }
}

pub(super) fn on_mode_saved(runtime: &mut CloudRuntime, mode: CleanupMode) {
    match mode {
        CleanupMode::Cloud => {}
        CleanupMode::Off => runtime.abort_notes("cleanup_off"),
        CleanupMode::Local => runtime.abort_notes("local_cleanup_unsupported"),
    }
}

fn evaluate(
    mode: Result<CleanupMode, &'static str>,
    route: NoteRecognitionRoute,
    runtime: Option<&CloudRuntime>,
    now_ms: u64,
) -> (NotePolicyView, Option<(CloudTicket, u64)>) {
    let asr_cloud_allowed = route == NoteRecognitionRoute::Cloud;
    let (cleanup_mode, mut blocked_reason) = match mode {
        Err(_) => ("unavailable", Some("config_unavailable")),
        Ok(CleanupMode::Off) => ("off", Some("cleanup_off")),
        Ok(CleanupMode::Local) => ("local", Some("local_cleanup_unsupported")),
        Ok(CleanupMode::Cloud) => (
            "cloud",
            match route {
                NoteRecognitionRoute::Cloud => None,
                NoteRecognitionRoute::LocalOnly => Some("local_only"),
                NoteRecognitionRoute::GatewayMissing => Some("gateway_not_configured"),
            },
        ),
    };
    let mut ticket = None;
    if blocked_reason.is_none() {
        match runtime {
            None => blocked_reason = Some("config_unavailable"),
            Some(runtime) => {
                let captured = runtime.gate.capture_observer(now_ms);
                match runtime.gate.admit_observer(captured, now_ms) {
                    Ok(()) => ticket = Some((captured, runtime.note_epoch)),
                    Err(reason) => blocked_reason = Some(reason),
                }
            }
        }
    }
    (
        NotePolicyView {
            asr_cloud_allowed,
            cleanup_mode,
            cloud_allowed: ticket.is_some(),
            blocked_reason,
        },
        ticket,
    )
}

/// Read the current preference. Callers combine it with their own snapshot.
pub(crate) fn capture_note_policy(app: &AppHandle) -> NotePolicy {
    let (route, gateway) = crate::cloud_gateway::capture_note_route(app);
    let Ok(_io) = CONFIG_IO.lock() else {
        let (view, _) = evaluate(Err("cleanup_storage_unavailable"), route, None, 0);
        return NotePolicy {
            view,
            ticket: None,
            gateway: None,
        };
    };
    let mode = load_config(app).map(|config| config.mode);
    let runtime = CLOUD_RUNTIME
        .lock()
        .ok()
        .filter(|runtime| runtime.loaded || mode == Ok(CleanupMode::Cloud))
        .and_then(|mut runtime| {
            ensure_cloud_loaded(app, &mut runtime).ok()?;
            Some(runtime)
        });
    let (view, ticket) = evaluate(mode, route, runtime.as_deref(), cloud_now_ms());
    drop(runtime);
    NotePolicy {
        view,
        ticket,
        gateway,
    }
}

pub(crate) async fn run_note_cloud_cleanup(
    policy: &NotePolicy,
    request: &NoteCleanupRequest,
    cancel: AbortRegistration,
) -> NoteCleanupOutcome {
    let (Some(ticket), Some(gateway)) = (policy.ticket, policy.gateway.as_ref()) else {
        return NoteCleanupOutcome::Blocked(
            policy
                .view
                .blocked_reason
                .unwrap_or("gateway_not_configured"),
        );
    };
    let timeout = crate::quick_note::pipeline::cleanup_timeout_ms();
    run_gated(
        &CLOUD_RUNTIME,
        ticket,
        cloud_now_ms(),
        cancel,
        gateway.note_cleanup(request, timeout),
    )
    .await
}

struct InFlightGuard<'a> {
    runtime: &'a Mutex<CloudRuntime>,
    id: u64,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        let mut runtime = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        runtime.note_active.retain(|request| request.id != self.id);
    }
}

async fn run_gated(
    runtime: &Mutex<CloudRuntime>,
    (ticket, epoch): (CloudTicket, u64),
    now_ms: u64,
    cancel: AbortRegistration,
    request: impl Future<Output = Result<NoteCleanupResponse, &'static str>>,
) -> NoteCleanupOutcome {
    let (abort, registration) = AbortHandle::new_pair();
    let reason = Arc::new(Mutex::new(None));
    let id = {
        let Ok(mut state) = runtime.lock() else {
            return NoteCleanupOutcome::Blocked("config_unavailable");
        };
        if state.note_epoch != epoch {
            return NoteCleanupOutcome::Blocked(
                state
                    .note_abort_reason
                    .unwrap_or("cloud_paused_during_cleanup"),
            );
        }
        if let Err(blocked) = state.gate.admit_observer(ticket, now_ms) {
            return NoteCleanupOutcome::Blocked(blocked);
        }
        state.next_id = state.next_id.wrapping_add(1);
        let id = state.next_id;
        state.note_active.push(NoteInFlight {
            id,
            abort,
            reason: Arc::clone(&reason),
        });
        id
    };
    let guard = InFlightGuard { runtime, id };
    let Ok(result) = Abortable::new(Abortable::new(request, registration), cancel).await else {
        return NoteCleanupOutcome::Failed("cancelled");
    };
    let revoked = {
        let state = runtime.lock().unwrap_or_else(|e| e.into_inner());
        let recorded = *reason.lock().unwrap_or_else(|e| e.into_inner());
        recorded.or_else(|| {
            (state.note_epoch != epoch || !state.gate.observer_current(ticket))
                .then_some("cloud_paused_during_cleanup")
        })
    };
    drop(guard);
    if let Some(revoked) = revoked {
        return NoteCleanupOutcome::Aborted(revoked);
    }
    match result {
        Ok(Ok(response)) => NoteCleanupOutcome::Response(response),
        Ok(Err(error)) => NoteCleanupOutcome::Failed(error),
        Err(_) => NoteCleanupOutcome::Aborted("cloud_paused_during_cleanup"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::cloud_policy::{Completion, COOLDOWN_MS};
    use super::*;
    use std::time::Duration;

    const CLOUD: NoteRecognitionRoute = NoteRecognitionRoute::Cloud;

    fn response() -> NoteCleanupResponse {
        NoteCleanupResponse {
            title: "t".into(),
            faithful_markdown: "body".into(),
            ai_notes_markdown: String::new(),
            provider: "p".into(),
            model: "m".into(),
            cleanup_ms: 1,
            fallback_used: false,
            fallback_reason: None,
        }
    }

    fn block_on<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    fn fail_dictation(runtime: &mut CloudRuntime, now: u64) {
        let ticket = runtime.gate.capture(now, true);
        let permit = runtime.gate.begin(ticket, now).unwrap();
        runtime
            .gate
            .finish(permit, Completion::TransportFailure, now);
    }

    fn ticket(runtime: &Mutex<CloudRuntime>, now: u64) -> (CloudTicket, u64) {
        evaluate(
            Ok(CleanupMode::Cloud),
            CLOUD,
            Some(&runtime.lock().unwrap()),
            now,
        )
        .1
        .expect("cloud allowed")
    }

    #[test]
    fn note_policy_follows_cleanup_mode_and_effective_recognition() {
        let runtime = CloudRuntime::default();
        let check = |mode, route| evaluate(mode, route, Some(&runtime), 0).0;
        let allowed = check(Ok(CleanupMode::Cloud), CLOUD);
        assert!(allowed.cloud_allowed && allowed.asr_cloud_allowed);
        for (mode, route, reason) in [
            (Ok(CleanupMode::Off), CLOUD, "cleanup_off"),
            (Ok(CleanupMode::Local), CLOUD, "local_cleanup_unsupported"),
            (
                Ok(CleanupMode::Local),
                NoteRecognitionRoute::LocalOnly,
                "local_cleanup_unsupported",
            ),
            (
                Ok(CleanupMode::Cloud),
                NoteRecognitionRoute::LocalOnly,
                "local_only",
            ),
            (
                Ok(CleanupMode::Cloud),
                NoteRecognitionRoute::GatewayMissing,
                "gateway_not_configured",
            ),
            (Err("cleanup_config_invalid"), CLOUD, "config_unavailable"),
        ] {
            let view = check(mode, route);
            assert!(!view.cloud_allowed);
            assert_eq!(view.blocked_reason, Some(reason));
            assert_eq!(view.asr_cloud_allowed, route == CLOUD);
        }
        // Fresh install: cloud_first, no gateway, cleanup off.
        let fresh = check(
            Ok(super::super::DictationConfig::default().mode),
            NoteRecognitionRoute::GatewayMissing,
        );
        assert!(!fresh.asr_cloud_allowed && !fresh.cloud_allowed);
        assert_eq!(fresh.cleanup_mode, "off");
    }

    #[test]
    fn note_policy_obeys_pause_and_cooldown_without_taking_the_probe() {
        let mut runtime = CloudRuntime::default();
        runtime.gate.set_manual_paused(true);
        let view = evaluate(Ok(CleanupMode::Cloud), CLOUD, Some(&runtime), 0).0;
        assert_eq!(view.blocked_reason, Some("cloud_paused"));
        assert!(view.asr_cloud_allowed, "pause only affects cleanup");
        runtime.gate.set_manual_paused(false);
        for now in 1..=3 {
            fail_dictation(&mut runtime, now);
        }
        let view = evaluate(Ok(CleanupMode::Cloud), CLOUD, Some(&runtime), 10).0;
        assert_eq!(view.blocked_reason, Some("cloud_cooldown"));

        let runtime = Mutex::new(runtime);
        let later = 3 + COOLDOWN_MS;
        let outcome = block_on(run_gated(
            &runtime,
            ticket(&runtime, later),
            later,
            AbortHandle::new_pair().1,
            async { Ok(response()) },
        ));
        assert!(matches!(outcome, NoteCleanupOutcome::Response(_)));
        let mut state = runtime.lock().unwrap();
        assert!(state.gate.in_cooldown());
        let probe = state.gate.capture(later, true);
        assert!(state.gate.begin(probe, later).is_ok());
    }

    #[test]
    fn note_failures_and_successes_never_touch_the_dictation_breaker() {
        let mut state = CloudRuntime::default();
        fail_dictation(&mut state, 1);
        let runtime = Mutex::new(state);
        for error in [
            "note_cleanup_timeout",
            "cleanup_timeout",
            "cleanup_request_failed",
        ] {
            let outcome = block_on(run_gated(
                &runtime,
                ticket(&runtime, 5),
                5,
                AbortHandle::new_pair().1,
                async move { Err(error) },
            ));
            assert!(matches!(outcome, NoteCleanupOutcome::Failed(e) if e == error));
        }
        assert_eq!(runtime.lock().unwrap().gate.consecutive_failures, 1);
        block_on(run_gated(
            &runtime,
            ticket(&runtime, 5),
            5,
            AbortHandle::new_pair().1,
            async { Ok(response()) },
        ));
        let state = runtime.lock().unwrap();
        assert_eq!(state.gate.consecutive_failures, 1);
        assert!(state.note_active.is_empty());
    }

    fn revoke_mid_flight(revoke: impl FnOnce(&mut CloudRuntime)) -> NoteCleanupOutcome {
        let runtime = Mutex::new(CloudRuntime::default());
        let captured = ticket(&runtime, 0);
        block_on(async {
            let (outcome, ()) = futures_util::future::join(
                run_gated(
                    &runtime,
                    captured,
                    0,
                    AbortHandle::new_pair().1,
                    std::future::pending(),
                ),
                async {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    revoke(&mut runtime.lock().unwrap());
                },
            )
            .await;
            outcome
        })
    }

    #[test]
    fn pause_or_leaving_cloud_aborts_in_flight_note_cleanup() {
        assert!(matches!(
            revoke_mid_flight(|runtime| {
                super::super::apply_cloud_pause(runtime, true);
            }),
            NoteCleanupOutcome::Aborted("cloud_paused_during_cleanup")
        ));
        assert!(matches!(
            revoke_mid_flight(|runtime| on_mode_saved(runtime, CleanupMode::Off)),
            NoteCleanupOutcome::Aborted("cleanup_off")
        ));
        assert!(matches!(
            revoke_mid_flight(|runtime| on_mode_saved(runtime, CleanupMode::Local)),
            NoteCleanupOutcome::Aborted("local_cleanup_unsupported")
        ));
        assert!(matches!(
            revoke_mid_flight(|runtime| runtime.abort_notes("local_only")),
            NoteCleanupOutcome::Aborted("local_only")
        ));
    }

    #[test]
    fn leaving_cloud_mode_keeps_dictation_requests_and_stale_tickets_never_send() {
        let mut state = CloudRuntime::default();
        let (dictation, _) = AbortHandle::new_pair();
        state.active.push((99, dictation.clone()));
        let runtime = Mutex::new(state);
        let captured = ticket(&runtime, 0);
        on_mode_saved(&mut runtime.lock().unwrap(), CleanupMode::Cloud);
        assert_eq!(runtime.lock().unwrap().note_epoch, captured.1);
        on_mode_saved(&mut runtime.lock().unwrap(), CleanupMode::Off);
        on_mode_saved(&mut runtime.lock().unwrap(), CleanupMode::Cloud);
        assert!(!dictation.is_aborted());
        let outcome = block_on(run_gated(
            &runtime,
            captured,
            0,
            AbortHandle::new_pair().1,
            async { panic!("stale ticket must not send") },
        ));
        assert!(matches!(
            outcome,
            NoteCleanupOutcome::Blocked("cleanup_off")
        ));
    }

    #[test]
    fn deleting_a_note_cancels_its_request() {
        let runtime = Mutex::new(CloudRuntime::default());
        let (cancel, registration) = AbortHandle::new_pair();
        cancel.abort();
        let outcome = block_on(run_gated(
            &runtime,
            ticket(&runtime, 0),
            0,
            registration,
            std::future::pending(),
        ));
        assert!(matches!(outcome, NoteCleanupOutcome::Failed("cancelled")));
        assert!(runtime.lock().unwrap().note_active.is_empty());
    }
}
