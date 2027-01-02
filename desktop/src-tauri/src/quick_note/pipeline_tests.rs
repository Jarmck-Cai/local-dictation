use super::gesture::EndReason;
use super::pipeline::*;
use super::recovery::{self, PendingEntry, PendingIndex};
use super::storage::{
    self, NoteOwnership, PendingNote, PolicySnapshot, QuickNoteEntrySummary, QuickNoteManifest,
    ASR_TXT, MANIFEST_JSON, NOTE_MD, SOURCE_WAV,
};
use super::{persist_saved_note, SaveTarget};
use crate::dictation_cleanup::NoteCleanupOutcome;
use futures_util::future::{AbortRegistration, Abortable};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Hook = Box<dyn FnMut(&mut FakeState) + Send>;

struct FakeState {
    policy: PolicySnapshot,
    epoch: u64,
    cloud_calls: usize,
    local_calls: usize,
    cleanups: Vec<NoteCleanupRequest>,
    events: Vec<String>,
    transcript: String,
    local_error: Option<String>,
    panic_local: bool,
    hold: bool,
    response: Option<NoteCleanupResponse>,
    failure: Option<&'static str>,
    abort: Option<&'static str>,
    on_cloud: Option<Hook>,
    on_local: Option<Hook>,
    on_cleanup: Option<Hook>,
    seen_during_cleanup: Option<String>,
}

#[derive(Clone)]
struct Fake(Arc<Mutex<FakeState>>);

fn cloud() -> PolicySnapshot {
    PolicySnapshot {
        asr_cloud_allowed: true,
        cleanup_mode: "cloud".into(),
        cloud_allowed: true,
        blocked_reason: None,
    }
}

fn blocked(mode: &str, asr: bool, reason: &str) -> PolicySnapshot {
    PolicySnapshot {
        asr_cloud_allowed: asr,
        cleanup_mode: mode.into(),
        cloud_allowed: false,
        blocked_reason: Some(reason.into()),
    }
}

fn off() -> PolicySnapshot {
    blocked("off", true, "cleanup_off")
}

fn response() -> NoteCleanupResponse {
    NoteCleanupResponse {
        title: "整理标题".into(),
        faithful_markdown: "整理后的正文。".into(),
        ai_notes_markdown: String::new(),
        provider: "p".into(),
        model: "m".into(),
        cleanup_ms: 5,
        fallback_used: false,
        fallback_reason: None,
    }
}

