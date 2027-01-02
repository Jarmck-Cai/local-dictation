import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { FolderOpen, Square } from "lucide-react";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent,
} from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import {
  commands,
  type QuickNoteCaptureStatus,
  type QuickNoteDirectoryInfo,
  type QuickNoteEntryDetail,
  type QuickNoteEntrySummary,
} from "@/bindings";
import { useOsType } from "@/hooks/useOsType";
import { useQuickNoteCapture } from "@/hooks/useQuickNoteCapture";
import { useSettings } from "@/hooks/useSettings";
import { formatKeyCombination } from "@/lib/utils/keyboard";
import {
  awaitsManualStart,
  captureElapsedMs,
  captureErrorKey,
  capturePhaseFromStatus,
  createRequestGate,
  directoryErrorKey,
  endReasonKey,
  entryTitle,
  formatQuickNoteDuration,
  isCaptureActive,
  isForbiddenDirectory,
  listStatusKind,
  pageNoticeMs,
  QUICK_NOTE_UPDATED_EVENT,
  type QuickNoteUpdatedPayload,
} from "@/lib/quickNotes";
import { QuickNoteShortcuts } from "../settings/QuickNoteShortcuts";
import { Button } from "../ui/Button";
import { QuickNoteDetail } from "./QuickNoteDetail";
import "./quickNotes.css";

const scrollParent = (element: HTMLElement | null) =>
  element?.closest<HTMLElement>(".qs-content") ?? null;

