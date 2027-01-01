import assert from "node:assert/strict";
import {
  captureErrorKey,
  entryTitle,
  formatQuickNoteDuration,
  listStatusKind,
  mergeUpdatedEntry,
  overlayAutoHideMs,
  overlayVisibleForPhase,
  parseQuickNoteMarkdown,
  retryKindForEntry,
} from "./quickNotes";

assert.equal(formatQuickNoteDuration(0), "00:00");
assert.equal(formatQuickNoteDuration(65_000), "01:05");
assert.equal(formatQuickNoteDuration(10 * 60 * 1000), "10:00");

assert.equal(listStatusKind("complete"), null);
assert.equal(listStatusKind("saved"), "processing");
assert.equal(listStatusKind("transcribing"), "processing");
assert.equal(listStatusKind("transcribed"), "processing");
assert.equal(listStatusKind("noting"), "processing");
assert.equal(listStatusKind("failed"), "failed");

assert.equal(
  retryKindForEntry({
    status: "failed",
    failed_step: "transcribe",
    has_asr: false,
    has_note: false,
  }),
  "transcribe",
);
assert.equal(
  retryKindForEntry({
    status: "failed",
    failed_step: "note_cleanup",
    has_asr: true,
    has_note: false,
  }),
  "cleanup",
);
assert.equal(
  retryKindForEntry({
    status: "complete",
    failed_step: null,
    has_asr: true,
    has_note: true,
  }),
  null,
);
assert.equal(
  retryKindForEntry({
    status: "transcribing",
    failed_step: null,
    has_asr: false,
    has_note: false,
  }),
  null,
);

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
assert.equal(plain.aiNotes, "");

assert.equal(overlayVisibleForPhase("recording"), true);
assert.equal(overlayVisibleForPhase("idle"), false);
assert.equal(overlayAutoHideMs("saved"), 2200);
assert.equal(overlayAutoHideMs("recording"), null);

assert.equal(
  captureErrorKey({
    phase: "error",
    duration_ms: 1200,
    message: "quick_note_mkdir_failed",
    note_id: "n1",
    recovery_path: "C:/recovery/source.wav",
  }),
  "quickNotes.capture.recovery",
);
assert.equal(
  captureErrorKey({
    phase: "busy",
    duration_ms: null,
    message: "capture_busy",
    note_id: null,
    recovery_path: null,
  }),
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
  },
);
assert.equal(merged[0]?.id, "a");
assert.equal(merged.length, 2);