impl Fake {
    fn new(policy: PolicySnapshot) -> Self {
        Self(Arc::new(Mutex::new(FakeState {
            policy,
            epoch: 0,
            cloud_calls: 0,
            local_calls: 0,
            cleanups: Vec::new(),
            events: Vec::new(),
            transcript: "嗯明天开会。带上电脑".into(),
            local_error: None,
            panic_local: false,
            hold: false,
            response: Some(response()),
            failure: None,
            abort: None,
            on_cloud: None,
            on_local: None,
            on_cleanup: None,
            seen_during_cleanup: None,
        })))
    }
    fn with<T>(&self, f: impl FnOnce(&mut FakeState) -> T) -> T {
        f(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }
    fn wait_release(&self) {
        while self.with(|s| s.hold) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn calls(&self) -> (usize, usize, usize) {
        self.with(|s| (s.cloud_calls, s.local_calls, s.cleanups.len()))
    }
}

impl PipelineHost for Fake {
    fn policy(&self) -> PolicySnapshot {
        self.with(|s| s.policy.clone())
    }
    fn revocation(&self) -> (u64, &'static str) {
        (self.with(|s| s.epoch), "cloud_paused_during_cleanup")
    }
    fn cloud_transcribe(&self, _: &[f32]) -> Result<String, String> {
        self.wait_release();
        self.with(|s| {
            s.cloud_calls += 1;
            if let Some(mut hook) = s.on_cloud.take() {
                hook(s);
            }
            Ok(s.transcript.clone())
        })
    }
    fn local_transcribe(&self, _: &[f32]) -> Result<String, String> {
        self.wait_release();
        let (result, panics) = self.with(|s| {
            s.local_calls += 1;
            if let Some(mut hook) = s.on_local.take() {
                hook(s);
            }
            let result = match &s.local_error {
                Some(error) => Err(error.clone()),
                None => Ok(s.transcript.clone()),
            };
            (result, std::mem::take(&mut s.panic_local))
        });
        assert!(!panics, "synthetic panic");
        result
    }
    fn language(&self) -> String {
        "zh".into()
    }
    fn hint_terms(&self, raw: &str) -> Vec<String> {
        vec![format!("term-for-{}", raw.chars().count())]
    }
    fn cleanup(
        &self,
        request: &NoteCleanupRequest,
        _: Option<u64>,
        cancel: AbortRegistration,
    ) -> NoteCleanupOutcome {
        self.with(|s| {
            s.cleanups.push(request.clone());
            if let Some(mut hook) = s.on_cleanup.take() {
                hook(s);
            }
        });
        self.wait_release();
        let cancelled =
            futures_util::FutureExt::now_or_never(Abortable::new(std::future::ready(()), cancel));
        if matches!(cancelled, Some(Err(_))) {
            return NoteCleanupOutcome::Failed("cancelled");
        }
        self.with(|s| {
            if let Some(reason) = s.abort {
                NoteCleanupOutcome::Aborted(reason)
            } else if let Some(reason) = s.failure {
                NoteCleanupOutcome::Failed(reason)
            } else {
                NoteCleanupOutcome::Response(s.response.clone().unwrap())
            }
        })
    }
    fn emit(&self, _: &str, folder: &Path, active: bool) {
        let summary = storage::summarize_detached(folder, active);
        self.with(|s| {
            s.events
                .push(format!("{}:{}", summary.status, summary.display_state))
        });
    }
}

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    data: PathBuf,
    fake: Fake,
    worker: PipelineWorker,
    captured: Mutex<Option<CapturedPolicy>>,
}

const ID: &str = "20270101-120000-abcd";

impl Env {
    fn new(policy: PolicySnapshot) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        let (root, data) = (base.join("notes"), base.join("data"));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&data).unwrap();
        let fake = Fake::new(policy);
        let worker = PipelineWorker::with_host(Box::new(fake.clone()), Some(&data));
        Self {
            _dir: dir,
            root,
            data,
            fake,
            worker,
            captured: Mutex::new(None),
        }
    }

    fn folder(&self, id: &str) -> PathBuf {
        self.root.join("2027").join("01").join(id)
    }

    fn record_with(&self, id: &str, samples: usize) -> PathBuf {
        let target = self.target(id);
        persist_saved_note(&self.worker, &target, &vec![0.1; samples], None).unwrap();
        *self.captured.lock().unwrap() = Some(target.policy);
        target.folder
    }

    fn target(&self, id: &str) -> SaveTarget {
        SaveTarget {
            snapshot_root: self.root.clone(),
            custom_root: true,
            folder: self.folder(id),
            note_id: id.into(),
            created_at: "2027-01-01T12:00:00-05:00".into(),
            policy: self.worker.remember_capture(),
        }
    }

    fn save_for_exit(&self, id: &str) -> PathBuf {
        let target = self.target(id);
        let reason = Some(EndReason::AppExit.as_str().to_string());
        persist_saved_note(&self.worker, &target, &[0.1; 320], reason).unwrap();
        self.worker
            .finish_save(id, &target.folder, target.policy, true);
        target.folder
    }

    fn record(&self) -> PathBuf {
        let folder = self.record_with(ID, 320);
        self.run(&folder);
        folder
    }

    fn run(&self, folder: &Path) {
        let captured = self.captured.lock().unwrap().take().unwrap();
        self.worker
            .finish_save(&id_of(folder), folder, captured, false);
        self.idle(folder);
    }

    fn retry(&self, folder: &Path) -> Result<(), String> {
        let result = self.worker.retry(&id_of(folder), folder);
        self.idle(folder);
        result
    }

    fn idle(&self, folder: &Path) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.worker.is_active(folder) {
            assert!(Instant::now() < deadline, "pipeline did not finish");
            std::thread::sleep(Duration::from_millis(5));
        }
        self.worker.wait_idle_barrier();
    }

    fn seed(&self, id: &str, manifest: QuickNoteManifest, indexed: bool) -> PathBuf {
        let folder = self.folder(id);
        fs::create_dir_all(&folder).unwrap();
        storage::write_wav(&folder.join(SOURCE_WAV), &[0.1; 320]).unwrap();
        if indexed {
            self.worker
                .shared
                .index
                .insert(PendingEntry {
                    id: id.into(),
                    folder: folder.clone(),
                    stage: manifest.status.clone(),
                    queued_at: 1_000,
                    policy: manifest.policy.clone(),
                    ..Default::default()
                })
                .unwrap();
        }
        storage::write_manifest(&folder, &manifest).unwrap();
        folder
    }

    /// Simulate a process restart followed by the delayed recovery scan.
    fn restart_at(&mut self, now: i64) {
        self.worker = PipelineWorker::with_host(Box::new(self.fake.clone()), Some(&self.data));
        self.worker.recover(now);
        for entry in storage::list_entries(&self.root).unwrap() {
            self.idle(Path::new(&entry.folder_path));
        }
    }

    fn restart(&mut self) {
        self.restart_at(2_000);
    }
}

fn id_of(folder: &Path) -> String {
    folder.file_name().unwrap().to_str().unwrap().into()
}

fn manifest(id: &str, status: &str) -> QuickNoteManifest {
    QuickNoteManifest {
        schema_version: 1,
        id: id.into(),
        created_at: "2027-01-01T12:00:00-05:00".into(),
        duration_ms: 20,
        status: status.into(),
        policy: Some(cloud()),
        ..Default::default()
    }
}

fn read(folder: &Path) -> QuickNoteManifest {
    storage::read_manifest(folder).unwrap()
}

fn note(folder: &Path) -> String {
    fs::read_to_string(folder.join(NOTE_MD)).unwrap()
}

fn view(folder: &Path) -> QuickNoteEntrySummary {
    storage::summarize_detached(folder, false)
}

fn outcome(folder: &Path) -> (String, String) {
    let m = read(folder);
    (
        m.cleanup_status.unwrap_or_default(),
        m.cleanup_reason.unwrap_or_default(),
    )
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.into(), b.into())
}

