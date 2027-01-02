import assert from "node:assert/strict";
import { quickNoteMessages } from "../i18n/quick-note-translations";
import {
  captureDisplayState,
  captureLabelKey,
  detailStatus,
  entryDisplayState,
  entryStateLabelKey,
  isRawNote,
  listBadge,
  overlayLabelKey,
  overlayProgressFor,
  parseQuickNoteMarkdown,
  QUICK_NOTE_DISPLAY_STATES,
  QUICK_NOTE_REASON_KEYS,
  QUICK_NOTE_STATE_META,
  reasonKey,
  RETRY_LABEL_KEYS,
  retryErrorMessage,
  retryKindForEntry,
  retryOffer,
  savedNotice,
  type QuickNoteCaptureStatus,
  type QuickNoteEntrySummary,
} from "./quickNotes";

const entry = (
  patch: Partial<QuickNoteEntrySummary> = {},
): QuickNoteEntrySummary => ({
  id: "n1",
  folder_path: "",
  created_at: "2027-01-01T10:00:00Z",
  duration_ms: 1000,
  title: null,
  preview: null,
  status: "complete",
  failed_step: null,
  error: null,
  note_edited: false,
  has_audio: true,
  has_asr: true,
  has_note: true,
  display_state: "done",
  is_active: false,
  retry_kind: null,
  cleanup_status: "done",
  cleanup_reason: null,
  asr_route: "cloud_batch",
  cleanup_route: "cloud",
  capture_end_reason: null,
  ...patch,
});

const lookup = (root: unknown, key: string): unknown =>
  key
    .replace(/^quickNotes\./, "")
    .split(".")
    .reduce<unknown>(
      (node, part) => (node as Record<string, unknown> | undefined)?.[part],
      root,
    );
const translated = (key: string | null | undefined) => {
  assert.ok(key);
  for (const lang of ["en", "zh"] as const) {
    assert.equal(typeof lookup(quickNoteMessages[lang], key), "string", key);
  }
};

// Seven distinct states, each translated for every surface.
assert.equal(QUICK_NOTE_DISPLAY_STATES.length, 7);
for (const state of QUICK_NOTE_DISPLAY_STATES) {
  translated(QUICK_NOTE_STATE_META[state].labelKey);
  translated(QUICK_NOTE_STATE_META[state].overlayKey);
}
QUICK_NOTE_REASON_KEYS.forEach(translated);
Object.values(RETRY_LABEL_KEYS).forEach(translated);
translated(reasonKey("mystery"));
translated(reasonKey("quick_note_write_failed:denied"));

// A normally finished note shows nothing technical.
assert.equal(listBadge(entry()), null);
assert.equal(detailStatus(entry()), null);
assert.equal(retryKindForEntry(entry()), null);

for (const state of ["saved", "transcribing", "cleaning"]) {
  const active = entry({ display_state: state, is_active: true });
  assert.equal(listBadge(active)?.labelKey, `quickNotes.state.${state}`);
  assert.equal(detailStatus(active)?.labelKey, `quickNotes.state.${state}`);
  // Stale progress without a running job is never shown as in progress.
  const stale = entry({ display_state: state, is_active: false });
  assert.equal(entryDisplayState(stale), "needs_retry");
  assert.equal(entryStateLabelKey(stale), "quickNotes.stateDetail.interrupted");
  assert.equal(detailStatus(stale)?.reasonKey, "quickNotes.reason.interrupted");
}
assert.equal(
  entryDisplayState(entry({ display_state: "something_new" })),
  "needs_retry",
);

const interrupted = entry({
  display_state: "needs_retry",
  error: "interrupted",
  retry_kind: "transcribe",
});
assert.equal(retryKindForEntry(interrupted), "transcribe");
assert.equal(retryKindForEntry({ ...interrupted, is_active: true }), null);
translated(entryStateLabelKey(interrupted));
const empty = entry({
  display_state: "needs_retry",
  error: "empty_transcript",
});
assert.equal(
  entryStateLabelKey(empty),
  "quickNotes.stateDetail.emptyTranscript",
);
translated(entryStateLabelKey(empty));
assert.equal(
  detailStatus(entry({ display_state: "needs_retry", error: "odd_code" }))
    ?.code,
  "odd_code",
);
assert.equal(
  reasonKey("local_transcribe_failed:boom"),
  "quickNotes.reason.localModel",
);

// Fallback and interruption keep the transcript and offer cleanup only.
const fallback = entry({
  display_state: "cleanup_failed",
  cleanup_status: "fallback",
  cleanup_reason: "openai_monthly_budget_exhausted",
  cleanup_route: "cloud_fallback",
  retry_kind: "cleanup",
});
assert.equal(listBadge(fallback)?.tone, "warning");
assert.equal(detailStatus(fallback)?.reasonKey, "quickNotes.reason.quota");
assert.equal(isRawNote(fallback, "cleaned"), true);
assert.equal(isRawNote(entry(), "cleaned"), false);
assert.equal(
  detailStatus({ ...fallback, cleanup_reason: "new_guard" })?.reasonKey,
  "quickNotes.reason.rejected",
);
for (const cleanup_status of ["interrupted", "skipped"]) {
  translated(entryStateLabelKey({ ...fallback, cleanup_status }));
}
assert.deepEqual(
  retryOffer({ summary: fallback, retry_blocked_reason: null }),
  {
    kind: "cleanup",
    blockedKey: null,
  },
);
assert.deepEqual(
  retryOffer({ summary: fallback, retry_blocked_reason: "cloud_paused" }),
  { kind: "cleanup", blockedKey: "quickNotes.reason.paused" },
);