export const QuickNotes = () => {
  const { t, i18n } = useTranslation();
  const { settings } = useSettings();
  const osType = useOsType();
  const [directory, setDirectory] = useState<QuickNoteDirectoryInfo | null>(
    null,
  );
  const [entries, setEntries] = useState<QuickNoteEntrySummary[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [detail, setDetail] = useState<QuickNoteEntryDetail | null>(null);
  const [menuOpen, setMenuOpen] = useState(false);
  const [shortcutOpen, setShortcutOpen] = useState(false);
  const [notice, setNotice] = useState<QuickNoteCaptureStatus | null>(null);
  const [retrying, setRetrying] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [loadError, setLoadError] = useState(false);
  const [holding, setHolding] = useState(false);
  const holdingRef = useRef(false);
  const noticeTimer = useRef<number>();
  const detailGate = useRef(createRequestGate());
  const entriesGate = useRef(createRequestGate());
  const pageRef = useRef<HTMLDivElement>(null);
  const anchor = useRef<{ id: string; top: number } | null>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const selectedIdRef = useRef<string | null>(null);
  selectedIdRef.current = selectedId;

  const holdKey = formatKeyCombination(
    settings?.bindings?.quick_note?.current_binding?.trim() ?? "",
    osType,
  );
  const toggleKey = formatKeyCombination(
    settings?.bindings?.quick_note_toggle?.current_binding?.trim() ?? "",
    osType,
  );

  const rememberScrollAnchor = () => {
    const scroller = scrollParent(pageRef.current);
    if (!scroller || scroller.scrollTop <= 0) return;
    const edge = scroller.getBoundingClientRect().top;
    const rows =
      pageRef.current?.querySelectorAll<HTMLElement>("[data-note-id]");
    for (const row of rows ?? []) {
      const rect = row.getBoundingClientRect();
      if (rect.bottom > edge && row.dataset.noteId) {
        anchor.current = { id: row.dataset.noteId, top: rect.top };
        return;
      }
    }
  };

  const loadDirectory = useCallback(async () => {
    const result = await commands.quickNoteGetDirectoryInfo();
    if (result.status === "ok") setDirectory(result.data);
  }, []);

  const loadEntries = useCallback(async () => {
    const isCurrent = entriesGate.current.begin();
    const result = await commands.quickNoteListEntries();
    if (!isCurrent()) return;
    if (result.status === "ok") {
      rememberScrollAnchor();
      setEntries(result.data);
      setLoadError(false);
    } else {
      setLoadError(true);
    }
  }, []);

  const loadDetail = useCallback(
    async (noteId: string) => {
      const isCurrent = detailGate.current.begin();
      const result = await commands.quickNoteGetEntryDetail(noteId);
      if (!isCurrent()) return;
      if (result.status === "ok") setDetail(result.data);
      else toast.error(t("quickNotes.detailFailed"));
    },
    [t],
  );

  useEffect(() => {
    void loadDirectory();
    void loadEntries();
  }, [loadDirectory, loadEntries]);

  // Keep the rows the reader is looking at in place when one is inserted.
  useLayoutEffect(() => {
    const saved = anchor.current;
    anchor.current = null;
    const scroller = scrollParent(pageRef.current);
    if (!saved || !scroller) return;
    const row = pageRef.current?.querySelector<HTMLElement>(
      `[data-note-id="${CSS.escape(saved.id)}"]`,
    );
    if (row) scroller.scrollTop += row.getBoundingClientRect().top - saved.top;
  }, [entries]);

  useEffect(() => {
    if (!selectedId) {
      detailGate.current.cancel();
      setDetail(null);
      return;
    }
    void loadDetail(selectedId);
  }, [selectedId, loadDetail]);

  const {
    status: capture,
    hint,
    elapsedMs,
  } = useQuickNoteCapture((next) => {
    window.clearTimeout(noticeTimer.current);
    if (isCaptureActive(next.phase)) {
      setNotice(null);
      return;
    }
    setNotice(next);
    const hideAfter = pageNoticeMs(next);
    if (hideAfter !== null) {
      noticeTimer.current = window.setTimeout(() => setNotice(null), hideAfter);
    }
    if (next.phase === "saved") {
      void loadEntries();
      void loadDirectory();
    } else if (next.phase === "error") {
      void loadDirectory();
    }
  });

  useEffect(() => () => window.clearTimeout(noticeTimer.current), []);

  useEffect(() => {
    let disposed = false;
    const unlisteners: UnlistenFn[] = [];
    const register = async () => {
      const stopUpdated = await listen<QuickNoteUpdatedPayload>(
        QUICK_NOTE_UPDATED_EVENT,
        ({ payload }) => {
          void loadEntries();
          if (selectedIdRef.current === payload.note_id) {
            void loadDetail(payload.note_id);
          }
        },
      );
      if (disposed) {
        stopUpdated();
      } else {
        unlisteners.push(stopUpdated);
      }
    };
    void register();
    return () => {
      disposed = true;
      unlisteners.forEach((stop) => stop());
    };
  }, [loadDetail, loadEntries]);

  useEffect(() => {
    if (!menuOpen) return;
    const onPointerDown = (event: PointerEvent) => {
      if (menuRef.current?.contains(event.target as Node)) return;
      setMenuOpen(false);
    };
    window.addEventListener("pointerdown", onPointerDown);
    return () => window.removeEventListener("pointerdown", onPointerDown);
  }, [menuOpen]);

  const applyDirectory = async (path: string) => {
    const result = await commands.quickNoteSetDirectory(path);
    if (result.status !== "ok") {
      toast.error(t(directoryErrorKey(result.error)));
      return;
    }
    setDirectory(result.data);
    toast.success(t("quickNotes.directoryUpdated"));
    toast.info(t("quickNotes.directoryFutureOnly"));
    if (result.data.looks_like_sync_folder) {
      toast.warning(t("quickNotes.directorySyncHint"), { duration: 10000 });
    }
    void loadEntries();
  };

  const openFolder = async () => {
    const result = await commands.quickNoteOpenRootFolder();
    if (result.status !== "ok") {
      toast.error(t(directoryErrorKey(result.error)));
      void loadDirectory();
    }
  };

  const changeFolder = async () => {
    const selected = await open({
      directory: true,
      multiple: false,
      title: t("quickNotes.changeFolder"),
    });
    if (typeof selected === "string") await applyDirectory(selected);
    setMenuOpen(false);
  };

  const releaseHold = () => {
    holdingRef.current = false;
    setHolding(false);
  };

  const startHold = async (event: ReactPointerEvent<HTMLButtonElement>) => {
    if (holdingRef.current || event.button !== 0) return;
    holdingRef.current = true;
    setHolding(true);
    event.currentTarget.setPointerCapture(event.pointerId);
    const result = await commands.quickNoteStartRecording();
    if (result.status !== "ok") {
      releaseHold();
      return;
    }
    if (!holdingRef.current) await commands.quickNoteStopRecording();
  };

  const stopHold = async () => {
    if (!holdingRef.current) return;
    releaseHold();
    await commands.quickNoteStopRecording();
  };

  const phase = capturePhaseFromStatus(capture);
  const active = isCaptureActive(phase);
  const errorKey = captureErrorKey(notice);
  // The directory banner already explains this one.
  const captureError =
    directory?.problem && errorKey === directoryErrorKey(directory.problem)
      ? null
      : errorKey;
  const endReason = endReasonKey(notice?.end_reason);
  const time = formatQuickNoteDuration(
    phase === "recording" ? elapsedMs : captureElapsedMs(capture, Date.now()),
  );
  const captureLabel =
    phase === "recording"
      ? t("quickNotes.capture.recording", { time })
      : phase === "saving"
        ? t("quickNotes.capture.saving")
        : t("quickNotes.capture.preparing");
  const liveHint = hint
    ? t(hint)
    : active && capture?.limit_soon
      ? t("quickNotes.limitSoon")
      : null;

  const heldHere = holding || (phase === "saving" && capture?.mode === "ui");
  const stopBar = active && !heldHere && (
    <div className="qs-quick-live">
      <div className="qs-quick-live-row">
        <span className="qs-quick-live-label">{captureLabel}</span>
        <Button
          type="button"
          variant="primary"
          className="inline-flex items-center gap-1.5"
          disabled={phase === "saving"}
          onClick={() => void commands.quickNoteStopRecording()}
        >
          <Square size={13} aria-hidden="true" />
          {t("quickNotes.stopAndSave")}
        </Button>
      </div>
      {liveHint && (
        <p className="qs-quick-caption" role="status">
          {liveHint}
        </p>
      )}
    </div>
  );

  if (selectedId && detail) {
    return (
      <div className="qs-page qs-quick-notes">
        {stopBar}
        <QuickNoteDetail
          key={detail.summary.id}
          detail={detail}
          retrying={retrying}
          deleting={deleting}
          onBack={() => setSelectedId(null)}
          onRetry={async () => {
            setRetrying(true);
            const result = await commands.quickNoteRetryEntry(
              detail.summary.id,
            );
            setRetrying(false);
            if (result.status === "ok")
              toast.success(t("quickNotes.retryStarted"));
            else toast.error(result.error);
          }}
          onDelete={async () => {
            setDeleting(true);
            const result = await commands.quickNoteDeleteEntry(
              detail.summary.id,
            );
            setDeleting(false);
            if (result.status === "ok") {
              setSelectedId(null);
              void loadEntries();
            } else toast.error(result.error);
          }}
        />
      </div>
    );
  }

  return (
    <div className="qs-page qs-quick-notes" ref={pageRef}>
      <header className="qs-quick-heading">
        <div className="qs-quick-toolbar">
          <h1>{t("quickNotes.nav")}</h1>
          <div className="qs-quick-header-actions">
            <div className="qs-quick-menu" ref={menuRef}>
              <Button
                type="button"
                variant="secondary"
                size="sm"
                onClick={() => {
                  if (!menuOpen) void loadDirectory();
                  setMenuOpen((openMenu) => !openMenu);
                }}
              >
                <FolderOpen size={13} aria-hidden="true" />
                {t("quickNotes.saveLocation")}
              </Button>
              {menuOpen && directory && (
                <div className="qs-quick-menu-panel">
                  <p className="qs-quick-caption">
                    {t("quickNotes.currentPath")}
                  </p>
                  <p className="qs-quick-path">{directory.path}</p>
                  {directory.looks_like_sync_folder && (
                    <p className="qs-quick-alert" role="status">
                      {t("quickNotes.directorySyncHint")}
                    </p>
                  )}
                  {active && (
                    <p className="qs-quick-caption">
                      {t("quickNotes.directoryLocked")}
                    </p>
                  )}
                  <Button
                    type="button"
                    variant="secondary"
                    size="sm"
                    onClick={() => void openFolder()}
                  >
                    {t("quickNotes.openFolder")}
                  </Button>
                  <Button
                    type="button"
                    variant="secondary"
                    size="sm"
                    disabled={active}
                    onClick={() => void changeFolder()}
                  >
                    {t("quickNotes.changeFolder")}
                  </Button>
                  {!directory.is_default && (
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      disabled={active}
                      onClick={() => void applyDirectory("")}
                    >
                      {t("quickNotes.restoreDefault")}
                    </Button>
                  )}
                </div>
              )}
            </div>
          </div>
        </div>
        <div className="qs-quick-shortcut">
          <div className="qs-quick-header-actions">
            {holdKey && (
              <span className="qs-quick-key">
                {t("quickNotes.shortcutHold", { shortcut: holdKey })}
              </span>
            )}
            {toggleKey && (
              <span className="qs-quick-key">
                {t("quickNotes.shortcutToggle", { shortcut: toggleKey })}
              </span>
            )}
            {!holdKey && !toggleKey && (
              <p className="qs-quick-caption">
                {t("quickNotes.shortcutUnbound")}
              </p>
            )}
            <Button
              type="button"
              variant="ghost"
              size="sm"
              aria-expanded={shortcutOpen}
              onClick={() => setShortcutOpen((openShortcut) => !openShortcut)}
            >
              {t(
                shortcutOpen
                  ? "quickNotes.doneShortcut"
                  : "quickNotes.configureShortcut",
              )}
            </Button>
          </div>
          {shortcutOpen && (
            <div className="qs-quick-shortcut-panel">
              <QuickNoteShortcuts />
            </div>
          )}
        </div>
        {directory?.problem && (
          <div className="qs-quick-alert" role="alert">
            <p>
              {isForbiddenDirectory(directory.problem)
                ? t("quickNotes.directoryForbiddenStored", {
                    reason: t(directoryErrorKey(directory.problem)),
                  })
                : t(directoryErrorKey(directory.problem))}
            </p>
            <p className="qs-quick-path">{directory.path}</p>
          </div>
        )}
      </header>

      <div className="qs-quick-hold">
        {stopBar || (
          <button
            type="button"
            className="qs-quick-hold-button"
            data-active={active}
            onPointerDown={(event) => {
              event.preventDefault();
              void startHold(event);
            }}
            onPointerUp={() => void stopHold()}
            onPointerCancel={() => void stopHold()}
            onLostPointerCapture={() => void stopHold()}
          >
            {active ? captureLabel : t("quickNotes.holdToRecord")}
          </button>
        )}
        {holding && liveHint && (
          <p className="qs-quick-caption" role="status">
            {liveHint}
          </p>
        )}
        {!active && (
          <p className="qs-quick-caption">{t("quickNotes.holdHint")}</p>
        )}
        {notice?.phase === "saved" && (
          <p className="qs-quick-caption" role="status">
            {endReason
              ? t("quickNotes.overlay.savedAfter", { reason: t(endReason) })
              : t("quickNotes.capture.saved")}
          </p>
        )}
        {captureError && (
          <p className="qs-quick-alert" role="alert">
            {t(captureError, { path: notice?.recovery_path ?? "" })}
          </p>
        )}
        {notice?.phase === "empty_discarded" && (
          <p className="qs-quick-caption" role="status">
            {t("quickNotes.capture.empty")}
          </p>
        )}
      </div>

      {loadError && (
        <p className="qs-quick-alert" role="alert">
          {t("quickNotes.loadFailed")}
        </p>
      )}
      {entries.length === 0 ? (
        <p className="qs-empty">{t("quickNotes.emptyList")}</p>
      ) : (
        <div className="qs-quick-list">
          {entries.map((entry) => {
            const status = awaitsManualStart(entry)
              ? "saved"
              : listStatusKind(entry.status);
            const recorded = entry.created_at
              ? new Date(entry.created_at).toLocaleString(i18n.language)
              : "";
            return (
              <button
                type="button"
                key={entry.id}
                data-note-id={entry.id}
                className="qs-quick-row"
                onClick={() => setSelectedId(entry.id)}
              >
                <div>
                  <div className="qs-quick-row-title">
                    {entryTitle(entry, t("quickNotes.untitled"))}
                  </div>
                  <div className="qs-quick-row-meta">
                    <span>{recorded}</span>
                    <span>{formatQuickNoteDuration(entry.duration_ms)}</span>
                    {endReasonKey(entry.capture_end_reason) && (
                      <span>{t(endReasonKey(entry.capture_end_reason)!)}</span>
                    )}
                  </div>
                </div>
                {status && (
                  <span className="qs-quick-status" data-kind={status}>
                    {t(`quickNotes.status.${status}`)}
                  </span>
                )}
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
};
