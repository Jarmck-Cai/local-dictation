import assert from "node:assert/strict";
import { quickNoteMessages } from "../i18n/quick-note-translations";
import {
  awaitsManualStart,
  captureElapsedMs,
  captureErrorKey,
  captureHintKey,
  createRequestGate,
  directoryErrorKey,
  endReasonKey,
  isCaptureActive,
  isForbiddenDirectory,
  isNewerCaptureStatus,
  MAPPING_PRESET_KEYS,
  overlayLabelKey,
  pageNoticeMs,
  shortcutConflictId,
  type QuickNoteCaptureStatus,
  entryTitle,
  formatQuickNoteDuration,
  retryLabelKey,
  mergeUpdatedEntry,
  overlayAutoHideMs,
  overlayVisibleForPhase,
  parseQuickNoteMarkdown,
  retryKindForEntry,
} from "./quickNotes";

const status = (
  overrides: Partial<QuickNoteCaptureStatus>,
): QuickNoteCaptureStatus => ({
  phase: "idle",
  duration_ms: null,
  message: null,
  note_id: null,
  recovery_path: null,
  mode: null,
  started_at_ms: null,
  session_id: 1,
  revision: 1,
  hint: null,
  limit_soon: false,
  end_reason: null,
  ...overrides,
});

assert.equal(formatQuickNoteDuration(0), "00:00");
assert.equal(formatQuickNoteDuration(65_000), "01:05");
assert.equal(formatQuickNoteDuration(10 * 60 * 1000), "10:00");

const parsed = parseQuickNoteMarkdown(`---
id: 20270101-120000-abcd
cleanup_mode: cleaned
---

# 买牛奶

## 忠实整理

记得晚上买牛奶。

## AI 理解与疑问

是否需要低脂？
`);
assert.equal(parsed.cleanupMode, "cleaned");
assert.equal(parsed.title, "买牛奶");
assert.equal(parsed.faithful, "记得晚上买牛奶。");
assert.equal(parsed.aiNotes, "是否需要低脂？");

const plain = parseQuickNoteMarkdown(`---
cleanup_mode: plain
---

# 原文

## 忠实整理

原文保留。
`);
assert.equal(plain.cleanupMode, "plain");
assert.equal(plain.faithful, "原文保留。");
assert.equal(plain.isRaw, true);
assert.equal(parsed.isRaw, false);
assert.equal(plain.aiNotes, "");

assert.equal(overlayVisibleForPhase("recording"), true);
assert.equal(overlayVisibleForPhase("idle"), false);
assert.equal(overlayAutoHideMs("saved"), 2200);
assert.equal(overlayAutoHideMs("recording"), null);

assert.equal(
  captureErrorKey(
    status({
      phase: "error",
      duration_ms: 1200,
      message: "quick_note_mkdir_failed",
      note_id: "n1",
      recovery_path: "C:/recovery/source.wav",
    }),
  ),
  "quickNotes.capture.recovery",
);
assert.equal(
  captureErrorKey(
    status({
      phase: "busy",
      duration_ms: null,
      message: "capture_busy",
      note_id: null,
      recovery_path: null,
    }),
  ),
  "quickNotes.capture.busy",
);

assert.equal(entryTitle({ title: "标题", preview: "摘要" }, "未命名"), "标题");
assert.equal(entryTitle({ title: null, preview: "摘要" }, "未命名"), "摘要");

const merged = mergeUpdatedEntry(
  [
    {
      id: "b",
      folder_path: "",
      created_at: "2027-01-01T10:00:00Z",
      duration_ms: 1,
      title: "旧",
      preview: null,
      status: "saved",
      failed_step: null,
      error: null,
      note_edited: false,
      has_audio: true,
      has_asr: false,
      has_note: false,
      capture_end_reason: null,
      display_state: "done",
      is_active: false,
      retry_kind: null,
      cleanup_status: null,
      cleanup_reason: null,
      asr_route: null,
      cleanup_route: null,
    },
  ],
  {
    id: "a",
    folder_path: "",
    created_at: "2027-01-01T11:00:00Z",
    duration_ms: 2,
    title: "新",
    preview: null,
    status: "complete",
    failed_step: null,
    error: null,
    note_edited: false,
    has_audio: true,
    has_asr: true,
    has_note: true,
    capture_end_reason: null,
    display_state: "done",
    is_active: false,
    retry_kind: null,
    cleanup_status: null,
    cleanup_reason: null,
    asr_route: null,
    cleanup_route: null,
  },
);
assert.equal(merged[0]?.id, "a");
assert.equal(merged.length, 2);

// Live capture stays on screen until it ends.
for (const phase of ["preparing", "recording", "saving"]) {
  assert.equal(isCaptureActive(phase), true);
  assert.equal(overlayVisibleForPhase(phase), true);
  assert.equal(overlayAutoHideMs(phase), null);
}
assert.equal(overlayAutoHideMs("saved", "device_lost"), 4500);

// A busy answer is a passing notice and never counts as an active capture.
const busy = status({ phase: "busy", message: "quick_note_dictation_busy" });
assert.equal(isCaptureActive(busy.phase), false);
assert.equal(pageNoticeMs(busy), 4000);
assert.equal(captureErrorKey(busy), "quickNotes.capture.busyDictation");
assert.equal(overlayLabelKey(busy, null), "quickNotes.overlay.busyDictation");