fn seed_with_base(env: &Env, status: &str) -> (PathBuf, QuickNoteManifest) {
    let mut m = manifest(ID, status);
    let folder = env.seed(ID, m.clone(), true);
    fs::write(folder.join(ASR_TXT), "已有原文").unwrap();
    ensure_base_note(&folder, &mut m, "已有原文")
        .unwrap()
        .unwrap();
    (folder, m)
}

// ---- Q1 / Q2 ----

#[test]
fn fresh_install_uses_local_recognition_and_finishes_with_raw_note() {
    let env = Env::new(blocked("off", false, "cleanup_off"));
    let folder = env.record();
    assert_eq!(env.fake.calls(), (0, 1, 0));
    let m = read(&folder);
    assert_eq!(m.status, "complete");
    assert_eq!(m.asr_route.as_deref(), Some("local_sensevoice"));
    assert_eq!(outcome(&folder), pair("skipped", "cleanup_off"));
    assert!(note(&folder).contains("cleanup_mode: raw\n"));
    assert!(note(&folder).contains("## 原文\n\n嗯明天开会。带上电脑\n"));
    assert_eq!(view(&folder).display_state, "done");
    assert!(!env
        .fake
        .with(|s| s.events.iter().any(|e| e.ends_with(":cleaning"))));
    assert!(env.worker.shared.index.entries().is_empty());
}

#[test]
fn blocked_preferences_keep_the_raw_note_and_record_why() {
    for (policy, state) in [
        (off(), "done"),
        (blocked("local", true, "local_cleanup_unsupported"), "done"),
        (blocked("cloud", false, "local_only"), "done"),
        (
            blocked("cloud", false, "gateway_not_configured"),
            "cleanup_failed",
        ),
        (blocked("cloud", true, "cloud_paused"), "cleanup_failed"),
        (blocked("cloud", true, "cloud_cooldown"), "cleanup_failed"),
        (
            blocked("unavailable", true, "config_unavailable"),
            "cleanup_failed",
        ),
    ] {
        let env = Env::new(policy.clone());
        let folder = env.record();
        assert_eq!(env.fake.calls().2, 0);
        assert_eq!(env.fake.calls().0, usize::from(policy.asr_cloud_allowed));
        assert_eq!(
            outcome(&folder),
            pair("skipped", policy.blocked_reason.as_deref().unwrap())
        );
        assert!(note(&folder).contains("cleanup_mode: raw"));
        let summary = view(&folder);
        assert_eq!(summary.display_state, state);
        assert_eq!(summary.retry_kind.as_deref(), Some("cleanup"));
    }
}

#[test]
fn snapshot_is_credential_free_and_cannot_be_widened() {
    let json = serde_json::to_value(cloud()).unwrap();
    let mut keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["asr_cloud_allowed", "cleanup_mode", "cloud_allowed"]);

    let local = blocked("cloud", false, "local_only");
    assert_eq!(tighten(Some(&local), &cloud()), local);
    assert_eq!(tighten(Some(&cloud()), &off()), off());
    let missing = tighten(None, &cloud());
    assert!(!missing.asr_cloud_allowed && !missing.cloud_allowed);
    assert_eq!(missing.blocked_reason.as_deref(), Some("policy_missing"));
    let mut forged = cloud();
    forged.asr_cloud_allowed = false;
    assert!(!tighten(Some(&forged), &cloud()).cloud_allowed);
}

#[test]
fn loosening_settings_after_capture_sends_nothing() {
    let env = Env::new(blocked("off", false, "cleanup_off"));
    let folder = env.record_with(ID, 320);
    env.fake.with(|s| s.policy = cloud());
    env.run(&folder);
    assert_eq!(env.fake.calls(), (0, 1, 0));
    assert_eq!(outcome(&folder), pair("skipped", "cleanup_off"));
}

#[test]
fn tightening_mid_flight_is_honoured_and_sticks() {
    let env = Env::new(cloud());
    env.fake
        .with(|s| s.on_cloud = Some(Box::new(|s| s.policy = off())));
    let folder = env.record();
    assert_eq!(env.fake.calls(), (1, 0, 0));
    assert_eq!(outcome(&folder), pair("skipped", "cleanup_off"));
    assert!(!read(&folder).policy.unwrap().cloud_allowed);

    // Paused and resumed again before cleanup: still revoked.
    let env = Env::new(cloud());
    env.fake
        .with(|s| s.on_cloud = Some(Box::new(|s| s.epoch += 1)));
    let folder = env.record();
    assert_eq!(env.fake.calls().2, 0);
    assert_eq!(
        outcome(&folder),
        pair("skipped", "cloud_paused_during_cleanup")
    );
}

#[test]
fn switching_to_local_between_chunks_stops_uploads() {
    let env = Env::new(cloud());
    env.fake.with(|s| {
        s.on_cloud = Some(Box::new(|s| {
            s.policy = blocked("cloud", false, "local_only")
        }))
    });
    let folder = env.record_with(ID, (14 * 1024 * 1024) / 2 + 16);
    env.run(&folder);
    assert_eq!(env.fake.calls(), (1, 1, 0));
    assert_eq!(read(&folder).asr_route.as_deref(), Some("local_sensevoice"));
}

