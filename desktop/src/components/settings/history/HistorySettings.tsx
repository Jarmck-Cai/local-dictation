import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { save } from "@tauri-apps/plugin-dialog";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import {
  Check,
  ChevronDown,
  Copy,
  Download,
  FolderOpen,
  RefreshCw,
  Search,
  Trash2,
} from "lucide-react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { commands, type HistoryEntry } from "@/bindings";
import { formatDateTime } from "@/utils/dateFormat";
import { useDictationData } from "@/hooks/DictationData";
import { useHistorySearch } from "@/hooks/useHistorySearch";
import {
  recentHistoryEntries,
  type CorrectionDraft,
} from "@/lib/historySearchState";
import { historyFinalText } from "@/lib/usageSummary";
import {
  HISTORY_CORRECTION_COLLAPSED_BY_DEFAULT,
  HISTORY_FULL_TEXT_MAX_HEIGHT,
} from "@/lib/historyCardLayout";
import {
  exportedFileName,
  HISTORY_EXPORT_TOAST_DURATION_MS,
  revealExportedRecording,
  withWavExtension as withExportWavExtension,
} from "@/lib/historyExportToast";
import {
  HISTORY_RETRY_CONFIRM_TIMEOUT_MS,
  idleHistoryInlineConfirm,
  reduceHistoryInlineConfirm,
} from "@/lib/historyInlineConfirm";
import { historyRetrySuccessKey } from "@/lib/historyRetryToast";
import { Button } from "../../ui/Button";
import { copyToClipboard } from "./clipboard";
import {
  dictationApi,
  type DictationTiming,
  type VocabularyView,
} from "@/lib/dictationApi";
import { DictationTimingDetails } from "../DictationTiming";
import { CorrectionSample } from "./CorrectionSample";
import { UsageOverview } from "../UsageOverview";
import "./historyWorkspace.css";

const HISTORY_BATCH = 15;

const RETRY_ERROR_CODES = [
  "audio_expired",
  "empty_audio",
  "empty_transcription",
  "gateway_unavailable",
  "gateway_not_active",
  "gateway_timeout",
  "gateway_unreachable",
  "gateway_unauthorized",
  "gateway_audio_too_large",
  "gateway_upstream_error",
  "gateway_http_error",
  "gateway_invalid_response",
  "gateway_response_too_large",
  "invalid_audio_name",
] as const;

const defaultExportFileName = (entry: HistoryEntry) => {
  const date = new Date(entry.timestamp * 1000);
  const pad = (value: number) => String(value).padStart(2, "0");
  return `qingshu-${date.getFullYear()}${pad(date.getMonth() + 1)}${pad(date.getDate())}-${pad(date.getHours())}${pad(date.getMinutes())}${pad(date.getSeconds())}.wav`;
};

const withWavExtension = withExportWavExtension;

