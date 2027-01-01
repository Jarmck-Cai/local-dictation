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

export const retryKindForEntry = (
  entry: Pick<
    QuickNoteEntrySummary,
    "status" | "failed_step" | "has_asr" | "has_note"
  >,
): QuickNoteRetryKind | null => {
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

export const overlayVisibleForPhase = (phase: string): boolean =>
  phase === "preparing" ||
  phase === "recording" ||
  phase === "saved" ||
  phase === "busy" ||
  phase === "error";

export const overlayAutoHideMs = (phase: string): number | null => {
  if (phase === "saved") return 2200;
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
    case "saved":
    case "busy":
    case "error":
    case "empty_discarded":
      return status.phase;
    default:
      return "idle";
  }
};

export const captureErrorKey = (
  status: QuickNoteCaptureStatus | null,
): string | null => {
  if (!status) return null;
  if (status.phase === "busy") return "quickNotes.capture.busy";
  if (status.phase !== "error") return null;
  if (status.recovery_path) return "quickNotes.capture.recovery";
  return "quickNotes.capture.saveFailed";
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