#[test]
fn aborted_cleanup_keeps_the_raw_note() {
    let env = Env::new(cloud());
    env.fake
        .with(|s| s.abort = Some("cloud_paused_during_cleanup"));
    let folder = env.record();
    assert!(note(&folder).contains("cleanup_mode: raw"));
    assert_eq!(
        outcome(&folder),
        pair("skipped", "cloud_paused_during_cleanup")
    );
    assert_eq!(view(&folder).display_state, "cleanup_failed");
}

#[test]
fn manual_retry_explains_blocking_and_uses_settings_at_click() {
    let env = Env::new(off());
    let folder = env.record();
    let before = fs::read(folder.join(MANIFEST_JSON)).unwrap();
    assert_eq!(
        env.retry(&folder).unwrap_err(),
        "quick_note_cleanup_blocked:cleanup_off"
    );
    env.fake
        .with(|s| s.policy = blocked("cloud", true, "cloud_paused"));
    assert_eq!(
        env.retry(&folder).unwrap_err(),
        "quick_note_cleanup_blocked:cloud_paused"
    );
    assert_eq!(fs::read(folder.join(MANIFEST_JSON)).unwrap(), before);
    assert!(!env.worker.is_active(&folder));

    env.fake.with(|s| s.policy = cloud());
    env.retry(&folder).unwrap();
    assert_eq!(env.fake.calls(), (1, 0, 1));
    assert_eq!(outcome(&folder), pair("done", ""));
    assert_eq!(env.retry(&folder).unwrap_err(), "quick_note_not_retryable");
}

// ---- base note and fallback ----

#[test]
fn raw_note_is_available_before_cleanup_and_every_stage_is_announced() {
    let env = Env::new(cloud());
    let folder = env.record_with(ID, 320);
    let watched = folder.clone();
    env.fake.with(|s| {
        s.on_cleanup = Some(Box::new(move |s| {
            s.seen_during_cleanup = Some(note(&watched))
        }))
    });
    env.run(&folder);
    let (seen, events, request) = env.fake.with(|s| {
        (
            s.seen_during_cleanup.clone().unwrap(),
            s.events.clone(),
            s.cleanups[0].clone(),
        )
    });
    assert!(seen.contains("cleanup_mode: raw"));
    assert_eq!(request.hint_terms, Some(vec!["term-for-10".to_string()]));
    for expected in [
        "saved:saved",
        "transcribing:transcribing",
        "transcribed:cleaning",
        "noting:cleaning",
        "complete:done",
    ] {
        assert!(
            events.iter().any(|e| e == expected),
            "{expected} in {events:?}"
        );
    }
    let summary = view(&folder);
    assert!(note(&folder).contains("cleanup_mode: cleaned"));
    assert_eq!(summary.title.as_deref(), Some("整理标题"));
    assert_eq!(summary.preview.as_deref(), Some("整理后的正文。"));
    assert_eq!(summary.asr_route.as_deref(), Some("cloud_batch"));
    assert_eq!(summary.cleanup_route.as_deref(), Some("cloud"));
    assert_eq!(summary.retry_kind, None);
}

#[test]
fn raw_note_is_deterministic() {
    let mut m = manifest(ID, "transcribed");
    let first = render_raw_note(&m, "内容");
    m.status = "complete".into();
    m.cleanup_reason = Some("x".into());
    assert_eq!(first, render_raw_note(&m, "内容"));
}

#[test]
fn fallback_empty_and_failed_cleanups_keep_the_raw_note() {
    let mut fallback = response();
    fallback.fallback_used = true;
    fallback.fallback_reason = Some("openai_monthly_budget_exhausted".into());
    let mut empty = response();
    empty.faithful_markdown = "  \n".into();
    for (resp, failure, expected) in [
        (
            fallback,
            None,
            pair("fallback", "openai_monthly_budget_exhausted"),
        ),
        (empty, None, pair("failed", "note_cleanup_empty")),
        (
            response(),
            Some("note_cleanup_timeout"),
            pair("failed", "note_cleanup_timeout"),
        ),
        (
            response(),
            Some("note_cleanup_rate_limited"),
            pair("failed", "note_cleanup_rate_limited"),
        ),
    ] {
        let env = Env::new(cloud());
        env.fake.with(|s| {
            s.response = Some(resp);
            s.failure = failure;
        });
        let folder = env.record();
        assert_eq!(outcome(&folder), expected);
        assert_eq!(
            note(&folder),
            render_raw_note(&read(&folder), "嗯明天开会。带上电脑")
        );
        let summary = view(&folder);
        assert_eq!(summary.display_state, "cleanup_failed");
        assert_eq!(summary.retry_kind.as_deref(), Some("cleanup"));
        assert_eq!(summary.title.as_deref(), Some("嗯明天开会。"));
    }
}

