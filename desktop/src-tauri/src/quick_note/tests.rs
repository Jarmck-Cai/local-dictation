use super::directory::{self, DirectoryPolicy, ForbiddenKind};
use super::gesture::has_speech_energy;
use super::gesture::{
    CaptureEffect as E, CaptureInput as I, CaptureMachine, CapturePhase as P,
    CaptureSource::{Hold, Toggle, Ui},
    EndReason, Watchdog, WatchdogVerdict as V,
};
use std::time::Duration;

use super::pipeline::{
    join_transcripts, render_cleaned_note, render_raw_note, split_samples_for_gateway,
    NoteCleanupRequest, NoteCleanupResponse,
};
use super::storage::{
    self, atomic_write, list_entries, new_note_id, note_folder, sha256_hex, write_manifest,
    write_wav, QuickNoteManifest, ASR_TXT, NOTE_MD, SOURCE_WAV,
};
use crate::recording_gate::RecordingGate;
use crate::settings::get_default_settings;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

fn temp_root(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "qingshu-quick-note-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn sample_manifest(id: &str) -> QuickNoteManifest {
    QuickNoteManifest {
        schema_version: 1,
        id: id.into(),
        created_at: "2027-01-01T12:00:00-05:00".into(),
        duration_ms: 1200,
        status: "saved".into(),
        failed_step: None,
        error: None,
        audio_sha256: Some("abc".into()),
        asr_route: None,
        cleanup_route: None,
        title: None,
        note_sha256: None,
        ..Default::default()
    }
}

#[test]
fn default_quick_note_binding_is_f9_and_existing_bindings_untouched() {
    let settings = get_default_settings();
    let quick = settings
        .bindings
        .get("quick_note")
        .expect("quick_note binding");
    assert_eq!(quick.current_binding, "f9");
    assert_eq!(quick.default_binding, "f9");
    assert_eq!(settings.bindings["transcribe"].current_binding, {
        #[cfg(target_os = "macos")]
        {
            "option+space"
        }
        #[cfg(not(target_os = "macos"))]
        {
            "f8"
        }
    });
    assert_eq!(settings.bindings["cancel"].current_binding, "escape");
    assert_eq!(
        settings.bindings["copy_latest_result"].current_binding,
        "ctrl+shift+f8"
    );
    assert_eq!(
        settings.bindings["paste_latest_result"].current_binding,
        "ctrl+shift+f9"
    );
    assert_eq!(
        settings.bindings["toggle_cloud"].current_binding,
        "ctrl+alt+f8"
    );
    assert!(settings.quick_note_directory.is_none());
}

#[test]
fn upgrade_merge_adds_f9_quick_note_without_changing_custom_keys() {
    let mut stored = std::collections::HashMap::from([(
        "transcribe".into(),
        crate::settings::ShortcutBinding {
            id: "transcribe".into(),
            name: "Transcribe".into(),
            description: String::new(),
            default_binding: "f8".into(),
            current_binding: "f13".into(),
        },
    )]);
    crate::settings::merge_missing_bindings_for_test(&mut stored);
    assert_eq!(stored["transcribe"].current_binding, "f13");
    assert_eq!(stored["quick_note"].current_binding, "f9");
    assert_eq!(stored["quick_note"].default_binding, "f9");
}

#[test]
fn migrate_empty_quick_note_default_to_f9_without_overwriting_custom_keys() {
    let mut stored = std::collections::HashMap::from([(
        "quick_note".into(),
        crate::settings::ShortcutBinding {
            id: "quick_note".into(),
            name: "Quick Note".into(),
            description: String::new(),
            default_binding: String::new(),
            current_binding: String::new(),
        },
    )]);
    assert!(crate::settings::migrate_quick_note_bindings_for_test(
        &mut stored
    ));
    assert_eq!(stored["quick_note"].default_binding, "f9");
    assert_eq!(stored["quick_note"].current_binding, "f9");

    stored.get_mut("quick_note").unwrap().current_binding = "f10".into();
    stored.get_mut("quick_note").unwrap().default_binding = String::new();
    assert!(crate::settings::migrate_quick_note_bindings_for_test(
        &mut stored
    ));
    assert_eq!(stored["quick_note"].default_binding, "f9");
    assert_eq!(stored["quick_note"].current_binding, "f10");

    stored.get_mut("quick_note").unwrap().default_binding = "f9".into();
    stored.get_mut("quick_note").unwrap().current_binding = String::new();
    assert!(!crate::settings::migrate_quick_note_bindings_for_test(
        &mut stored
    ));
    assert_eq!(stored["quick_note"].current_binding, "");
}

fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

fn recording(source: super::gesture::CaptureSource) -> CaptureMachine {
    let mut m = CaptureMachine::default();
    assert_eq!(
        m.handle(I::Press(source), ms(0)),
        E::Start { session: 1, source }
    );
    assert!(m.started(1));
    m
}

#[test]
fn hold_ignores_auto_repeat_and_stops_on_release() {
    let mut m = recording(Hold);
    assert_eq!(m.handle(I::Press(Hold), ms(50)), E::None);
    assert_eq!(m.handle(I::Release(Hold), ms(900)), E::Stop { session: 1 });
    assert_eq!(m.handle(I::Release(Hold), ms(901)), E::None);
    m.finish(1);
    assert_eq!(m.phase(), P::Idle);
    assert_eq!(
        m.handle(I::Press(Hold), ms(1000)),
        E::Start {
            session: 2,
            source: Hold
        }
    );
}

#[test]
fn early_release_during_start_aborts() {
    let mut m = CaptureMachine::default();
    m.handle(I::Press(Hold), ms(0));
    assert_eq!(m.handle(I::Release(Hold), ms(10)), E::Abort { session: 1 });
    assert!(!m.started(1));
    m.finish(1);
    assert_eq!(m.phase(), P::Idle);
}

#[test]
fn held_key_after_forced_stop_cannot_retrigger() {
    let mut m = recording(Hold);
    assert!(m.force_stop(1));
    assert!(!m.force_stop(1));
    m.finish(1);
    assert_eq!(m.handle(I::Press(Hold), ms(5000)), E::None);
    assert_eq!(m.handle(I::Release(Hold), ms(5100)), E::None);
    assert!(matches!(
        m.handle(I::Press(Hold), ms(5200)),
        E::Start { .. }
    ));
}

#[test]
fn toggle_starts_survives_release_and_stops_on_second_press() {
    let mut m = recording(Toggle);
    assert_eq!(m.handle(I::Press(Toggle), ms(2000)), E::None, "auto-repeat");
    assert_eq!(m.handle(I::Release(Toggle), ms(2100)), E::None);
    assert_eq!(m.phase(), P::Recording);
    assert_eq!(m.handle(I::Press(Toggle), ms(9000)), E::Stop { session: 1 });
    assert_eq!(m.handle(I::Stop, ms(9001)), E::None, "saved once");
}

#[test]
fn toggle_debounce_absorbs_double_sends() {
    let mut m = recording(Toggle);
    m.handle(I::Release(Toggle), ms(20));
    assert_eq!(m.handle(I::Press(Toggle), ms(150)), E::None);
    m.handle(I::Release(Toggle), ms(170));
    assert_eq!(m.phase(), P::Recording);
    assert_eq!(m.handle(I::Press(Toggle), ms(3000)), E::Stop { session: 1 });
    m.finish(1);
    m.handle(I::Release(Toggle), ms(3020));
    assert_eq!(m.handle(I::Press(Toggle), ms(3200)), E::None);
    m.handle(I::Release(Toggle), ms(3220));
    assert!(matches!(
        m.handle(I::Press(Toggle), ms(3500)),
        E::Start { session: 2, .. }
    ));
}

#[test]
fn other_sources_never_take_over_a_capture() {
    for (owner, other) in [(Hold, Toggle), (Toggle, Hold), (Ui, Toggle), (Toggle, Ui)] {
        let mut m = recording(owner);
        assert_eq!(
            m.handle(I::Press(other), ms(2000)),
            E::Ignored { session: 1 }
        );
        assert_eq!(m.handle(I::Release(other), ms(2500)), E::None);
        assert_eq!(m.owner(), Some(owner));
        assert_eq!(m.phase(), P::Recording);
        assert_eq!(m.handle(I::Stop, ms(3000)), E::Stop { session: 1 });
    }
}

