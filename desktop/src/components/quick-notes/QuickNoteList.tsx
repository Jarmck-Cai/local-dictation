import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { listen } from "@tauri-apps/api/event";
import { RefreshCw } from "lucide-react";
import { toast } from "sonner";
import { commands, type QuickNoteEntrySummary } from "@/bindings";
import {
  endReasonKey,
  entryTitle,
  formatQuickNoteDuration,
  listBadge,
  retryErrorMessage,
  retryKindForEntry,
  retryLabelKey,
} from "@/lib/quickNotes";
import { Button } from "../ui/Button";

export const useQuickNoteActions = (refresh: (noteId: string) => void) => {
  const { t } = useTranslation();
  const [retryingId, setRetryingId] = useState<string | null>(null);
  const refreshRef = useRef(refresh);
  refreshRef.current = refresh;

  useEffect(() => {
    const stops = ["dictation-cloud-state", "cloud-gateway-updated"].map(
      (event) => listen(event, () => refreshRef.current("")),
    );
    return () => {
      stops.forEach((stop) => void stop.then((unlisten) => unlisten()));
    };
  }, []);

  const showError = useCallback(
    (error: string) => {
      const { key, reasonKey } = retryErrorMessage(error);
      toast.error(t(key, { reason: reasonKey ? t(reasonKey) : "" }));
    },
    [t],
  );

  const retry = useCallback(
    async (noteId: string) => {
      setRetryingId(noteId);
      try {
        const result = await commands.quickNoteRetryEntry(noteId);
        if (result.status === "ok") toast.success(t("quickNotes.retryStarted"));
        else showError(result.error);
      } finally {
        setRetryingId(null);
        refreshRef.current(noteId);
      }
    },
    [showError, t],
  );

  return { retryingId, retry, showError };
};

export const QuickNoteList = ({
  entries,
  retryingId,
  onOpen,
  onRetry,
}: {
  entries: QuickNoteEntrySummary[];
  retryingId: string | null;
  onOpen: (noteId: string) => void;
  onRetry: (noteId: string) => Promise<void>;
}) => {
  const { t, i18n } = useTranslation();
  if (entries.length === 0) {
    return <p className="qs-empty">{t("quickNotes.emptyList")}</p>;
  }

  return (
    <div className="qs-quick-list">
      {entries.map((entry) => {
        const badge = listBadge(entry);
        const retryKind = badge ? retryKindForEntry(entry) : null;
        const endReason = endReasonKey(entry.capture_end_reason);
        const recorded = entry.created_at
          ? new Date(entry.created_at).toLocaleString(i18n.language)
          : "";
        return (
          <div
            className="qs-quick-item"
            key={entry.id}
            data-note-id={entry.id}
            data-retry={retryKind ? "true" : "false"}
          >
            <button
              type="button"
              className="qs-quick-row"
              onClick={() => onOpen(entry.id)}
            >
              <div>
                <div className="qs-quick-row-title">
                  {entryTitle(entry, t("quickNotes.untitled"))}
                </div>
                <div className="qs-quick-row-meta">
                  <span>{recorded}</span>
                  <span>{formatQuickNoteDuration(entry.duration_ms)}</span>
                  {endReason && <span>{t(endReason)}</span>}
                </div>
              </div>
              {badge && (
                <span
                  className="qs-quick-status"
                  data-state={badge.state}
                  data-tone={badge.tone}
                >
                  {t(badge.labelKey)}
                </span>
              )}
            </button>
            {retryKind && (
              <Button
                type="button"
                variant="ghost"
                size="sm"
                className="qs-quick-item-retry"
                disabled={retryingId !== null}
                onClick={() => void onRetry(entry.id)}
              >
                <RefreshCw size={13} aria-hidden="true" />
                {t(retryLabelKey(entry, retryKind))}
              </Button>
            )}
          </div>
        );
      })}
    </div>
  );
};