#[test]
fn legacy_manifests_are_inferred_without_rewriting() {
    let env = Env::new(cloud());
    for (i, (route, expected, state)) in [
        ("cloud", "done", "done"),
        ("cloud_fallback", "fallback", "cleanup_failed"),
        ("plain", "skipped", "done"),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("20270101-12000{i}-abcd");
        let folder = env.folder(&id);
        fs::create_dir_all(&folder).unwrap();
        let body = "---\ncleanup_mode: cleaned\n---\n\n# t\n\n## 忠实整理\n\nbody\n";
        fs::write(folder.join(NOTE_MD), body).unwrap();
        fs::write(folder.join(ASR_TXT), "body").unwrap();
        let legacy = format!(
            r#"{{"schema_version":1,"id":"{id}","created_at":"x","duration_ms":1,"status":"complete","failed_step":null,"error":null,"audio_sha256":null,"asr_route":"cloud_batch","cleanup_route":"{route}","title":"t","note_sha256":"{}"}}"#,
            storage::sha256_hex(body.as_bytes())
        );
        fs::write(folder.join(MANIFEST_JSON), &legacy).unwrap();
        let summary = view(&folder);
        assert_eq!(summary.cleanup_status.as_deref(), Some(expected));
        assert_eq!(summary.display_state, state);
        assert_eq!(
            fs::read_to_string(folder.join(MANIFEST_JSON)).unwrap(),
            legacy
        );
        let reserialized = serde_json::to_value(read(&folder)).unwrap();
        assert!(reserialized.get("cleanup_status").is_none());
        assert_eq!(reserialized["schema_version"], 1);
    }
}

// ---- edit protection ----

#[test]
fn only_proven_bytes_may_be_replaced() {
    let env = Env::new(cloud());
    let folder = env.seed(ID, manifest(ID, "transcribed"), false);
    let mut m = read(&folder);
    let path = folder.join(NOTE_MD);
    assert_eq!(storage::note_ownership(&folder, &m), NoteOwnership::Absent);

    fs::write(&path, "a\nb").unwrap();
    assert_eq!(
        storage::note_ownership(&folder, &m),
        NoteOwnership::Protected("note_unverified")
    );
    assert!(view(&folder).note_edited);

    m.pending_note_sha256 = Some(storage::sha256_hex(b"a\nb"));
    assert!(matches!(
        storage::note_ownership(&folder, &m),
        NoteOwnership::Owned(_)
    ));
    m.note_sha256 = m.pending_note_sha256.take();
    fs::write(&path, "a\r\nb").unwrap();
    assert_eq!(
        storage::note_ownership(&folder, &m),
        NoteOwnership::Protected("note_edited")
    );

    fs::remove_file(&path).unwrap();
    assert_eq!(
        storage::note_ownership(&folder, &m),
        NoteOwnership::Protected("note_missing")
    );
    fs::create_dir(&path).unwrap();
    assert_eq!(
        storage::note_ownership(&folder, &m),
        NoteOwnership::Protected("note_unreadable")
    );
    let result = storage::commit_note(&folder, &mut m, "new", PendingNote::default()).unwrap();
    assert_eq!(result, Err("note_unreadable"));
}

#[test]
fn automatic_flow_skips_paid_cleanup_for_user_content() {
    let mut env = Env::new(cloud());
    let folder = env.seed(ID, manifest(ID, "transcribed"), true);
    fs::write(folder.join(ASR_TXT), "原文").unwrap();
    fs::write(folder.join(NOTE_MD), "我自己写的").unwrap();
    env.restart();
    assert_eq!(env.fake.calls(), (0, 0, 0));
    assert_eq!(note(&folder), "我自己写的");
    assert_eq!(outcome(&folder), pair("protected", "note_unverified"));
}

#[test]
fn edit_during_automatic_cleanup_is_kept_with_its_title() {
    let env = Env::new(cloud());
    let folder = env.record_with(ID, 320);
    let target = folder.join(NOTE_MD);
    env.fake
        .with(|s| s.on_cleanup = Some(Box::new(move |_| fs::write(&target, "手改").unwrap())));
    env.run(&folder);
    assert_eq!(note(&folder), "手改");
    assert_eq!(read(&folder).title.as_deref(), Some("嗯明天开会。"));
    assert_eq!(outcome(&folder), pair("protected", "note_edited"));
}

#[test]
fn manual_retry_saves_numbered_reference_drafts() {
    let env = Env::new(off());
    let folder = env.record();
    fs::write(folder.join(NOTE_MD), "手改").unwrap();
    env.fake.with(|s| s.policy = cloud());
    env.retry(&folder).unwrap();
    env.retry(&folder).unwrap();
    assert_eq!(note(&folder), "手改");
    assert!(fs::read_to_string(folder.join("note.retry-1.md"))
        .unwrap()
        .contains("cleaned"));
    assert!(folder.join("note.retry-2.md").is_file());
    let m = read(&folder);
    assert_eq!(m.title.as_deref(), Some("嗯明天开会。"));
    assert_eq!(m.retry_note_file.as_deref(), Some("note.retry-2.md"));
    assert_eq!(outcome(&folder), pair("protected", "reference_saved"));
}

#[test]
fn writes_never_recreate_a_deleted_folder() {
    let env = Env::new(cloud());
    let folder = env.folder(ID);
    assert!(storage::write_manifest(&folder, &manifest(ID, "saved")).is_err());
    assert!(storage::write_reference_note(&folder, "x").is_err());
    assert!(!folder.exists());
}

