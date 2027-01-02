import type {
  QuickNoteCaptureStatus,
  QuickNoteEntryDetail,
  QuickNoteEntrySummary,
} from "@/bindings";

export const QUICK_NOTE_CAPTURE_EVENT = "quick-note-capture-status";
export const QUICK_NOTE_UPDATED_EVENT = "quick-note-updated";

export const QUICK_NOTE_PROCESSING_STATUSES = [
  "saved",
  "transcribing",
  "transcribed",
  "noting",
] as const;

export type QuickNoteListStatus = "processing" | "failed" | null;

export type QuickNoteRetryKind = "transcribe" | "cleanup";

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
  title: string | null;
  faithful: string;
  aiNotes: string;
  body: string;
}

export interface QuickNoteUpdatedPayload {
  note_id: string;
  status: string;
}

const FAITHFUL_HEADINGS = ["## 忠实整理", "## Faithful cleanup"];
const AI_HEADINGS = ["## AI 理解与疑问", "## AI understanding and questions"];

export const formatQuickNoteDuration = (durationMs: number): string => {
  const totalSeconds = Math.max(0, Math.floor(durationMs / 1000));
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return `${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
};

export const listStatusKind = (status: string): QuickNoteListStatus => {
  if (status === "failed") return "failed";
  if ((QUICK_NOTE_PROCESSING_STATUSES as readonly string[]).includes(status)) {
    return "processing";
  }
  return null;
};

export const isQuickNoteProcessing = (status: string): boolean =>
  listStatusKind(status) === "processing";

type RetryableEntry = Pick<
  QuickNoteEntrySummary,
  "status" | "failed_step" | "has_asr" | "has_note"
> &
  Partial<Pick<QuickNoteEntrySummary, "capture_end_reason">>;

/** Saved while the app was closing, so it was never queued. */
export const awaitsManualStart = (
  entry: Pick<RetryableEntry, "status" | "capture_end_reason">,
): boolean =>
  entry.status === "saved" && entry.capture_end_reason === "app_exit";

export const retryKindForEntry = (
  entry: RetryableEntry,
): QuickNoteRetryKind | null => {
  if (awaitsManualStart(entry)) return "transcribe";
  if (isQuickNoteProcessing(entry.status)) return null;
  if (
    entry.failed_step === "transcribe" ||
    (!entry.has_asr && entry.status !== "complete")
  ) {
    return "transcribe";
  }
  if (
    entry.has_asr &&
    (entry.failed_step === "note_cleanup" ||
      entry.status === "failed" ||
      entry.status === "transcribed" ||
      !entry.has_note)
  ) {
    return "cleanup";
  }
  return null;
};

export const parseQuickNoteMarkdown = (
  markdown: string | null,
): ParsedQuickNoteMarkdown => {
  if (!markdown) {
    return {
      cleanupMode: null,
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
  const faithful = sectionAfter(body, FAITHFUL_HEADINGS, AI_HEADINGS);
  const aiNotes = sectionAfter(body, AI_HEADINGS, []);
  return {
    cleanupMode,
    title,
    faithful: faithful || stripTitle(body),
    aiNotes,
    body,
  };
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
): string => {
  switch (status.phase) {
    case "preparing":
      return "overlay.quickNotePreparing";
    case "recording":
      if (hint) return "quickNotes.overlay.ignored";
      return status.limit_soon
        ? "quickNotes.overlay.limitSoon"
        : "overlay.quickNoteRecording";
    case "saving":
      return "quickNotes.overlay.saving";
    case "saved":
      return endReasonKey(status.end_reason)
        ? "quickNotes.overlay.savedAfter"
        : "overlay.quickNoteSaved";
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