export const HistorySettings = ({
  active,
  onOpenUsage,
}: {
  active: boolean;
  onOpenUsage: () => void;
}) => {
  const { t, i18n } = useTranslation();
  const {
    history,
    timing: { metrics },
  } = useDictationData();
  const [allHistory, setAllHistory] = useState(false);
  const [visibleLimit, setVisibleLimit] = useState(HISTORY_BATCH);
  const scrollRef = useRef<HTMLDivElement>(null);
  const moreRef = useRef<HTMLDivElement>(null);
  const search = useHistorySearch(allHistory);
  const { state, expandedId } = search;
  const entries = allHistory
    ? search.entries
    : recentHistoryEntries(history.entries, visibleLimit);
  const loading = allHistory ? search.loading : history.loading;
  const failed = allHistory ? search.failed : history.failed;
  const retry = allHistory ? search.retry : history.retry;
  const { hasMore, loadMore, loadingMore, moreFailed } = history;
  const hasCachedRows = visibleLimit < history.entries.length;
  const canLoadMore = !allHistory && (hasCachedRows || hasMore);

  const revealMore = useCallback(() => {
    if (hasCachedRows) setVisibleLimit((limit) => limit + HISTORY_BATCH);
    else if (!loadingMore) {
      setVisibleLimit(history.entries.length + HISTORY_BATCH);
      void loadMore();
    }
  }, [hasCachedRows, history.entries.length, loadMore, loadingMore]);

  useEffect(() => {
    const root = scrollRef.current;
    const sentinel = moreRef.current;
    if (
      !active ||
      !root ||
      !sentinel ||
      !canLoadMore ||
      loading ||
      failed ||
      (!hasCachedRows && (loadingMore || moreFailed)) ||
      typeof IntersectionObserver === "undefined"
    )
      return;
    const observer = new IntersectionObserver(
      (items) => {
        if (items.some((item) => item.isIntersecting)) revealMore();
      },
      { root, rootMargin: "0px 0px 48px 0px" },
    );
    observer.observe(sentinel);
    return () => observer.disconnect();
  }, [
    active,
    canLoadMore,
    failed,
    hasCachedRows,
    loading,
    loadingMore,
    moreFailed,
    revealMore,
    visibleLimit,
  ]);

  useLayoutEffect(() => {
    scrollRef.current?.scrollTo({ top: 0 });
  }, [allHistory, search.query, search.page]);

  const showRecent = () => {
    setAllHistory(false);
    void state.setInput("");
  };

  const today = new Date();
  const yesterday = new Date(today);
  yesterday.setDate(today.getDate() - 1);
  const groups = new Map<string, { label: string; entries: HistoryEntry[] }>();
  for (const entry of entries) {
    const date = new Date(entry.timestamp * 1000);
    const key = date.toDateString();
    const label =
      key === today.toDateString()
        ? t("dictation.history.today")
        : key === yesterday.toDateString()
          ? t("dictation.history.yesterday")
          : date.toLocaleDateString(i18n.language, {
              month: "long",
              day: "numeric",
            });
    if (!groups.has(key)) groups.set(key, { label, entries: [] });
    groups.get(key)!.entries.push(entry);
  }

  return (
    <div className="qs-page qs-history-workspace">
      <div className="qs-history-controls">
        <div className="qs-history-toolbar">
          <div className="qs-history-search">
            <label htmlFor="history-search" className="sr-only">
              {t("dictation.historyWorkspace.searchLabel")}
            </label>
            <Search size={16} aria-hidden="true" />
            <input
              id="history-search"
              type="search"
              value={search.input}
              aria-describedby="history-search-help"
              aria-invalid={search.invalidQuery}
              placeholder={t("dictation.historyWorkspace.searchPlaceholder")}
              onChange={(event) => {
                const input = event.currentTarget.value;
                if (!state.snapshot.composing && input.trim())
                  setAllHistory(true);
                void state.setInput(input);
              }}
              onCompositionStart={() => state.compositionStart()}
              onCompositionEnd={(event) => {
                const input = event.currentTarget.value;
                if (input.trim()) setAllHistory(true);
                void state.compositionEnd(input);
              }}
            />
          </div>
          <div className="flex flex-wrap gap-2">
            {allHistory && (
              <Button
                variant="secondary"
                size="sm"
                onClick={() => void state.refresh()}
                disabled={loading || search.invalidQuery || search.composing}
              >
                {t("dictation.historyWorkspace.refresh")}
              </Button>
            )}
            <Button
              variant="ghost"
              size="sm"
              onClick={allHistory ? showRecent : () => setAllHistory(true)}
            >
              {t(
                allHistory
                  ? "dictation.historyWorkspace.back"
                  : "dictation.historyWorkspace.allHistory",
              )}
            </Button>
          </div>
        </div>
        <p
          id="history-search-help"
          className={
            search.invalidQuery ? "mb-3 text-xs text-error" : "sr-only"
          }
          role={search.invalidQuery ? "alert" : undefined}
        >
          {t(
            search.invalidQuery
              ? "dictation.historyWorkspace.queryTooLong"
              : "dictation.historyWorkspace.searchHelp",
          )}
        </p>
      </div>
      <UsageOverview compact onOpenUsage={onOpenUsage} />
      <div
        ref={scrollRef}
        className="qs-history-scroll"
        role="region"
        tabIndex={0}
        aria-label={t("dictation.history.title")}
      >
        {allHistory && search.refreshAvailable && (
          <p role="status" className="qs-history-caption mb-3">
            {t("dictation.historyWorkspace.newRecords")}
          </p>
        )}
        {loading && !entries.length && (
          <p role="status" className="qs-empty">
            {t("settings.history.loading")}
          </p>
        )}
        {failed && (
          <div className="qs-inline-alert" role="alert">
            <p>{t("dictation.history.loadFailed")}</p>
            <Button variant="secondary" onClick={retry}>
              {t("dictation.retry")}
            </Button>
          </div>
        )}
        {!loading &&
          !failed &&
          !entries.length &&
          !(allHistory && search.invalidQuery) && (
            <p className="qs-empty">
              {t(
                allHistory && search.query
                  ? "dictation.historyWorkspace.noMatches"
                  : "dictation.history.empty",
              )}
            </p>
          )}
        {[...groups].map(([key, group]) => (
          <section key={key} className="qs-day-group" aria-label={group.label}>
            <div className="qs-day-heading">
              <h2>{group.label}</h2>
              <span>
                {t("dictation.history.recordCount", {
                  count: group.entries.length,
                })}
              </span>
            </div>
            {group.entries.map((entry) => (
              <HistoryEntryCard
                key={entry.id}
                entry={entry}
                timing={metrics.find((row) => row.history_id === entry.id)}
                latest={!allHistory && entries[0]?.id === entry.id}
                expanded={expandedId === entry.id}
                onToggle={() => state.toggleExpanded(entry.id)}
                draft={search.drafts.get(entry.id)}
                onDraftChange={(text) => state.setDraftText(entry.id, text)}
                onSubmitted={(sample, review) =>
                  state.markSubmitted(entry.id, sample, review)
                }
                onReviewChange={(review) => state.setReview(entry.id, review)}
                onReviewRefresh={() =>
                  void state.refreshReview(entry.id, dictationApi.getVocabulary)
                }
                onSubmittingChange={(submitting) =>
                  state.setSubmitting(entry.id, submitting)
                }
                onDelete={async () => {
                  await history.removeEntry(entry.id);
                  state.receive({ action: "deleted", id: entry.id });
                }}
              />
            ))}
          </section>
        ))}
        {canLoadMore && entries.length > 0 && !failed && (
          <div ref={moreRef} className="qs-history-more">
            {!hasCachedRows && loadingMore ? (
              <span role="status">{t("settings.history.loading")}</span>
            ) : (
              <Button size="sm" variant="ghost" onClick={revealMore}>
                {t(
                  !hasCachedRows && moreFailed
                    ? "dictation.retry"
                    : "dictation.history.loadOlder",
                )}
              </Button>
            )}
          </div>
        )}
        {allHistory && (
          <nav
            className="qs-history-pagination"
            aria-label={t("dictation.historyWorkspace.title")}
          >
            <Button
              variant="secondary"
              size="sm"
              onClick={() => void state.previous()}
              disabled={
                loading ||
                search.page <= 1 ||
                search.invalidQuery ||
                search.composing
              }
            >
              {t("dictation.historyWorkspace.previous")}
            </Button>
            <span aria-live="polite">
              {t("dictation.historyWorkspace.page", { page: search.page })}
            </span>
            <Button
              variant="secondary"
              size="sm"
              onClick={() => void state.next()}
              disabled={
                loading ||
                failed ||
                !search.hasMore ||
                search.invalidQuery ||
                search.composing
              }
            >
              {t("dictation.historyWorkspace.next")}
            </Button>
          </nav>
        )}
        <p className="qs-history-retention text-xs text-muted leading-relaxed">
          {t("dictation.retention")}
        </p>
      </div>
    </div>
  );
};