// Late events from an earlier session or revision are dropped.
const live = status({
  phase: "recording",
  mode: "toggle",
  session_id: 2,
  revision: 8,
  started_at_ms: 1_000,
  duration_ms: 0,
});
assert.equal(isNewerCaptureStatus(null, live), true);
assert.equal(isNewerCaptureStatus(live, live), false);
assert.equal(
  isNewerCaptureStatus(live, status({ session_id: 2, revision: 7 })),
  false,
);
assert.equal(
  isNewerCaptureStatus(live, status({ session_id: 1, revision: 9 })),
  false,
);
assert.equal(
  isNewerCaptureStatus(live, status({ session_id: 3, revision: 9 })),
  true,
);

// Elapsed time comes from the backend start, so remounting keeps it.
assert.equal(captureElapsedMs(live, 66_000), 65_000);
assert.equal(
  captureElapsedMs(status({ phase: "saving", duration_ms: 500 }), 9_000),
  500,
);
assert.equal(captureElapsedMs(null, 1), 0);

assert.equal(overlayLabelKey(live, null), "quickNotes.overlayState.recording");
assert.equal(
  overlayLabelKey({ ...live, limit_soon: true }, null),
  "quickNotes.overlay.limitSoon",
);
assert.equal(
  overlayLabelKey(live, captureHintKey("dictation_ignored")),
  "quickNotes.overlay.ignored",
);
assert.equal(captureHintKey("unknown"), null);
assert.equal(endReasonKey("user"), null);
assert.equal(
  overlayLabelKey(status({ phase: "saved", end_reason: "max_duration" }), null),
  "quickNotes.overlayAfterReason.saved",
);
const micFailed = status({
  phase: "error",
  message: "quick_note_mic_failed:no device",
});
assert.equal(captureErrorKey(micFailed), "quickNotes.capture.micFailed");
assert.equal(overlayLabelKey(micFailed, null), "quickNotes.overlay.micFailed");

assert.equal(isForbiddenDirectory("quick_note_directory_temp"), true);
assert.equal(isForbiddenDirectory("quick_note_directory_missing"), false);
assert.equal(
  directoryErrorKey("something else"),
  "quickNotes.directoryErrors.generic",
);

assert.equal(MAPPING_PRESET_KEYS.length, 12);
assert.equal(MAPPING_PRESET_KEYS[0], "f13");
assert.equal(MAPPING_PRESET_KEYS[11], "f24");
assert.equal(
  shortcutConflictId(new Error("shortcut_conflict:transcribe")),
  "transcribe",
);
assert.equal(shortcutConflictId("other"), null);

// Only the newest detail request may land.
const gate = createRequestGate();
const older = gate.begin();
const newer = gate.begin();
assert.equal(older(), false);
assert.equal(newer(), true);
gate.cancel();
assert.equal(newer(), false);

// Saved on exit: queued for recovery, or left for a manual start.
const savedOnExit = {
  display_state: "needs_retry",
  is_active: false,
  retry_kind: "transcribe",
  cleanup_status: null,
  error: "recovery_limit",
  capture_end_reason: "app_exit",
};
assert.equal(awaitsManualStart(savedOnExit), true);
assert.equal(retryKindForEntry(savedOnExit), "transcribe");
assert.equal(
  retryLabelKey(savedOnExit, "transcribe"),
  "quickNotes.startTranscribe",
);
assert.equal(
  awaitsManualStart({ ...savedOnExit, capture_end_reason: null }),
  false,
);
assert.equal(
  awaitsManualStart({ ...savedOnExit, error: "audio_unreadable" }),
  false,
);
const resuming = {
  ...savedOnExit,
  display_state: "saved",
  is_active: true,
  retry_kind: null,
  error: null,
};
assert.equal(awaitsManualStart(resuming), false);
assert.equal(retryKindForEntry(resuming), null);

// Every generated key exists in both languages.
const generated = [
  ...["other_shortcut_ignored", "dictation_ignored", "cancel_ignored"].map(
    captureHintKey,
  ),
  ...[
    "max_duration",
    "device_lost",
    "system_sleep",
    "no_audio",
    "app_exit",
  ].map(endReasonKey),
  ...[
    "app_data",
    "install",
    "temp",
    "missing",
    "not_directory",
    "not_writable",
    "link",
    "locked",
    "not_absolute",
    "invalid",
  ].map((code) => directoryErrorKey(`quick_note_directory_${code}`)),
  ...[
    "quick_note_dictation_busy",
    "quick_note_meeting_busy",
    "quick_note_mic_failed",
    "quick_note_no_audio",
    "quick_note_interrupted_empty",
    "quick_note_directory_missing",
    "quick_note_not_ready",
    "quick_note_internal_error",
  ].flatMap((message) =>
    ["busy", "error", "saving"].flatMap((phase) => [
      captureErrorKey(status({ phase, message })),
      overlayLabelKey(status({ phase, message }), null),
    ]),
  ),
];
for (const key of generated) {
  if (!key?.startsWith("quickNotes.")) continue;
  for (const messages of [quickNoteMessages.en, quickNoteMessages.zh]) {
    const value: unknown = key
      .split(".")
      .slice(1)
      .reduce<unknown>(
        (node, part) => (node as Record<string, unknown> | undefined)?.[part],
        messages,
      );
    assert.equal(typeof value, "string", key);
  }
}