#[test]
fn unreadable_transcript_is_not_overwritten() {
    let env = Env::new(cloud());
    let folder = env.seed(ID, manifest(ID, "failed"), false);
    fs::write(folder.join(ASR_TXT), [0xff, 0xfe, 0xfd]).unwrap();
    assert!(storage::write_asr_if_absent(&folder, "new").is_err());
    assert_eq!(view(&folder).retry_kind, None);
    assert_eq!(view(&folder).error.as_deref(), Some("asr_unreadable"));
}

// ---- Q3 recovery ----

#[test]
fn recovery_resumes_unstarted_work_once() {
    let mut env = Env::new(cloud());
    let folder = env.seed(ID, manifest(ID, "saved"), true);
    env.worker = PipelineWorker::with_host(Box::new(env.fake.clone()), Some(&env.data));
    assert!(
        env.worker.is_active(&folder),
        "shown as queued before the scan"
    );
    assert_eq!(
        env.worker.retry(ID, &folder).unwrap_err(),
        "quick_note_already_active"
    );
    env.worker.recover(2_000);
    env.worker.recover(2_000);
    env.idle(&folder);
    env.restart();
    assert_eq!(env.fake.calls(), (1, 0, 1));
    assert_eq!(view(&folder).display_state, "done");
}

#[test]
fn interrupted_transcription_gets_one_automatic_retry() {
    let mut env = Env::new(cloud());
    let folder = env.seed(ID, manifest(ID, "transcribing"), true);
    let index = PendingIndex::load(Some(&env.data));
    let mut resumed = 0;
    assert!(recovery::recover_entry(
        &index,
        &index.entries()[0],
        2_000,
        &mut resumed
    ));
    assert_eq!(read(&folder).auto_retries, 1);
    // The retry is interrupted as well.
    env.restart();
    assert_eq!(env.fake.calls(), (0, 0, 0));
    let summary = view(&folder);
    assert_eq!(summary.display_state, "needs_retry");
    assert_eq!(summary.error.as_deref(), Some("interrupted"));
    assert_eq!(summary.retry_kind.as_deref(), Some("transcribe"));
    env.retry(&folder).unwrap();
    assert_eq!(env.fake.calls(), (1, 0, 1));
}

#[test]
fn existing_transcript_is_never_transcribed_again() {
    let mut env = Env::new(cloud());
    let folder = env.seed(ID, manifest(ID, "transcribing"), true);
    fs::write(folder.join(ASR_TXT), "首次原文").unwrap();
    env.restart();
    assert_eq!(env.fake.calls(), (0, 0, 1));
    assert_eq!(
        env.fake.with(|s| s.cleanups[0].raw_text.clone()),
        "首次原文"
    );
}

#[test]
fn interrupted_cleanup_waits_for_the_user() {
    let mut env = Env::new(cloud());
    let (folder, _) = seed_with_base(&env, "noting");
    let before = note(&folder);
    env.restart();
    assert_eq!(env.fake.calls(), (0, 0, 0));
    assert_eq!(note(&folder), before);
    assert_eq!(outcome(&folder), pair("interrupted", "interrupted"));
    assert_eq!(view(&folder).display_state, "cleanup_failed");
    env.retry(&folder).unwrap();
    assert_eq!(outcome(&folder), pair("done", ""));
}

#[test]
fn landed_cleanup_is_committed_without_another_call() {
    let mut env = Env::new(cloud());
    let (folder, mut m) = seed_with_base(&env, "noting");
    let cleaned = render_cleaned_note(&m, &response());
    m.pending_note_sha256 = Some(storage::sha256_hex(cleaned.as_bytes()));
    m.pending_note = Some(PendingNote {
        title: Some("整理标题".into()),
        cleaned: true,
    });
    storage::write_manifest(&folder, &m).unwrap();
    fs::write(folder.join(NOTE_MD), &cleaned).unwrap();
    env.restart();
    assert_eq!(env.fake.calls(), (0, 0, 0));
    let m = read(&folder);
    assert_eq!(m.status, "complete");
    assert_eq!(m.title.as_deref(), Some("整理标题"));
    assert_eq!(m.pending_note_sha256, None);
    assert_eq!(outcome(&folder), pair("done", ""));
}

#[test]
fn announced_but_unwritten_cleanup_counts_as_interrupted() {
    let mut env = Env::new(cloud());
    let (folder, mut m) = seed_with_base(&env, "noting");
    m.pending_note_sha256 = Some("f".repeat(64));
    m.pending_note = Some(PendingNote {
        title: Some("新".into()),
        cleaned: true,
    });
    storage::write_manifest(&folder, &m).unwrap();
    env.restart();
    assert_eq!(outcome(&folder), pair("interrupted", "interrupted"));
    assert_eq!(read(&folder).title.as_deref(), Some("已有原文"));
}

#[test]
fn failed_and_unindexed_entries_only_offer_manual_retry() {
    let mut env = Env::new(cloud());
    let mut failed = manifest(ID, "failed");
    failed.error = Some("local_model_unavailable".into());
    let a = env.seed(ID, failed, true);
    let other = "20270101-120001-abcd";
    let b = env.seed(other, manifest(other, "transcribing"), false);
    let before = fs::read(b.join(MANIFEST_JSON)).unwrap();
    env.restart();
    assert_eq!(env.fake.calls(), (0, 0, 0));
    assert_eq!(fs::read(b.join(MANIFEST_JSON)).unwrap(), before);
    for folder in [&a, &b] {
        let summary = view(folder);
        assert_eq!(summary.display_state, "needs_retry");
        assert_eq!(summary.retry_kind.as_deref(), Some("transcribe"));
    }
    assert!(env.worker.shared.index.entries().is_empty());
}