#[test]
fn stale_sessions_are_ignored_and_reset_clears_latches() {
    let mut m = recording(Toggle);
    assert!(!m.force_stop(7));
    m.finish(7);
    assert_eq!(m.phase(), P::Recording);
    assert_eq!(m.reset_keys(), E::None);
    assert_eq!(m.handle(I::Press(Toggle), ms(2000)), E::Stop { session: 1 });

    let mut m = recording(Hold);
    assert_eq!(m.reset_keys(), E::Stop { session: 1 });
}

#[test]
fn watchdog_warns_once_then_stops_at_limit() {
    let s = Duration::from_secs;
    let mut w = Watchdog::default();
    assert_eq!(w.check(s(569), ms(200), true, false), V::Continue);
    assert_eq!(w.check(s(570), ms(200), true, false), V::WarnLimit);
    assert_eq!(w.check(s(580), ms(200), true, false), V::Continue);
    assert_eq!(
        w.check(s(600), ms(200), true, false),
        V::Stop(EndReason::MaxDuration)
    );
}

#[test]
fn watchdog_detects_device_loss_sleep_and_missing_audio() {
    let s = Duration::from_secs;
    let mut w = Watchdog::default();
    assert_eq!(
        w.check(s(5), ms(200), true, true),
        V::Stop(EndReason::DeviceLost)
    );
    assert_eq!(
        w.check(s(5), s(300), true, false),
        V::Stop(EndReason::SystemSleep)
    );
    assert_eq!(w.check(s(3), ms(20), false, false), V::Continue);
    assert_eq!(
        w.check(s(8), ms(20), false, false),
        V::Stop(EndReason::NoAudio)
    );
}

#[test]
fn toggle_binding_defaults_unbound_and_skips_f9_migration() {
    let settings = get_default_settings();
    let toggle = &settings.bindings["quick_note_toggle"];
    assert_eq!(toggle.default_binding, "");
    assert_eq!(toggle.current_binding, "");

    let mut stored = settings.bindings.clone();
    stored.remove("quick_note_toggle");
    stored.get_mut("quick_note").unwrap().current_binding = "ctrl_right".into();
    crate::settings::merge_missing_bindings_for_test(&mut stored);
    assert!(!crate::settings::migrate_quick_note_bindings_for_test(
        &mut stored
    ));
    assert_eq!(stored["quick_note_toggle"].current_binding, "");
    assert_eq!(stored["quick_note"].current_binding, "ctrl_right");
}

