import type {
  QuickNoteCaptureStatus,
  QuickNoteEntryDetail,
  QuickNoteEntrySummary,
} from "@/bindings";

export const QUICK_NOTE_CAPTURE_EVENT = "quick-note-capture-status";
export const QUICK_NOTE_UPDATED_EVENT = "quick-note-updated";

export type QuickNoteCapturePhase =
  | "idle"
  | "preparing"
  | "recording"
  | "saving"
  | "saved"
  | "busy"
  | "error"
  | "empty_discarded";

export interface ParsedQuickNoteMarkdown {
  cleanupMode: string | null;
  isRaw: boolean;
  title: string | null;
  faithful: string;
  aiNotes: string;
  body: string;
}

export interface QuickNoteUpdatedPayload {
  note_id: string;
  status: string;
  display_state?: string;
  is_active?: boolean;
}

const RAW_HEADINGS = ["## 原文", "## Original transcript"];
const FAITHFUL_HEADINGS = ["## 忠实整理", "## Faithful cleanup"];
const AI_HEADINGS = ["## AI 理解与疑问", "## AI understanding and questions"];

export const formatQuickNoteDuration = (durationMs: number): string => {
  const totalSeconds = Math.max(0, Math.floor(durationMs / 1000));
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return `${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
};

export const QUICK_NOTE_DISPLAY_STATES = [
  "recording",
  "saved",
  "transcribing",
  "cleaning",
  "cleanup_failed",
  "needs_retry",
  "done",
] as const;

export type QuickNoteDisplayState = (typeof QUICK_NOTE_DISPLAY_STATES)[number];
export type QuickNoteRetryKind = "transcribe" | "generate" | "cleanup";

interface StateMeta {
  labelKey: string;
  overlayKey: string;
  tone: "live" | "active" | "warning" | "error" | "quiet";
  active: boolean;
  showInList: boolean;
}

const meta = (
  state: QuickNoteDisplayState,
  tone: StateMeta["tone"],
  active: boolean,
  showInList = true,
): StateMeta => ({
  labelKey: `quickNotes.state.${state}`,
  overlayKey: `quickNotes.overlayState.${state}`,
  tone,
  active,
  showInList,
});

/** One mapping shared by the list, the detail page and the overlay. */
export const QUICK_NOTE_STATE_META: Record<QuickNoteDisplayState, StateMeta> = {
  recording: meta("recording", "live", true),
  saved: meta("saved", "active", true),
  transcribing: meta("transcribing", "active", true),
  cleaning: meta("cleaning", "active", true),
  cleanup_failed: meta("cleanup_failed", "warning", false),
  needs_retry: meta("needs_retry", "error", false),
  done: meta("done", "quiet", false, false),
};

export const toDisplayState = (
  value: string | null | undefined,
): QuickNoteDisplayState =>
  (QUICK_NOTE_DISPLAY_STATES as readonly string[]).includes(value ?? "")
    ? (value as QuickNoteDisplayState)
    : "needs_retry";

type EntryStatus = Pick<
  QuickNoteEntrySummary,
  "display_state" | "is_active" | "retry_kind" | "cleanup_status" | "error"
> &
  Partial<Pick<QuickNoteEntrySummary, "capture_end_reason">>;

export const entryDisplayState = (
  entry: Pick<EntryStatus, "display_state" | "is_active">,
): QuickNoteDisplayState => {
  const state = toDisplayState(entry.display_state);
  // Progress is only ever claimed for work this process is running.
  return QUICK_NOTE_STATE_META[state].active && !entry.is_active
    ? "needs_retry"
    : state;
};

const codeOf = (reason: string | null | undefined): string =>
  (reason ?? "").split(":")[0].trim();

/** Saved while the app was closing and not resumed automatically. */
export const awaitsManualStart = (entry: EntryStatus): boolean =>
  entry.capture_end_reason === "app_exit" &&
  entryDisplayState(entry) === "needs_retry" &&
  entry.retry_kind === "transcribe" &&
  ["", "interrupted", "recovery_limit"].includes(codeOf(entry.error));

export const entryStateLabelKey = (entry: EntryStatus): string => {
  const state = entryDisplayState(entry);
  if (awaitsManualStart(entry)) return "quickNotes.stateDetail.awaitingStart";
  if (state === "cleanup_failed") {
    if (entry.cleanup_status === "interrupted")
      return "quickNotes.stateDetail.cleanupInterrupted";
    if (entry.cleanup_status === "skipped")
      return "quickNotes.stateDetail.cleanupSkipped";
  }
  if (state === "needs_retry") {
    const code = codeOf(entry.error);
    if (
      !code ||
      code === "interrupted" ||
      code === "recovery_limit" ||
      QUICK_NOTE_STATE_META[toDisplayState(entry.display_state)].active
    )
      return "quickNotes.stateDetail.interrupted";
    if (code === "empty_transcript")
      return "quickNotes.stateDetail.emptyTranscript";
  }
  return QUICK_NOTE_STATE_META[state].labelKey;
};

export const listBadge = (
  entry: EntryStatus,
): { state: QuickNoteDisplayState; labelKey: string; tone: string } | null => {
  const state = entryDisplayState(entry);
  const { showInList, tone } = QUICK_NOTE_STATE_META[state];
  return showInList
    ? { state, labelKey: entryStateLabelKey(entry), tone }
    : null;
};

export const retryKindForEntry = (
  entry: Pick<EntryStatus, "is_active" | "retry_kind">,
): QuickNoteRetryKind | null => {
  if (entry.is_active) return null;
  switch (entry.retry_kind) {
    case "transcribe":
    case "generate":
    case "cleanup":
      return entry.retry_kind;
    default:
      return null;
  }
};

export const RETRY_LABEL_KEYS: Record<QuickNoteRetryKind, string> = {
  transcribe: "quickNotes.retryTranscribe",
  generate: "quickNotes.retryGenerate",
  cleanup: "quickNotes.retryCleanupOnly",
};

export const retryLabelKey = (
  entry: EntryStatus,
  kind: QuickNoteRetryKind,
): string =>
  awaitsManualStart(entry)
    ? "quickNotes.startTranscribe"
    : RETRY_LABEL_KEYS[kind];

const REASON_GROUPS: Record<string, string[]> = {
  cleanupOff: ["cleanup_off"],
  localCleanup: ["local_cleanup_unsupported"],
  localOnly: ["local_only"],
  gatewayMissing: ["gateway_not_configured", "gateway_cleanup_unavailable"],
  configUnavailable: ["config_unavailable"],
  paused: ["cloud_paused"],
  pausedDuring: ["cloud_paused_during_cleanup"],
  cooldown: ["cloud_cooldown"],
  policyMissing: ["policy_missing"],
  legacyPlain: ["legacy_plain"],
  legacyFallback: ["legacy_fallback"],
  interrupted: ["interrupted"],
  recoveryLimit: ["recovery_limit"],
  emptyTranscript: ["empty_transcript"],
  audioMissing: ["audio_missing"],
  audioUnreadable: ["audio_unreadable"],
  asrUnreadable: ["asr_unreadable", "asr_missing"],
  manifestMissing: ["manifest_missing"],
  localModel: ["local_model_unavailable", "local_transcribe_failed"],
  timeout: [
    "note_cleanup_timeout",
    "cleanup_timeout",
    "cleanup_upstream_timeout",
  ],
  network: [
    "note_cleanup_unreachable",
    "cleanup_request_failed",
    "cleanup_upstream_unreachable",
    "gateway_transport_unavailable",
  ],
  quota: ["openai_monthly_budget_exhausted", "note_cleanup_quota_exhausted"],
  rateLimited: ["note_cleanup_rate_limited", "cleanup_upstream_rate_limited"],
  unauthorized: ["gateway_unauthorized"],
  unavailable: ["note_cleanup_unavailable", "cleanup_not_configured"],
  tooLarge: ["note_cleanup_text_too_large"],
  upstream: [
    "note_cleanup_upstream_error",
    "note_cleanup_http_error",
    "cleanup_http_error",
  ],
  rejected: [
    "note_cleanup_empty",
    "note_cleanup_invalid_response",
    "note_cleanup_response_too_large",
    "cleanup_fallback",
    "invalid_response",
    "note_json_parse_failed",
    "assistant_refusal",
    "empty_or_unexpected_response",
    "extreme_blowup",
    "extreme_truncation",
    "unexpected_controls",
  ],
  noteEdited: ["note_edited"],
  noteUnverified: ["note_unverified"],
  noteMissing: ["note_missing"],
  noteUnreadable: ["note_unreadable"],
  referenceSaved: ["reference_saved"],
};

const REASON_KEYS = new Map<string, string>(
  Object.entries(REASON_GROUPS).flatMap(([group, codes]) =>
    codes.map((code): [string, string] => [code, `quickNotes.reason.${group}`]),
  ),
);

export const QUICK_NOTE_REASON_KEYS = Object.keys(REASON_GROUPS).map(
  (group) => `quickNotes.reason.${group}`,
);

export const reasonKey = (
  reason: string | null | undefined,
  fallback: "unknown" | "rejected" | "interrupted" = "unknown",
): string => {
  const code = codeOf(reason);
  const known = REASON_KEYS.get(code);
  if (known) return known;
  if (/^quick_note_(tmp|write|sync|rename|restore|folder)/.test(code))
    return "quickNotes.reason.storage";
  if (code.includes("budget") || code.includes("quota"))
    return "quickNotes.reason.quota";
  return `quickNotes.reason.${fallback}`;
};

export interface DetailStatus {
  state: QuickNoteDisplayState;
  /** `panel` draws attention; `note` is a quiet line under a finished note. */
  prominence: "panel" | "note";
  tone: string;
  labelKey: string | null;
  reasonKey: string | null;
  /** Raw code kept only when no translation describes it. */
  code: string | null;
}

export const detailStatus = (
  entry: EntryStatus & Pick<QuickNoteEntrySummary, "cleanup_reason">,
): DetailStatus | null => {
  const state = entryDisplayState(entry);
  const { tone, active } = QUICK_NOTE_STATE_META[state];
  const describe = (
    reason: string | null,
    fallback: "unknown" | "rejected" | "interrupted",
  ) => {
    const key = reasonKey(reason, fallback);
    return {
      reasonKey: key,
      code: key.endsWith(".unknown") ? reason : null,
    };
  };
  if (state === "done") {
    if (
      entry.cleanup_status !== "skipped" &&
      entry.cleanup_status !== "protected"
    )
      return null;
    return {
      state,
      prominence: "note",
      tone,
      labelKey: null,
      ...describe(entry.cleanup_reason, "unknown"),
    };
  }
  const base = {
    state,
    prominence: "panel" as const,
    tone,
    labelKey: entryStateLabelKey(entry),
  };
  if (active) return { ...base, reasonKey: null, code: null };
  if (awaitsManualStart(entry) && codeOf(entry.error) !== "recovery_limit")
    return { ...base, reasonKey: "quickNotes.awaitingStart", code: null };
  if (state === "needs_retry")
    return {
      ...base,
      ...describe(entry.error, entry.error ? "unknown" : "interrupted"),
    };
  return {
    ...base,
    ...describe(
      entry.cleanup_reason,
      entry.cleanup_status === "fallback" ? "rejected" : "unknown",
    ),
  };
};

export const retryErrorMessage = (
  error: string,
): { key: string; reasonKey: string | null } => {
  const prefix = "quick_note_cleanup_blocked:";
  if (error.startsWith(prefix))
    return {
      key: "quickNotes.retryBlocked",
      reasonKey: reasonKey(error.slice(prefix.length)),
    };
  switch (codeOf(error)) {
    case "quick_note_already_active":
      return { key: "quickNotes.actionError.alreadyActive", reasonKey: null };
    case "quick_note_not_retryable":
      return { key: "quickNotes.actionError.notRetryable", reasonKey: null };
    case "quick_note_not_found":
    case "quick_note_deleting":
      return { key: "quickNotes.actionError.notFound", reasonKey: null };
    case "audio_missing":
    case "audio_unreadable":
      return { key: reasonKey(error), reasonKey: null };
    default:
      return { key: "quickNotes.actionError.failed", reasonKey: null };
  }
};

/** Whether the body on screen is an unedited transcript. */
export const isRawNote = (
  entry: Pick<QuickNoteEntrySummary, "cleanup_status" | "cleanup_route">,
  cleanupMode: string | null,
): boolean => {
  if (entry.cleanup_route === "cloud_fallback") return true;
  if (
    entry.cleanup_status &&
    ["pending", "skipped", "fallback", "failed", "interrupted"].includes(
      entry.cleanup_status,
    )
  )
    return true;
  if (entry.cleanup_status === "done") return false;
  return cleanupMode === "raw" || cleanupMode === "plain";
};

export const captureDisplayState = (
  phase: string | null | undefined,
): QuickNoteDisplayState | null => {
  if (phase && isCaptureActive(phase)) return "recording";
  if (phase === "saved") return "saved";
  return null;
};

/** Label for a live capture on the page. */
export const captureLabelKey = (phase: string): string => {
  if (phase === "saving") return "quickNotes.capture.saving";
  if (phase === "recording") return "quickNotes.captureState.recording";
  return "quickNotes.capture.preparing";
};

/** Follows the note that was just saved. */
export const savedNotice = (
  entries: (EntryStatus & Pick<QuickNoteEntrySummary, "id">)[],
  notice: Pick<QuickNoteCaptureStatus, "note_id" | "end_reason">,
): { key: string; stateKey: string; reasonKey: string | null } => {
  const entry = entries.find((candidate) => candidate.id === notice.note_id);
  const stateKey = entry
    ? entryStateLabelKey(entry)
    : QUICK_NOTE_STATE_META.saved.labelKey;
  const reason = endReasonKey(notice.end_reason);
  return {
    key: reason ? "quickNotes.captureState.afterReason" : stateKey,
    stateKey,
    reasonKey: reason,
  };
};

export interface QuickNoteProgress {
  note_id: string;
  display_state?: string;
}

/** The overlay follows progress only for the note it just announced. */
export const overlayProgressFor = (
  capture: QuickNoteCaptureStatus | null,
  progress: QuickNoteProgress | null,
): QuickNoteDisplayState | null => {
  if (capture?.phase !== "saved" || !capture.note_id) return null;
  if (!progress?.display_state || progress.note_id !== capture.note_id)
    return null;
  return toDisplayState(progress.display_state);
};

export const parseQuickNoteMarkdown = (
  markdown: string | null,
): ParsedQuickNoteMarkdown => {
  if (!markdown) {
    return {
      cleanupMode: null,
      isRaw: false,
      title: null,
      faithful: "",
      aiNotes: "",
      body: "",
    };
  }

  let body = markdown.replace(/^\uFEFF/, "");
  let cleanupMode: string | null = null;
  if (body.startsWith("---")) {
    const end = body.indexOf("\n---", 3);
    if (end !== -1) {
      const frontmatter = body.slice(3, end);
      const mode = frontmatter.match(/^cleanup_mode:\s*(.+)$/m);
      cleanupMode = mode?.[1]?.trim() || null;
      body = body.slice(end + 4).replace(/^\s+/, "");
    }
  }

  const titleMatch = body.match(/^#\s+(.+)$/m);
  const title = titleMatch?.[1]?.trim() || null;
  const rawSection = rawSectionOf(body);
  const faithful =
    rawSection ?? sectionAfter(body, FAITHFUL_HEADINGS, AI_HEADINGS);
  const aiNotes =
    rawSection === null ? sectionAfter(body, AI_HEADINGS, []) : "";
  return {
    cleanupMode,
    isRaw:
      cleanupMode === "raw" ||
      cleanupMode === "plain" ||
      (cleanupMode === null && rawSection !== null),
    title,
    faithful: faithful || stripTitle(body),
    aiNotes,
    body,
  };
};

/** Body under a leading `## 原文` heading, or null for other layouts. */
const rawSectionOf = (body: string): string | null => {
  const lines = body.split(/\r?\n/);
  const index = lines.findIndex((line) => line.startsWith("## "));
  if (index === -1 || !RAW_HEADINGS.includes(lines[index].trim())) return null;
  return lines
    .slice(index + 1)
    .join("\n")
    .trim();
};

const stripTitle = (body: string): string =>
  body.replace(/^#\s+.+$/m, "").trim();

const sectionAfter = (
  body: string,
  headings: string[],
  stopHeadings: string[],
): string => {
  const start = headings
    .map((heading) => {
      const index = body.indexOf(heading);
      return index === -1 ? -1 : index + heading.length;
    })
    .find((index) => index !== -1);
  if (start === undefined) return "";
  let end = body.length;
  for (const heading of stopHeadings) {
    const index = body.indexOf(heading, start);
    if (index !== -1) end = Math.min(end, index);
  }
  return body.slice(start, end).trim();
};

export const isCaptureActive = (phase: string): boolean =>
  phase === "preparing" || phase === "recording" || phase === "saving";

export const overlayVisibleForPhase = (phase: string): boolean =>
  isCaptureActive(phase) ||
  phase === "saved" ||
  phase === "busy" ||
  phase === "error";

export const overlayAutoHideMs = (
  phase: string,
  endReason?: string | null,
): number | null => {
  if (phase === "saved") return endReason ? 4500 : 2200;
  if (phase === "busy" || phase === "error") return 2800;
  if (phase === "empty_discarded") return 0;
  return null;
};

export const capturePhaseFromStatus = (
  status: QuickNoteCaptureStatus | null,
): QuickNoteCapturePhase => {
  if (!status) return "idle";
  switch (status.phase) {
    case "preparing":
    case "recording":
    case "saving":
    case "saved":
    case "busy":
    case "error":
    case "empty_discarded":
      return status.phase;
    default:
      return "idle";
  }
};

/** Events from different threads can arrive out of order. */
export const isNewerCaptureStatus = (
  current: QuickNoteCaptureStatus | null,
  next: QuickNoteCaptureStatus,
): boolean =>
  !current ||
  (next.session_id >= current.session_id && next.revision > current.revision);

export const captureElapsedMs = (
  status: QuickNoteCaptureStatus | null,
  now: number,
): number => {
  if (!status) return 0;
  if (status.phase === "recording" && status.started_at_ms)
    return Math.max(0, now - status.started_at_ms);
  return status.duration_ms ?? 0;
};

const HINTS = ["other_shortcut_ignored", "dictation_ignored", "cancel_ignored"];
const END_REASONS = [
  "max_duration",
  "device_lost",
  "system_sleep",
  "no_audio",
  "app_exit",
];

export const CAPTURE_HINT_MS = 2500;

export const captureHintKey = (hint: string | null | undefined) =>
  hint && HINTS.includes(hint) ? `quickNotes.hints.${hint}` : null;

export const endReasonKey = (reason: string | null | undefined) =>
  reason && END_REASONS.includes(reason)
    ? `quickNotes.endReasons.${reason}`
    : null;

/** How long a finished capture's message stays on the page. */
export const pageNoticeMs = (status: QuickNoteCaptureStatus): number | null => {
  if (status.phase === "busy" || status.phase === "empty_discarded")
    return 4000;
  if (status.phase === "saved") return status.end_reason ? 8000 : 4000;
  return null;
};

const errorCode = (message: string | null | undefined) =>
  (message ?? "").split(":")[0];

export const captureErrorKey = (
  status: QuickNoteCaptureStatus | null,
): string | null => {
  if (!status) return null;
  const code = errorCode(status.message);
  if (status.phase === "busy") {
    if (code === "quick_note_dictation_busy")
      return "quickNotes.capture.busyDictation";
    if (code === "quick_note_meeting_busy")
      return "quickNotes.capture.busyMeeting";
    return "quickNotes.capture.busy";
  }
  if (status.phase !== "error") return null;
  if (status.recovery_path) return "quickNotes.capture.recovery";
  switch (code) {
    case "quick_note_mic_failed":
      return "quickNotes.capture.micFailed";
    case "quick_note_no_audio":
      return "quickNotes.capture.noAudio";
    case "quick_note_interrupted_empty":
      return "quickNotes.capture.interruptedEmpty";
    case "quick_note_directory_missing":
      return "quickNotes.directoryErrors.quick_note_directory_missing";
    case "quick_note_not_ready":
    case "quick_note_internal_error":
      return "quickNotes.capture.startFailed";
    default:
      return "quickNotes.capture.saveFailed";
  }
};

/** Translation key for the overlay card's single line of text. */
export const overlayLabelKey = (
  status: QuickNoteCaptureStatus,
  hint: string | null,
  progress: QuickNoteProgress | null = null,
): string => {
  switch (status.phase) {
    case "preparing":
      return "overlay.quickNotePreparing";
    case "recording":
      if (hint) return "quickNotes.overlay.ignored";
      return status.limit_soon
        ? "quickNotes.overlay.limitSoon"
        : QUICK_NOTE_STATE_META.recording.overlayKey;
    case "saving":
      return "quickNotes.overlay.saving";
    case "saved": {
      const state = overlayProgressFor(status, progress) ?? "saved";
      return endReasonKey(status.end_reason)
        ? `quickNotes.overlayAfterReason.${state}`
        : QUICK_NOTE_STATE_META[state].overlayKey;
    }
    case "busy":
      switch (errorCode(status.message)) {
        case "quick_note_dictation_busy":
          return "quickNotes.overlay.busyDictation";
        case "quick_note_meeting_busy":
          return "quickNotes.overlay.busyMeeting";
        default:
          return "overlay.quickNoteBusy";
      }
    default:
      if (status.recovery_path) return "overlay.quickNoteError";
      switch (errorCode(status.message)) {
        case "quick_note_mic_failed":
        case "quick_note_no_audio":
          return "quickNotes.overlay.micFailed";
        case "quick_note_directory_missing":
          return "quickNotes.overlay.directoryMissing";
        case "quick_note_interrupted_empty":
        case "quick_note_not_ready":
        case "quick_note_internal_error":
          return "quickNotes.overlay.interrupted";
        default:
          return "overlay.quickNoteError";
      }
  }
};

const DIRECTORY_ERRORS = [
  "quick_note_directory_app_data",
  "quick_note_directory_install",
  "quick_note_directory_temp",
  "quick_note_directory_missing",
  "quick_note_directory_not_directory",
  "quick_note_directory_not_writable",
  "quick_note_directory_link",
  "quick_note_directory_locked",
  "quick_note_directory_not_absolute",
  "quick_note_directory_invalid",
];

export const directoryErrorKey = (message: string | null | undefined) => {
  const code = errorCode(message);
  return `quickNotes.directoryErrors.${
    DIRECTORY_ERRORS.includes(code) ? code : "generic"
  }`;
};

export const isForbiddenDirectory = (problem: string | null | undefined) =>
  [
    "quick_note_directory_app_data",
    "quick_note_directory_install",
    "quick_note_directory_temp",
  ].includes(problem ?? "");

export const MAPPING_PRESET_KEYS = Array.from(
  { length: 12 },
  (_, index) => `f${index + 13}`,
);

export const shortcutConflictId = (error: unknown): string | null =>
  /shortcut_conflict:(\w+)/.exec(String(error))?.[1] ?? null;

/** Only the latest request may apply its result. */
export const createRequestGate = () => {
  let latest = 0;
  return {
    begin: () => {
      const ticket = ++latest;
      return () => ticket === latest;
    },
    cancel: () => {
      latest += 1;
    },
  };
};

export const entryTitle = (
  entry: Pick<QuickNoteEntrySummary, "title" | "preview">,
  fallback: string,
): string => entry.title?.trim() || entry.preview?.trim() || fallback;

export const mergeUpdatedEntry = (
  entries: QuickNoteEntrySummary[],
  next: QuickNoteEntrySummary,
): QuickNoteEntrySummary[] => {
  const without = entries.filter((entry) => entry.id !== next.id);
  return [next, ...without].sort((a, b) => {
    const byTime = b.created_at.localeCompare(a.created_at);
    return byTime !== 0 ? byTime : b.id.localeCompare(a.id);
  });
};

export const detailNeedsReload = (
  selectedId: string | null,
  payload: QuickNoteUpdatedPayload,
): boolean => selectedId === payload.note_id;

export type {
  QuickNoteCaptureStatus,
  QuickNoteEntryDetail,
  QuickNoteEntrySummary,
};

export interface RetryOffer {
  kind: QuickNoteRetryKind;
  /** Explanation shown beside the button when cleanup cannot run now. */
  blockedKey: string | null;
}

export const retryOffer = (
  detail: Pick<QuickNoteEntryDetail, "summary" | "retry_blocked_reason">,
): RetryOffer | null => {
  const kind = retryKindForEntry(detail.summary);
  if (!kind) return null;
  const blocked = kind === "cleanup" ? detail.retry_blocked_reason : null;
  if (!blocked) return { kind, blockedKey: null };
  // A note kept raw by choice stays quiet until cleanup becomes possible.
  if (entryDisplayState(detail.summary) === "done") return null;
  const key = reasonKey(blocked);
  return {
    kind,
    blockedKey: key === detailStatus(detail.summary)?.reasonKey ? null : key,
  };
};