#[test]
fn recovery_respects_age_and_count_limits() {
    let mut env = Env::new(cloud());
    let old = env.seed(ID, manifest(ID, "saved"), true);
    env.restart_at(1_000 + recovery::MAX_AGE_SECS + 1);
    assert_eq!(view(&old).error.as_deref(), Some("recovery_limit"));
    assert_eq!(env.fake.calls(), (0, 0, 0));

    let folders: Vec<_> = (1..=5)
        .map(|i| {
            let id = format!("20270101-12000{i}-abcd");
            env.seed(&id, manifest(&id, "saved"), true)
        })
        .collect();
    env.restart();
    assert_eq!(env.fake.calls().0, recovery::MAX_RESUMED_PER_START);
    assert_eq!(view(&folders[4]).error.as_deref(), Some("recovery_limit"));
}

#[test]
fn recovery_without_snapshot_stays_local() {
    let mut env = Env::new(cloud());
    let mut m = manifest(ID, "saved");
    m.policy = None;
    let folder = env.seed(ID, m, true);
    env.restart();
    assert_eq!(env.fake.calls(), (0, 1, 0));
    assert_eq!(outcome(&folder), pair("skipped", "policy_missing"));
}

#[test]
fn stranded_backup_is_restored_before_reconciling() {
    let mut env = Env::new(cloud());
    let (folder, _) = seed_with_base(&env, "noting");
    fs::rename(
        folder.join(MANIFEST_JSON),
        folder.join("manifest.bak-replace"),
    )
    .unwrap();
    assert!(!view(&folder).note_edited);
    env.restart();
    assert!(!folder.join("manifest.bak-replace").exists());
    assert_eq!(outcome(&folder), pair("interrupted", "interrupted"));
}

#[test]
fn missing_manifest_is_rebuilt_only_from_complete_audio() {
    let mut env = Env::new(cloud());
    let folder = env.seed(ID, manifest(ID, "saved"), true);
    fs::remove_file(folder.join(MANIFEST_JSON)).unwrap();
    fs::write(folder.join(NOTE_MD), "用户内容").unwrap();
    let other = "20270101-120001-abcd";
    let broken = env.seed(other, manifest(other, "saved"), true);
    fs::remove_file(broken.join(MANIFEST_JSON)).unwrap();
    let wav = fs::read(broken.join(SOURCE_WAV)).unwrap();
    fs::write(broken.join(SOURCE_WAV), &wav[..100]).unwrap();
    env.restart();

    let m = read(&folder);
    assert_eq!(m.id, ID);
    assert_eq!(m.duration_ms, 20);
    assert!(m.created_at.starts_with("2027-01-01T12:00:00"));
    assert_eq!(note(&folder), "用户内容");
    assert_eq!(env.fake.calls(), (1, 0, 0));
    assert!(!broken.join(MANIFEST_JSON).exists());
}

#[test]
fn queued_manual_cleanup_is_not_replayed_after_restart() {
    let mut env = Env::new(cloud());
    let (folder, _) = seed_with_base(&env, "noting");
    env.worker
        .shared
        .index
        .modify(&folder, |e| e.manual_cleanup = true)
        .unwrap();
    env.restart();
    assert_eq!(env.fake.calls().2, 0);
    assert_eq!(outcome(&folder).0, "interrupted");
}

#[test]
fn legacy_cleanup_failure_can_generate_the_raw_note_offline() {
    let env = Env::new(blocked("off", false, "cleanup_off"));
    let mut m = manifest(ID, "failed");
    m.policy = None;
    m.failed_step = Some("note_cleanup".into());
    m.error = Some("gateway_cleanup_unavailable".into());
    let folder = env.seed(ID, m, false);
    fs::write(folder.join(ASR_TXT), "旧原文").unwrap();
    assert_eq!(view(&folder).retry_kind.as_deref(), Some("generate"));
    env.retry(&folder).unwrap();
    assert!(note(&folder).contains("旧原文"));
    assert_eq!(view(&folder).display_state, "done");
}

// ---- queue reliability ----

#[test]
fn errors_empty_results_and_panics_are_recorded_and_the_worker_survives() {
    let env = Env::new(blocked("off", false, "cleanup_off"));
    env.fake.with(|s| s.panic_local = true);
    let a = env.record();
    assert_eq!(view(&a).error.as_deref(), Some("pipeline_panicked"));
    assert_eq!(view(&a).display_state, "needs_retry");

    env.fake.with(|s| s.transcript = "  ".into());
    env.retry(&a).unwrap();
    assert_eq!(view(&a).error.as_deref(), Some("empty_transcript"));
    assert_eq!(view(&a).retry_kind.as_deref(), Some("transcribe"));

    env.fake
        .with(|s| s.local_error = Some("local_model_unavailable".into()));
    env.retry(&a).unwrap();
    assert_eq!(view(&a).error.as_deref(), Some("local_model_unavailable"));

    fs::write(a.join(SOURCE_WAV), b"junk").unwrap();
    env.retry(&a).unwrap();
    assert_eq!(view(&a).error.as_deref(), Some("audio_unreadable"));
    assert!(env.worker.shared.index.entries().is_empty());
}