const HistoryEntryCard = ({
  entry,
  onDelete,
  timing,
  latest,
  expanded,
  onToggle,
  draft,
  onDraftChange,
  onSubmitted,
  onSubmittingChange,
  onReviewChange,
  onReviewRefresh,
}: {
  entry: HistoryEntry;
  onDelete: () => Promise<void>;
  timing?: DictationTiming;
  latest: boolean;
  expanded: boolean;
  onToggle: () => void;
  draft: CorrectionDraft | undefined;
  onDraftChange: (text: string) => void;
  onSubmitted: (sample: string, review: VocabularyView) => void;
  onSubmittingChange: (submitting: boolean) => void;
  onReviewChange: (review: VocabularyView) => void;
  onReviewRefresh: () => void;
}) => {
  const { t, i18n } = useTranslation();
  const [copied, setCopied] = useState<"final" | "raw" | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [retrying, setRetrying] = useState(false);
  const [retryConfirm, setRetryConfirm] = useState(idleHistoryInlineConfirm);
  const [correctionOpen, setCorrectionOpen] = useState(
    !HISTORY_CORRECTION_COLLAPSED_BY_DEFAULT,
  );
  const timerRef = useRef<ReturnType<typeof setTimeout>>();
  const confirmTimerRef = useRef<ReturnType<typeof setTimeout>>();
  const retryConfirmRef = useRef<HTMLButtonElement>(null);
  const rowLocked = retrying;
  const finalText = historyFinalText(entry);
  const hasDifferentRaw = entry.transcription_text !== finalText;
  const displayText = finalText || t("settings.history.transcriptionFailed");
  const audioAvailable = entry.audio_exists;
  const audioBusy = exporting || retrying;
  const detailsId = `history-details-${entry.id}`;
  const date = new Date(entry.timestamp * 1000);
  const time = (
    <time
      className="qs-record-time"
      title={formatDateTime(String(entry.timestamp), i18n.language)}
      dateTime={date.toISOString()}
    >
      {date.toLocaleTimeString(i18n.language, {
        hour: "2-digit",
        minute: "2-digit",
      })}
    </time>
  );
  useEffect(
    () => () => {
      clearTimeout(timerRef.current);
      clearTimeout(confirmTimerRef.current);
    },
    [],
  );

  const cancelRetryConfirm = (
    reason: "cancel" | "timeout" | "escape" | "outside" | "expand",
  ) => {
    setRetryConfirm(
      (current) => reduceHistoryInlineConfirm(current, { type: reason }).state,
    );
    clearTimeout(confirmTimerRef.current);
  };

  useEffect(() => {
    if (retryConfirm.phase !== "confirming") return;
    confirmTimerRef.current = setTimeout(() => {
      cancelRetryConfirm("timeout");
    }, HISTORY_RETRY_CONFIRM_TIMEOUT_MS);
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") cancelRetryConfirm("escape");
    };
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (target && retryConfirmRef.current?.contains(target)) return;
      cancelRetryConfirm("outside");
    };
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("pointerdown", onPointerDown);
    return () => {
      clearTimeout(confirmTimerRef.current);
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("pointerdown", onPointerDown);
    };
  }, [retryConfirm.phase]);

  useEffect(() => {
    if (expanded) cancelRetryConfirm("expand");
  }, [expanded]);

  const copy = async (kind: "final" | "raw") => {
    if (
      !(await copyToClipboard(
        kind === "final" ? finalText : entry.transcription_text,
      ))
    ) {
      toast.error(t("settings.history.copyError"));
      return;
    }
    setCopied(kind);
    clearTimeout(timerRef.current);
    timerRef.current = setTimeout(() => setCopied(null), 2000);
  };
  const remove = async () => {
    setDeleting(true);
    try {
      await onDelete();
    } catch {
      toast.error(t("settings.history.deleteError"));
    } finally {
      setDeleting(false);
    }
  };
  const retryErrorMessage = (code: string) => {
    if ((RETRY_ERROR_CODES as readonly string[]).includes(code)) {
      return t(`dictation.history.retryErrors.${code}`);
    }
    return t("dictation.history.retryErrors.generic");
  };
  const exportAudio = async () => {
    if (!audioAvailable) {
      toast.error(t("dictation.history.audioExpired"));
      return;
    }
    setExporting(true);
    try {
      const destination = await save({
        title: t("dictation.history.exportSaveTitle"),
        defaultPath: defaultExportFileName(entry),
        filters: [
          {
            name: t("dictation.history.wavFile"),
            extensions: ["wav"],
          },
        ],
      });
      if (!destination) return;
      const exportedPath = withWavExtension(destination);
      const result = await commands.exportHistoryEntryAudio(
        entry.id,
        exportedPath,
      );
      if (result.status !== "ok") {
        toast.error(
          result.error === "audio_expired"
            ? t("dictation.history.audioExpired")
            : t("dictation.history.exportFailed"),
        );
        return;
      }
      toast.success(t("dictation.history.exportSuccess"), {
        description: exportedFileName(exportedPath),
        duration: HISTORY_EXPORT_TOAST_DURATION_MS,
        action: {
          label: (
            <span className="inline-flex items-center gap-1">
              <FolderOpen size={14} aria-hidden="true" />
              {t("dictation.history.exportShowInFolder")}
            </span>
          ),
          onClick: (event) => {
            event.preventDefault();
            void revealExportedRecording(exportedPath, revealItemInDir).then(
              (revealed) => {
                if (!revealed) {
                  toast.error(t("dictation.history.exportRevealFailed"));
                }
              },
            );
          },
        },
      });
    } catch {
      toast.error(t("dictation.history.exportFailed"));
    } finally {
      setExporting(false);
    }
  };
  const retryRecognition = async () => {
    if (!audioAvailable) {
      toast.error(t("dictation.history.retryErrors.audio_expired"));
      return;
    }
    if (retrying) return;
    setRetrying(true);
    try {
      const result = await commands.retryHistoryEntryTranscription(entry.id);
      if (result.status !== "ok") {
        toast.error(retryErrorMessage(result.error));
        return;
      }
      toast.success(
        t(
          historyRetrySuccessKey(
            result.data.engine,
            result.data.cleanup_fallback,
          ),
        ),
      );
    } catch {
      toast.error(t("dictation.history.retryFailedKeepOriginal"));
    } finally {
      setRetrying(false);
      setRetryConfirm(
        (current) =>
          reduceHistoryInlineConfirm(current, { type: "finished" }).state,
      );
    }
  };
  const onCollapsedRetryClick = () => {
    if (!audioAvailable || rowLocked) return;
    const next = reduceHistoryInlineConfirm(retryConfirm, { type: "click" });
    setRetryConfirm(next.state);
    if (next.startRetry) void retryRecognition();
  };

  return (
    <article
      className={`qs-record ${expanded ? "qs-record-expanded" : ""}`}
      data-latest={latest}
    >
      <div className="qs-record-row">
        {expanded && time}
        {expanded && (
          <p
            className="qs-record-full"
            style={{ maxHeight: HISTORY_FULL_TEXT_MAX_HEIGHT }}
          >
            {displayText}
          </p>
        )}
        <button
          type="button"
          className="qs-record-toggle"
          aria-expanded={expanded}
          aria-controls={detailsId}
          aria-label={expanded ? t("dictation.history.collapse") : undefined}
          onClick={onToggle}
          disabled={rowLocked}
        >
          {!expanded && (
            <>
              {time}
              <span className="qs-record-preview">{displayText}</span>
            </>
          )}
          <ChevronDown
            size={15}
            className="qs-record-chevron"
            aria-hidden="true"
          />
        </button>
        <div className="qs-record-actions">
          <Button
            variant="ghost"
            size="sm"
            className="qs-copy"
            aria-label={t(
              copied === "final"
                ? "dictation.history.copied"
                : "dictation.history.copy",
            )}
            title={t(
              copied === "final"
                ? "dictation.history.copied"
                : "dictation.history.copy",
            )}
            onClick={() => copy("final")}
            disabled={deleting || rowLocked || !finalText.trim()}
          >
            {copied === "final" ? (
              <Check size={13} aria-hidden="true" />
            ) : (
              <Copy size={13} aria-hidden="true" />
            )}
          </Button>
          {!expanded && audioAvailable && (
            <button
              ref={retryConfirmRef}
              type="button"
              className={`qs-retry-quick${
                retryConfirm.phase === "confirming" ? " qs-retry-confirm" : ""
              }`}
              aria-label={t(
                retryConfirm.phase === "confirming"
                  ? "dictation.history.retryConfirm"
                  : "dictation.history.retryQuick",
              )}
              title={t(
                retryConfirm.phase === "confirming"
                  ? "dictation.history.retryConfirm"
                  : "dictation.history.retryQuick",
              )}
              disabled={deleting || rowLocked}
              onClick={onCollapsedRetryClick}
            >
              <RefreshCw
                size={13}
                aria-hidden="true"
                className={retrying ? "qs-retry-spin" : undefined}
              />
              {retryConfirm.phase === "confirming" && (
                <span>{t("dictation.history.retryConfirm")}</span>
              )}
            </button>
          )}
        </div>
      </div>
      <div
        id={detailsId}
        hidden={!expanded}
        className="qs-record-details space-y-4"
      >
        <div className="qs-record-audio-actions">
          <Button
            variant="secondary"
            size="sm"
            onClick={() => void exportAudio()}
            disabled={deleting || audioBusy || !audioAvailable}
            title={
              audioAvailable
                ? t("dictation.history.exportAudio")
                : t("dictation.history.audioExpired")
            }
            className="flex items-center gap-1.5"
          >
            <Download size={13} aria-hidden="true" />
            {t(
              exporting
                ? "dictation.history.exporting"
                : "dictation.history.exportAudio",
            )}
          </Button>
          <Button
            variant="secondary"
            size="sm"
            onClick={() => void retryRecognition()}
            disabled={deleting || audioBusy || !audioAvailable}
            title={
              audioAvailable
                ? t("dictation.history.retry")
                : t("dictation.history.audioExpired")
            }
            className="flex items-center gap-1.5"
          >
            <RefreshCw
              size={13}
              aria-hidden="true"
              className={retrying ? "qs-retry-spin" : undefined}
            />
            {t(
              retrying
                ? "dictation.history.retrying"
                : "dictation.history.retry",
            )}
          </Button>
        </div>
        {entry.post_process_requested && !entry.post_processed_text && (
          <p className="text-xs text-text/55">
            {t("dictation.history.originalUsed")}
          </p>
        )}
        {hasDifferentRaw && (
          <details className="qs-detail-section">
            <summary>{t("dictation.history.raw")}</summary>
            <div className="pt-3 space-y-3">
              <p className="select-text cursor-text whitespace-pre-wrap break-words text-sm text-text/70">
                {entry.transcription_text ||
                  t("settings.history.transcriptionFailed")}
              </p>
              <Button
                variant="secondary"
                size="sm"
                disabled={
                  deleting || rowLocked || !entry.transcription_text.trim()
                }
                onClick={() => copy("raw")}
              >
                {t(
                  copied === "raw"
                    ? "dictation.history.copied"
                    : "dictation.history.copyRaw",
                )}
              </Button>
            </div>
          </details>
        )}
        {timing && (
          <details className="qs-detail-section">
            <summary>{t("dictation.history.timing")}</summary>
            <div className="pt-3">
              <DictationTimingDetails timing={timing} />
            </div>
          </details>
        )}
        {finalText.trim() && (
          <details
            className="qs-detail-section qs-correction-toggle"
            open={correctionOpen}
            onToggle={(event) => setCorrectionOpen(event.currentTarget.open)}
          >
            <summary>{t("dictation.correction.title")}</summary>
            <div className="pt-3">
              <CorrectionSample
                historyId={entry.id}
                draft={draft}
                onTextChange={onDraftChange}
                onSubmitted={onSubmitted}
                onSubmittingChange={onSubmittingChange}
                onReviewChange={onReviewChange}
                onReviewRefresh={onReviewRefresh}
              />
            </div>
          </details>
        )}
        {!audioAvailable && (
          <p className="text-xs text-text/55" role="status">
            {t("dictation.history.audioExpired")}
          </p>
        )}
        <div className="flex items-center justify-between gap-4 border-t border-mid-gray/15 pt-3">
          <p className="text-xs text-text/45">
            {t("dictation.history.inputAttempt")}
          </p>
          <Button
            variant="danger-ghost"
            size="sm"
            onClick={remove}
            disabled={deleting || audioBusy || rowLocked}
            className="flex items-center gap-1.5 shrink-0"
          >
            <Trash2 size={13} aria-hidden="true" />
            {t("settings.history.delete")}
          </Button>
        </div>
      </div>
    </article>
  );
};
