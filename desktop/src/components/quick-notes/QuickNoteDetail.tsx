import { convertFileSrc } from "@tauri-apps/api/core";
import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { ArrowLeft, FolderOpen, RefreshCw, Trash2 } from "lucide-react";
import type { QuickNoteEntryDetail } from "@/bindings";
import { commands } from "@/bindings";
import {
  awaitsManualStart,
  endReasonKey,
  formatQuickNoteDuration,
  parseQuickNoteMarkdown,
  retryKindForEntry,
} from "@/lib/quickNotes";
import { MarkdownContent } from "../whats-new/MarkdownContent";
import { AudioPlayer } from "../ui/AudioPlayer";
import { Button } from "../ui/Button";

export function QuickNoteDetail({
  detail,
  retrying,
  deleting,
  onBack,
  onRetry,
  onDelete,
}: {
  detail: QuickNoteEntryDetail;
  retrying: boolean;
  deleting: boolean;
  onBack: () => void;
  onRetry: () => Promise<void>;
  onDelete: () => Promise<void>;
}) {
  const { t, i18n } = useTranslation();
  const [asrOpen, setAsrOpen] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const parsed = useMemo(
    () => parseQuickNoteMarkdown(detail.note_markdown),
    [detail.note_markdown],
  );
  const [started, setStarted] = useState(false);
  const awaitingStart = awaitsManualStart(detail.summary) && !started;
  const retryKind =
    awaitsManualStart(detail.summary) && started
      ? null
      : retryKindForEntry(detail.summary);
  const endReason = endReasonKey(detail.summary.capture_end_reason);
  const recordedAt = detail.summary.created_at
    ? new Date(detail.summary.created_at).toLocaleString(i18n.language)
    : "";
  const title =
    parsed.title ||
    detail.summary.title ||
    detail.summary.preview ||
    t("quickNotes.untitled");
  const audioSrc =
    detail.summary.has_audio && detail.audio_path
      ? convertFileSrc(detail.audio_path)
      : null;

  return (
    <section
      className="qs-quick-detail"
      aria-labelledby="quick-note-detail-title"
    >
      <Button type="button" variant="ghost" size="sm" onClick={onBack}>
        <ArrowLeft size={14} aria-hidden="true" />
        {t("quickNotes.back")}
      </Button>
      <header className="qs-quick-detail-header">
        <h2 id="quick-note-detail-title">{title}</h2>
        <p className="qs-quick-caption">
          {t("quickNotes.recordedAt", { time: recordedAt })} ·{" "}
          {formatQuickNoteDuration(detail.summary.duration_ms)}
        </p>
      </header>
      {endReason && (
        <p className="qs-quick-alert" role="status">
          {t("quickNotes.overlay.savedAfter", { reason: t(endReason) })}
        </p>
      )}
      {parsed.cleanupMode === "plain" && (
        <span className="qs-quick-plain">{t("quickNotes.plainMode")}</span>
      )}
      {detail.note_markdown ? (
        <>
          <div className="qs-quick-section">
            <h3>{t("quickNotes.faithful")}</h3>
            <MarkdownContent markdown={parsed.faithful || parsed.body} />
          </div>
          {parsed.aiNotes && (
            <div className="qs-quick-section">
              <h3>{t("quickNotes.aiNotes")}</h3>
              <MarkdownContent markdown={parsed.aiNotes} />
            </div>
          )}
        </>
      ) : (
        <p className="qs-quick-caption">
          {t(
            awaitingStart
              ? "quickNotes.awaitingStart"
              : "quickNotes.status.processing",
          )}
        </p>
      )}
      <div className="qs-quick-section">
        <Button
          type="button"
          variant="secondary"
          size="sm"
          onClick={() => setAsrOpen((open) => !open)}
        >
          {t(asrOpen ? "quickNotes.hideAsr" : "quickNotes.showAsr")}
        </Button>
        {asrOpen && (
          <p className="qs-quick-asr">
            {detail.asr_text?.trim() || t("quickNotes.asrMissing")}
          </p>
        )}
      </div>
      <div className="qs-quick-section">
        <h3>{t("quickNotes.playAudio")}</h3>
        {audioSrc ? (
          <AudioPlayer key={detail.summary.id} src={audioSrc} />
        ) : (
          <p className="qs-quick-caption">{t("quickNotes.audioMissing")}</p>
        )}
      </div>
      {detail.retry_note_files.length > 0 && (
        <div className="qs-quick-alert" role="status">
          <p>{t("quickNotes.retryEditHint")}</p>
          <Button
            type="button"
            variant="secondary"
            size="sm"
            onClick={() =>
              void commands.quickNoteOpenEntryFolder(detail.summary.id)
            }
          >
            {t("quickNotes.openRetryFolder")}
          </Button>
        </div>
      )}
      <div className="qs-quick-actions">
        <Button
          type="button"
          variant="secondary"
          size="sm"
          onClick={() =>
            void commands.quickNoteOpenEntryFolder(detail.summary.id)
          }
        >
          <FolderOpen size={13} aria-hidden="true" />
          {t("quickNotes.openNoteFolder")}
        </Button>
        {retryKind && (
          <Button
            type="button"
            variant="primary-soft"
            size="sm"
            disabled={retrying}
            onClick={() => {
              if (awaitingStart) setStarted(true);
              void onRetry();
            }}
          >
            <RefreshCw size={13} aria-hidden="true" />
            {t(
              retrying
                ? "quickNotes.retrying"
                : awaitingStart
                  ? "quickNotes.startTranscribe"
                  : retryKind === "transcribe"
                    ? "quickNotes.retryTranscribe"
                    : "quickNotes.retryCleanup",
            )}
          </Button>
        )}
        <Button
          type="button"
          variant="danger-ghost"
          size="sm"
          disabled={deleting}
          onClick={() => setConfirmDelete(true)}
        >
          <Trash2 size={13} aria-hidden="true" />
          {t("quickNotes.delete")}
        </Button>
      </div>
      {confirmDelete && (
        <div
          className="qs-quick-delete-confirm"
          role="group"
          aria-label={t("quickNotes.delete")}
        >
          <p>{t("quickNotes.deleteQuestion")}</p>
          <div className="qs-quick-actions">
            <Button
              type="button"
              variant="danger"
              disabled={deleting}
              onClick={() => void onDelete()}
            >
              {t(deleting ? "quickNotes.deleting" : "quickNotes.confirmDelete")}
            </Button>
            <Button
              type="button"
              variant="secondary"
              disabled={deleting}
              onClick={() => setConfirmDelete(false)}
            >
              {t("quickNotes.keep")}
            </Button>
          </div>
        </div>
      )}
    </section>
  );
}