// Chosen skips stay out of the list and are explained quietly in detail.
const local = entry({
  cleanup_status: "skipped",
  cleanup_reason: "local_cleanup_unsupported",
  cleanup_route: "plain",
  retry_kind: "cleanup",
});
assert.equal(listBadge(local), null);
assert.equal(detailStatus(local)?.prominence, "note");
assert.match(
  String(lookup(quickNoteMessages.zh, detailStatus(local)!.reasonKey!)),
  /本机整理暂不用于随手记/,
);
assert.equal(
  retryOffer({
    summary: local,
    retry_blocked_reason: "local_cleanup_unsupported",
  }),
  null,
);
assert.equal(
  retryOffer({ summary: local, retry_blocked_reason: null })?.kind,
  "cleanup",
);

assert.deepEqual(retryErrorMessage("quick_note_cleanup_blocked:cleanup_off"), {
  key: "quickNotes.retryBlocked",
  reasonKey: "quickNotes.reason.cleanupOff",
});
for (const code of [
  "quick_note_already_active",
  "quick_note_not_retryable",
  "quick_note_not_found",
  "audio_unreadable",
  "whatever",
]) {
  translated(retryErrorMessage(code).key);
}

const raw = parseQuickNoteMarkdown(
  "---\r\ncleanup_mode: raw\r\n---\r\n\r\n# 标题\r\n\r\n## 原文\r\n\r\n正文\r\n",
);
assert.equal(raw.isRaw, true);
assert.equal(raw.faithful, "正文");
assert.equal(raw.title, "标题");
assert.equal(
  isRawNote(entry({ cleanup_status: null, cleanup_route: null }), "plain"),
  true,
);

// Capture and overlay share the same mapping.
const capture = (
  phase: string,
  patch: Partial<QuickNoteCaptureStatus> = {},
): QuickNoteCaptureStatus => ({
  phase,
  duration_ms: 0,
  message: null,
  note_id: phase === "saved" ? "n1" : null,
  recovery_path: null,
  mode: "toggle",
  started_at_ms: null,
  session_id: 1,
  revision: 1,
  hint: null,
  limit_soon: false,
  end_reason: null,
  ...patch,
});
for (const phase of ["preparing", "recording", "saving"]) {
  assert.equal(captureDisplayState(phase), "recording");
  translated(captureLabelKey(phase));
}
assert.equal(captureDisplayState("saved"), "saved");
assert.equal(captureDisplayState("busy"), null);
assert.equal(
  overlayLabelKey(capture("recording"), null, {
    note_id: "n1",
    display_state: "done",
  }),
  QUICK_NOTE_STATE_META.recording.overlayKey,
);
assert.equal(
  overlayLabelKey(capture("saved"), null),
  QUICK_NOTE_STATE_META.saved.overlayKey,
);
for (const state of QUICK_NOTE_DISPLAY_STATES) {
  const progress = { note_id: "n1", display_state: state };
  assert.equal(
    overlayLabelKey(capture("saved"), null, progress),
    QUICK_NOTE_STATE_META[state].overlayKey,
  );
  const ended = overlayLabelKey(
    capture("saved", { end_reason: "device_lost" }),
    null,
    progress,
  );
  assert.equal(ended, `quickNotes.overlayAfterReason.${state}`);
  translated(ended);
}
assert.equal(
  overlayProgressFor(capture("saved"), {
    note_id: "other",
    display_state: "done",
  }),
  null,
);
assert.equal(
  overlayLabelKey(capture("busy"), null, {
    note_id: "n1",
    display_state: "done",
  }),
  "overlay.quickNoteBusy",
);

assert.equal(savedNotice([], capture("saved")).key, "quickNotes.state.saved");
const working = entry({ display_state: "transcribing", is_active: true });
assert.equal(
  savedNotice([working], capture("saved")).key,
  "quickNotes.state.transcribing",
);
const endedNotice = savedNotice(
  [working],
  capture("saved", { end_reason: "system_sleep" }),
);
translated(endedNotice.key);
assert.equal(endedNotice.stateKey, "quickNotes.state.transcribing");
assert.equal(endedNotice.reasonKey, "quickNotes.endReasons.system_sleep");

const onExit = detailStatus({ ...interrupted, capture_end_reason: "app_exit" });
assert.equal(onExit?.reasonKey, "quickNotes.awaitingStart");
translated(onExit?.labelKey);
assert.equal(
  detailStatus({
    ...interrupted,
    capture_end_reason: "app_exit",
    error: "recovery_limit",
  })?.reasonKey,
  "quickNotes.reason.recoveryLimit",
);
