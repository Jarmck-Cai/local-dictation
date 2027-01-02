use super::gesture::{has_speech_energy, GestureOutput, GesturePhase, HoldGesture};
use super::pipeline::{
    join_transcripts, render_cleaned_note, render_plain_note, retry_write_note_for_test,
    split_samples_for_gateway, NoteCleanupRequest, NoteCleanupResponse,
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
        retry_note_file: None,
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

#[test]
fn hold_gesture_ignores_auto_repeat_and_stops_on_release() {
    let mut gesture = HoldGesture::new();
    assert_eq!(gesture.on_press(), GestureOutput::Start);
    assert_eq!(gesture.on_press(), GestureOutput::None);
    assert!(gesture.mark_recording());
    assert_eq!(gesture.phase(), GesturePhase::Recording);
    assert_eq!(gesture.on_release(), GestureOutput::Stop);
}

#[test]
fn releasing_either_combo_key_is_a_release_edge() {
    // Handy-keys emits Released when any required key of the combo goes up.
    let mut gesture = HoldGesture::new();
    assert_eq!(gesture.on_press(), GestureOutput::Start);
    assert!(gesture.mark_recording());
    assert_eq!(gesture.on_release(), GestureOutput::Stop);
}

#[test]
fn early_release_during_preparing_aborts_without_recording() {
    let mut gesture = HoldGesture::new();
    assert_eq!(gesture.on_press(), GestureOutput::Start);
    assert_eq!(gesture.phase(), GesturePhase::Preparing);
    assert_eq!(gesture.on_release(), GestureOutput::AbortPreparing);
    assert!(!gesture.mark_recording());
    gesture.mark_stopped();
    assert_eq!(gesture.phase(), GesturePhase::Idle);
}

#[test]
fn post_stop_requires_full_release_before_next_press() {
    let mut gesture = HoldGesture::new();
    gesture.on_press();
    gesture.mark_recording();
    gesture.on_release();
    gesture.mark_stopped();
    // Phantom press while still conceptually held is ignored by the held flag
    // after a real release; a new press after Idle starts cleanly.
    assert_eq!(gesture.phase(), GesturePhase::Idle);
    assert_eq!(gesture.on_press(), GestureOutput::Start);
}

#[test]
fn held_key_after_timeout_stop_cannot_retrigger_until_release() {
    let mut gesture = HoldGesture::new();
    gesture.on_press();
    gesture.mark_recording();
    gesture.mark_stopped();
    assert_eq!(gesture.phase(), GesturePhase::AwaitRelease);
    assert_eq!(gesture.on_press(), GestureOutput::None);
    assert_eq!(gesture.on_release(), GestureOutput::None);
    assert_eq!(gesture.phase(), GesturePhase::Idle);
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
    let markdown = render_plain_note(&manifest, "原始识别");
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
    let original_note = render_plain_note(&manifest, "首次原文");
    atomic_write(&folder.join(NOTE_MD), original_note.as_bytes()).unwrap();
    manifest.note_sha256 = Some(sha256_hex(original_note.as_bytes()));
    write_manifest(&folder, &manifest).unwrap();

    fs::write(folder.join(NOTE_MD), "人工改过的笔记").unwrap();
    let rewritten = render_plain_note(&manifest, "不应覆盖");
    let (_hash, retry) = retry_write_note_for_test(&folder, &manifest, &rewritten).unwrap();
    assert!(retry.is_some());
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
    let plain = render_plain_note(&sample_manifest("20270101-120000-abcd"), "只保留原文");
    assert!(plain.contains("cleanup_mode: plain"));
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