#[test]
fn duplicate_jobs_are_refused_and_deletion_cancels_active_work() {
    let env = Env::new(cloud());
    env.fake.with(|s| s.hold = true);
    let folder = env.record_with(ID, 320);
    let captured = env.captured.lock().unwrap().take().unwrap();
    env.worker.finish_save(ID, &folder, captured, false);
    assert!(!env
        .worker
        .enqueue(PipelineJob::new(ID.into(), folder.clone(), JobKind::New)));
    assert_eq!(
        env.worker.retry(ID, &folder).unwrap_err(),
        "quick_note_already_active"
    );

    env.worker
        .delete(&folder, || {
            assert_eq!(
                env.worker.delete(&folder, || Ok(())).unwrap_err(),
                "quick_note_deleting"
            );
            storage::delete_entry(&env.root, ID)
        })
        .unwrap();
    env.fake.with(|s| s.hold = false);
    env.idle(&folder);
    assert!(!folder.exists());
    assert_eq!(env.fake.calls().2, 0);
    assert!(env.worker.shared.index.entries().is_empty());
}

#[test]
fn every_inactive_intermediate_state_needs_attention() {
    let env = Env::new(cloud());
    for status in ["saved", "transcribing", "transcribed", "noting", "failed"] {
        let folder = env.folder(ID);
        let _ = fs::remove_dir_all(&folder);
        env.seed(ID, manifest(ID, status), false);
        let summary = view(&folder);
        assert_eq!(summary.display_state, "needs_retry", "{status}");
        assert!(!summary.is_active);
        assert!(summary.retry_kind.is_some());
    }
}

// ---- capture integration ----

#[test]
fn every_end_reason_indexes_the_policy_captured_at_start() {
    let env = Env::new(cloud());
    for (i, reason) in [
        EndReason::User,
        EndReason::MaxDuration,
        EndReason::DeviceLost,
        EndReason::SystemSleep,
        EndReason::AppExit,
    ]
    .into_iter()
    .enumerate()
    {
        env.fake.with(|s| s.policy = cloud());
        let id = format!("20270101-12000{i}-abcd");
        let target = env.target(&id);
        env.fake.with(|s| s.policy = off());
        let end = (reason != EndReason::User).then(|| reason.as_str().to_string());
        persist_saved_note(&env.worker, &target, &[0.1; 320], end.clone()).unwrap();
        let stored = PendingIndex::load(Some(&env.data)).entries();
        let entry = stored.iter().find(|e| e.id == id).unwrap();
        assert_eq!(entry.policy, Some(cloud()));
        assert_eq!(entry.capture_end_reason, end);
        let m = read(&target.folder);
        assert_eq!(m.policy, Some(cloud()));
        assert_eq!(m.capture_end_reason, end);
    }
}

#[test]
fn failed_save_leaves_no_index_entry() {
    let env = Env::new(cloud());
    let target = env.target(ID);
    assert!(persist_saved_note(&env.worker, &target, &[], None).is_err());
    assert!(env.worker.shared.index.entries().is_empty());
    assert!(!env.worker.is_active(&target.folder));
}

#[test]
fn note_saved_on_exit_resumes_after_restart() {
    let mut env = Env::new(cloud());
    let folder = env.save_for_exit(ID);
    let other = env.save_for_exit("20270101-120001-abcd");
    fs::remove_file(other.join(MANIFEST_JSON)).unwrap();
    assert_eq!(env.fake.calls(), (0, 0, 0));
    assert_eq!(read(&folder).status, "saved");
    env.restart_at(chrono::Utc::now().timestamp());
    assert_eq!(env.fake.calls(), (2, 0, 2));
    for folder in [&folder, &other] {
        let summary = view(folder);
        assert_eq!(summary.display_state, "done");
        assert_eq!(summary.capture_end_reason.as_deref(), Some("app_exit"));
    }
}

#[test]
fn note_saved_on_exit_keeps_manual_retry_past_the_limit() {
    let mut env = Env::new(cloud());
    let folder = env.save_for_exit(ID);
    env.restart_at(chrono::Utc::now().timestamp() + recovery::MAX_AGE_SECS + 60);
    assert_eq!(env.fake.calls(), (0, 0, 0));
    let summary = view(&folder);
    assert_eq!(summary.display_state, "needs_retry");
    assert_eq!(summary.retry_kind.as_deref(), Some("transcribe"));
    env.retry(&folder).unwrap();
    assert_eq!(view(&folder).display_state, "done");
    assert_eq!(
        read(&folder).capture_end_reason.as_deref(),
        Some("app_exit")
    );
}

#[test]
fn exiting_before_recovery_leaves_jobs_indexed() {
    let mut env = Env::new(cloud());
    let folder = env.save_for_exit(ID);
    env.worker = PipelineWorker::with_host(Box::new(env.fake.clone()), Some(&env.data));
    env.worker.stop_recovery();
    env.worker.recover(chrono::Utc::now().timestamp());
    assert_eq!(read(&folder).status, "saved");
    assert_eq!(PendingIndex::load(Some(&env.data)).entries().len(), 1);
}