fn text(path: &std::path::Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn directory_choice_requires_existing_writable_folder() {
    let home = fs::canonicalize(temp_root("choose")).unwrap();
    let policy = DirectoryPolicy::default();
    let choose = |p: &std::path::Path| directory::validate_choice(text(p), &home, &policy);
    let good = home.join("notes");
    fs::create_dir(&good).unwrap();
    assert_eq!(choose(&good), Ok(Some(text(&good).to_string())));
    assert_eq!(directory::validate_choice("", &home, &policy), Ok(None));

    let missing = home.join("missing");
    assert_eq!(choose(&missing), Err("quick_note_directory_missing".into()));
    assert!(!missing.exists());
    let file = home.join("file.txt");
    fs::write(&file, "x").unwrap();
    assert_eq!(
        choose(&file),
        Err("quick_note_directory_not_directory".into())
    );
    let _ = fs::remove_dir_all(home);
}

#[test]
fn forbidden_directories_are_refused_and_stored_ones_only_reported() {
    let home = fs::canonicalize(temp_root("forbid")).unwrap();
    let data = home.join("Data");
    let install = home.join("Install");
    let temp = home.join("Temp");
    for dir in [
        data.join("recordings/sub"),
        install.join("x"),
        temp.join("y"),
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    let mut policy = DirectoryPolicy::default();
    policy.forbid_app_data(&data);
    policy.forbid(ForbiddenKind::Install, install.clone());
    policy.forbid(ForbiddenKind::Temp, temp.clone());
    for (dir, code) in [
        (data.clone(), "quick_note_directory_app_data"),
        (data.join("recordings/sub"), "quick_note_directory_app_data"),
        (install.join("x"), "quick_note_directory_install"),
        (temp.join("y"), "quick_note_directory_temp"),
    ] {
        assert_eq!(
            directory::validate_choice(text(&dir), &home, &policy),
            Err(code.into())
        );
        let info = directory::describe(Some(text(&dir)), &home, &policy);
        assert_eq!(info.problem.as_deref(), Some(code));
        assert_eq!(info.path, text(&dir));
    }
    let mut loose = DirectoryPolicy::default();
    loose.forbid_install(home.clone(), &home);
    assert_eq!(loose.forbidden_kind(&install), None);
    let sibling = home.join("Data2");
    fs::create_dir(&sibling).unwrap();
    assert!(directory::validate_choice(text(&sibling), &home, &policy).is_ok());
    assert_eq!(
        directory::windows_components(r"\\?\C:\Users\A\Data"),
        directory::windows_components("c:/users/a/data/")
    );
    let _ = fs::remove_dir_all(home);
}

#[test]
fn missing_custom_root_is_not_recreated() {
    let home = temp_root("gone");
    let root = home.join("gone");
    let created = chrono::Local::now();
    let id = new_note_id(created);
    let folder = note_folder(&root, created, &id);
    assert_eq!(
        directory::create_note_folder(&root, &folder, true),
        Err("quick_note_directory_missing".into())
    );
    assert!(!root.exists());
    let policy = DirectoryPolicy::default();
    assert_eq!(
        directory::describe(Some(text(&root)), &home, &policy)
            .problem
            .as_deref(),
        Some("quick_note_directory_missing")
    );
    fs::create_dir(&root).unwrap();
    directory::create_note_folder(&root, &folder, true).unwrap();
    assert!(folder.is_dir());

    assert_eq!(directory::describe(None, &home, &policy).problem, None);
    let default = storage::default_directory(&home);
    directory::create_note_folder(&default, &note_folder(&default, created, &id), false).unwrap();
    let _ = fs::remove_dir_all(home);
}

#[test]
fn sync_folders_are_detected_by_name_root_and_marker() {
    let home = temp_root("sync");
    let mut policy = DirectoryPolicy::default();
    assert!(policy.is_sync_folder(&home.join("坚果云").join("a")));
    assert!(policy.is_sync_folder(&home.join("BaiduSyncdisk")));
    let custom = home.join("Work");
    fs::create_dir_all(custom.join("notes")).unwrap();
    assert!(!policy.is_sync_folder(&custom.join("notes")));
    let info = serde_json::json!({ "personal": { "path": text(&custom) } }).to_string();
    policy.sync_roots = directory::dropbox_roots(info.as_bytes());
    assert!(policy.is_sync_folder(&custom.join("notes")));
    fs::create_dir(home.join(".dropbox")).unwrap();
    assert!(!DirectoryPolicy::default().is_sync_folder(&custom.join("notes")));
    fs::create_dir(custom.join(".stfolder")).unwrap();
    assert!(DirectoryPolicy::default().is_sync_folder(&custom.join("notes")));
    let _ = fs::remove_dir_all(home);
}

#[test]
fn dictation_cleanup_never_touches_quick_notes() {
    let home = fs::canonicalize(temp_root("isolation")).unwrap();
    let data = home.join("appdata");
    let recordings = data.join("recordings");
    fs::create_dir_all(&recordings).unwrap();
    fs::create_dir_all(data.join("meetings")).unwrap();
    let cached = recordings.join("handy-1.wav");
    fs::write(&cached, b"cached").unwrap();

    let created = chrono::Local::now();
    let id = new_note_id(created);
    let root = storage::default_directory(&home);
    let folder = note_folder(&root, created, &id);
    directory::create_note_folder(&root, &folder, false).unwrap();
    write_wav(&folder.join(SOURCE_WAV), &[0.1; 64]).unwrap();
    let mut manifest = sample_manifest(&id);
    manifest.capture_end_reason = Some("device_lost".into());
    write_manifest(&folder, &manifest).unwrap();
    let recovery = storage::save_recovery_wav(&data, &id, &[0.1; 64]).unwrap();

    let later = std::time::SystemTime::now() + Duration::from_secs(30 * 86_400);
    let report = crate::retention::cleanup_audio_directory(&recordings, later).unwrap();
    assert_eq!(report.deleted, 1);
    assert!(!cached.exists());
    let _ = crate::meetings::commands::prune_data_root(&data);

    assert!(folder.join(SOURCE_WAV).is_file());
    assert!(recovery.is_file());
    assert!(!recovery.starts_with(&recordings));
    let listed = list_entries(&root).unwrap();
    assert_eq!(listed[0].capture_end_reason.as_deref(), Some("device_lost"));
    let _ = fs::remove_dir_all(home);
}

#[test]
fn manifest_without_end_reason_stays_compatible() {
    let manifest = sample_manifest("20270101-120000-abcd");
    let json = serde_json::to_string(&manifest).unwrap();
    assert!(!json.contains("capture_end_reason"));
    assert_eq!(
        serde_json::from_str::<QuickNoteManifest>(&json).unwrap(),
        manifest
    );
}

#[test]
fn silent_tap_is_filtered_but_short_speech_is_kept() {
    let silent = vec![0.0004f32; 800];
    assert!(!has_speech_energy(&silent));
    let mut short_word = vec![0.0f32; 1600];
    for sample in short_word.iter_mut().take(400) {
        *sample = 0.12;
    }
    assert!(has_speech_energy(&short_word));
}

#[test]
fn recording_gate_releases_immediately_after_wav_write() {
    let gate = Arc::new(RecordingGate::default());
    let permit = gate.try_claim().expect("quick note capture");
    assert!(
        gate.try_claim().is_none(),
        "dictation sees busy while capturing"
    );
    let root = temp_root("gate");
    let wav = root.join(SOURCE_WAV);
    write_wav(&wav, &[0.1, -0.1, 0.05]).unwrap();
    drop(permit);
    assert!(
        gate.try_claim().is_some(),
        "dictation can start immediately after WAV save"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn three_file_atomic_storage_round_trip() {
    let root = temp_root("store");
    let created = chrono::Local::now();
    let id = new_note_id(created);
    assert!(storage::is_note_id(&id));
    let folder = note_folder(&root, created, &id);
    fs::create_dir_all(&folder).unwrap();
    write_wav(&folder.join(SOURCE_WAV), &[0.2; 320]).unwrap();
    atomic_write(&folder.join(ASR_TXT), "原始识别".as_bytes()).unwrap();
    let mut manifest = sample_manifest(&id);
    write_manifest(&folder, &manifest).unwrap();
    let markdown = render_raw_note(&manifest, "原始识别");
    atomic_write(&folder.join(NOTE_MD), markdown.as_bytes()).unwrap();
    manifest.note_sha256 = Some(sha256_hex(markdown.as_bytes()));
    write_manifest(&folder, &manifest).unwrap();

    let listed = list_entries(&root).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, id);
    assert!(listed[0].has_audio && listed[0].has_asr && listed[0].has_note);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn directory_snapshot_isolation_on_folder_switch() {
    let home = temp_root("home");
    let first = home.join("NotesA");
    let second = home.join("NotesB");
    fs::create_dir_all(&first).unwrap();
    fs::create_dir_all(&second).unwrap();
    let created = chrono::Local::now();
    let id = new_note_id(created);
    let snapshot = storage::resolve_directory(Some(first.to_str().unwrap()), &home);
    let folder = note_folder(&snapshot, created, &id);
    fs::create_dir_all(&folder).unwrap();
    write_wav(&folder.join(SOURCE_WAV), &[0.1; 64]).unwrap();
    write_manifest(&folder, &sample_manifest(&id)).unwrap();

    let switched = storage::resolve_directory(Some(second.to_str().unwrap()), &home);
    assert!(list_entries(&switched).unwrap().is_empty());
    assert_eq!(list_entries(&first).unwrap().len(), 1);
    let _ = fs::remove_dir_all(home);
}

#[test]
fn listing_ignores_sync_conflict_temp_and_hidden_files() {
    let root = temp_root("conflict");
    let created = chrono::Local::now();
    let id = new_note_id(created);
    let folder = note_folder(&root, created, &id);
    fs::create_dir_all(&folder).unwrap();
    write_manifest(&folder, &sample_manifest(&id)).unwrap();
    fs::create_dir_all(folder.join("source.wav.conflict1")).unwrap();
    fs::write(folder.join("manifest.json.tmp"), b"tmp").unwrap();
    fs::write(folder.join(".hidden"), b"x").unwrap();
    let year = root.join(created.format("%Y").to_string());
    fs::write(year.join("Nutstore conflict.txt"), b"nope").unwrap();
    let listed = list_entries(&root).unwrap();
    assert_eq!(listed.len(), 1);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn path_traversal_note_id_is_refused() {
    let root = temp_root("traverse");
    assert!(storage::find_note_folder(&root, "../etc/passwd").is_err());
    assert!(storage::find_note_folder(&root, "20270101-120000-zzzz/../x").is_err());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn retry_never_overwrites_source_wav_or_asr_and_preserves_edited_note() {
    let root = temp_root("retry");
    let folder = root.join("note");
    fs::create_dir_all(&folder).unwrap();
    write_wav(&folder.join(SOURCE_WAV), &[0.2; 32]).unwrap();
    let original_wav = fs::read(folder.join(SOURCE_WAV)).unwrap();
    atomic_write(&folder.join(ASR_TXT), "首次原文".as_bytes()).unwrap();
    let mut manifest = sample_manifest("20270101-120000-abcd");
    let original_note = render_raw_note(&manifest, "首次原文");
    atomic_write(&folder.join(NOTE_MD), original_note.as_bytes()).unwrap();
    manifest.note_sha256 = Some(sha256_hex(original_note.as_bytes()));
    write_manifest(&folder, &manifest).unwrap();

    fs::write(folder.join(NOTE_MD), "人工改过的笔记").unwrap();
    let rewritten = render_raw_note(&manifest, "不应覆盖");
    let committed =
        storage::commit_note(&folder, &mut manifest, &rewritten, Default::default()).unwrap();
    assert_eq!(committed, Err("note_edited"));
    assert_eq!(
        fs::read_to_string(folder.join(NOTE_MD)).unwrap(),
        "人工改过的笔记"
    );
    assert_eq!(fs::read(folder.join(SOURCE_WAV)).unwrap(), original_wav);
    assert_eq!(
        fs::read_to_string(folder.join(ASR_TXT)).unwrap(),
        "首次原文"
    );
    assert!(write_wav(&folder.join(SOURCE_WAV), &[0.3; 8]).is_err());
    assert!(!storage::write_asr_if_absent(&folder, "第二次识别").unwrap());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn note_cleanup_contract_and_markdown_rendering() {
    let request = NoteCleanupRequest {
        raw_text: "嗯那个明天开会".into(),
        language: Some("zh".into()),
        hint_terms: Some(vec!["轻述".into()]),
        duration_ms: Some(2400),
        recorded_at: Some("2027-01-01T12:00:00-05:00".into()),
    };
    let json = serde_json::to_value(&request).unwrap();
    assert_eq!(json["raw_text"], "嗯那个明天开会");
    assert_eq!(json["language"], "zh");
    let response: NoteCleanupResponse = serde_json::from_value(serde_json::json!({
        "title": "明天开会",
        "faithful_markdown": "明天开会。",
        "ai_notes_markdown": "需要确认具体时间。",
        "provider": "gateway",
        "model": "note-cleanup",
        "cleanup_ms": 12,
        "fallback_used": false,
        "fallback_reason": null
    }))
    .unwrap();
    let markdown = render_cleaned_note(&sample_manifest("20270101-120000-abcd"), &response);
    assert!(markdown.contains("id: 20270101-120000-abcd"));
    assert!(markdown.contains("audio: source.wav"));
    assert!(markdown.contains("asr: asr.txt"));
    assert!(markdown.contains("cleanup_mode: cleaned"));
    assert!(markdown.contains("# 明天开会"));
    assert!(markdown.contains("## 忠实整理"));
    assert!(markdown.contains("## AI 理解与疑问"));
    let plain = render_raw_note(&sample_manifest("20270101-120000-abcd"), "只保留原文");
    assert!(plain.contains("cleanup_mode: raw"));
    assert!(plain.contains("## 原文"));
    assert!(!plain.contains("## AI 理解与疑问"));
}

#[test]
fn long_audio_is_split_under_gateway_limit() {
    let max_samples = (14 * 1024 * 1024 - 44) / 2;
    let samples = vec![0.01f32; max_samples + 16];
    let chunks = split_samples_for_gateway(&samples);
    assert_eq!(chunks.len(), 2);
    assert_eq!(
        join_transcripts(&["你好".into(), "世界".into()]),
        "你好\n世界"
    );
}
