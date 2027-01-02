import { convertFileSrc } from "@tauri-apps/api/core";
import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { ArrowLeft, FolderOpen, RefreshCw, Trash2 } from "lucide-react";
import type { QuickNoteEntryDetail } from "@/bindings";
import { commands } from "@/bindings";
import {
  detailStatus,
  endReasonKey,
  formatQuickNoteDuration,
  isRawNote,
  parseQuickNoteMarkdown,
  retryLabelKey,
  retryOffer,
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
  const offer = retryOffer(detail);
  const retryKind = offer?.kind ?? null;
  const endReason = endReasonKey(detail.summary.capture_end_reason);
  const status = detailStatus(detail.summary);
  const raw = isRawNote(detail.summary, parsed.cleanupMode);
  const blocked = offer?.blockedKey ?? null;
  const fallbackText = detail.note_markdown
    ? ""
    : (detail.asr_text?.trim() ?? "");
  const retryButton = retryKind && (
    <Button
      type="button"
      variant={status?.prominence === "panel" ? "primary-soft" : "secondary"}
      size="sm"
      disabled={retrying}
      onClick={() => void onRetry()}
    >
      <RefreshCw size={13} aria-hidden="true" />
      {t(
        retrying
          ? "quickNotes.retrying"
          : retryLabelKey(detail.summary, retryKind),
      )}
    </Button>
  );
  const retryHints = (
    <>
      {blocked && (
        <p className="qs-quick-caption">
          {t("quickNotes.retryBlocked", { reason: t(blocked) })}
        </p>
      )}
      {!detail.retry_blocked_reason &&
        retryKind === "cleanup" &&
        detail.summary.note_edited && (
          <p className="qs-quick-caption">
            {t("quickNotes.retryProtectedHint")}
          </p>
        )}
    </>
  );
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
      {status?.prominence === "panel" && (
        <div
          className="qs-quick-state-panel"
          data-state={status.state}
          data-tone={status.tone}
          role="status"
        >
          {status.labelKey && <strong>{t(status.labelKey)}</strong>}
          {status.reasonKey && <p>{t(status.reasonKey)}</p>}
          {status.code && (
            <p className="qs-quick-caption">
              {t("quickNotes.reasonCode", { code: status.code })}
            </p>
          )}
          {retryHints}
          {retryButton && <div className="qs-quick-actions">{retryButton}</div>}
        </div>
      )}
      {detail.note_markdown ? (
        <>
          <div className="qs-quick-section">
            <h3>{t(raw ? "quickNotes.rawBody" : "quickNotes.faithful")}</h3>
            <MarkdownContent markdown={parsed.faithful || parsed.body} />
          </div>
          {!raw && parsed.aiNotes && (
            <div className="qs-quick-section">
              <h3>{t("quickNotes.aiNotes")}</h3>
              <MarkdownContent markdown={parsed.aiNotes} />
            </div>
          )}
        </>
      ) : fallbackText ? (
        <div className="qs-quick-section">
          <h3>{t("quickNotes.rawBody")}</h3>
          <p className="qs-quick-asr">{fallbackText}</p>
        </div>
      ) : (
        !detail.summary.is_active && (
          <p className="qs-quick-caption">{t("quickNotes.noContent")}</p>
        )
      )}
      {status?.prominence === "note" && (
        <div className="qs-quick-state-note" data-state={status.state}>
          {status.reasonKey && (
            <p className="qs-quick-caption">{t(status.reasonKey)}</p>
          )}
          {retryHints}
          {retryButton && <div className="qs-quick-actions">{retryButton}</div>}
        </div>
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
          <p className="qs-quick-path">
            {t("quickNotes.retryReferenceFiles", {
              files: detail.retry_note_files.join(", "),
            })}
          </p>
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
