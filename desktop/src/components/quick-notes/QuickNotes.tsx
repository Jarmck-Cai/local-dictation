import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { FolderOpen } from "lucide-react";
import {
  useCallback,
  useEffect,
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
import { useSettings } from "@/hooks/useSettings";
import {
  captureErrorKey,
  capturePhaseFromStatus,
  entryTitle,
  formatQuickNoteDuration,
  listStatusKind,
  QUICK_NOTE_CAPTURE_EVENT,
  QUICK_NOTE_UPDATED_EVENT,
  type QuickNoteUpdatedPayload,
} from "@/lib/quickNotes";
import { ShortcutInput } from "../settings/ShortcutInput";
import { Button } from "../ui/Button";
import { QuickNoteDetail } from "./QuickNoteDetail";
import "./quickNotes.css";

export const QuickNotes = ({
  onOpenSettings,
}: {
  onOpenSettings?: () => void;
}) => {
  const { t, i18n } = useTranslation();
  const { settings } = useSettings();
  const [directory, setDirectory] = useState<QuickNoteDirectoryInfo | null>(
    null,
  );
  const [entries, setEntries] = useState<QuickNoteEntrySummary[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [detail, setDetail] = useState<QuickNoteEntryDetail | null>(null);
  const [menuOpen, setMenuOpen] = useState(false);
  const [shortcutOpen, setShortcutOpen] = useState(false);
  const [capture, setCapture] = useState<QuickNoteCaptureStatus | null>(null);
  const [elapsedMs, setElapsedMs] = useState(0);
  const [saving, setSaving] = useState(false);
  const [retrying, setRetrying] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [loadError, setLoadError] = useState(false);
  const holdingRef = useRef(false);
  const recordingStartedAt = useRef<number | null>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const selectedIdRef = useRef<string | null>(null);
  selectedIdRef.current = selectedId;

  const binding = settings?.bindings?.quick_note?.current_binding?.trim() ?? "";

  const loadDirectory = useCallback(async () => {
    const result = await commands.quickNoteGetDirectoryInfo();
    if (result.status === "ok") setDirectory(result.data);
  }, []);

  const loadEntries = useCallback(async () => {
    const result = await commands.quickNoteListEntries();
    if (result.status === "ok") {
      setEntries(result.data);
      setLoadError(false);
    } else {
      setLoadError(true);
    }
  }, []);

  const loadDetail = useCallback(
    async (noteId: string) => {
      const result = await commands.quickNoteGetEntryDetail(noteId);
      if (result.status === "ok") setDetail(result.data);
      else toast.error(t("quickNotes.detailFailed"));
    },
    [t],
  );

  useEffect(() => {
    void loadDirectory();
    void loadEntries();
  }, [loadDirectory, loadEntries]);

  useEffect(() => {
    if (!selectedId) {
      setDetail(null);
      return;
    }
    void loadDetail(selectedId);
  }, [selectedId, loadDetail]);

  useEffect(() => {
    let disposed = false;
    const unlisteners: UnlistenFn[] = [];
    const register = async () => {
      const stopCapture = await listen<QuickNoteCaptureStatus>(
        QUICK_NOTE_CAPTURE_EVENT,
        ({ payload }) => {
          setCapture(payload);
          if (payload.phase === "recording") {
            recordingStartedAt.current = Date.now();
            setElapsedMs(payload.duration_ms ?? 0);
            setSaving(false);
          } else if (payload.phase === "preparing") {
            setSaving(false);
          } else if (payload.phase === "saved") {
            setSaving(false);
            recordingStartedAt.current = null;
            void loadEntries();
            if (payload.note_id) setSelectedId(payload.note_id);
          } else {
            setSaving(false);
            recordingStartedAt.current = null;
          }
        },
      );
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
        stopCapture();
        stopUpdated();
      } else {
        unlisteners.push(stopCapture, stopUpdated);
      }
    };
    void register();
    return () => {
      disposed = true;
      unlisteners.forEach((stop) => stop());
    };
  }, [loadDetail, loadEntries]);

  useEffect(() => {
    if (capturePhaseFromStatus(capture) !== "recording") return;
    const timer = window.setInterval(() => {
      const started = recordingStartedAt.current;
      if (started) setElapsedMs(Date.now() - started);
    }, 250);
    return () => window.clearInterval(timer);
  }, [capture]);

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
      toast.error(result.error);
      return;
    }
    setDirectory(result.data);
    toast.success(t("quickNotes.directoryUpdated"));
    toast.info(t("quickNotes.directoryFutureOnly"));
    if (result.data.looks_like_sync_folder) {
      toast.info(t("quickNotes.directorySyncHint"));
    }
    void loadEntries();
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

  const startHold = async (event: ReactPointerEvent<HTMLButtonElement>) => {
    if (holdingRef.current) return;
    holdingRef.current = true;
    event.currentTarget.setPointerCapture(event.pointerId);
    const result = await commands.quickNoteStartRecording();
    if (result.status !== "ok") {
      holdingRef.current = false;
      return;
    }
    if (!holdingRef.current) {
      setSaving(true);
      await commands.quickNoteStopRecording();
    }
  };

  const stopHold = async () => {
    if (!holdingRef.current) return;
    holdingRef.current = false;
    setSaving(true);
    await commands.quickNoteStopRecording();
  };

  const phase = capturePhaseFromStatus(capture);
  const captureError = captureErrorKey(capture);
  const recording = phase === "recording";
  const preparing = phase === "preparing";

  if (selectedId && detail) {
    return (
      <div className="qs-page qs-quick-notes">
        <QuickNoteDetail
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
    <div className="qs-page qs-quick-notes">
      <header className="qs-quick-heading">
        <div className="qs-quick-toolbar">
          <h1>{t("quickNotes.nav")}</h1>
          <div className="qs-quick-header-actions">
            <div className="qs-quick-menu" ref={menuRef}>
              <Button
                type="button"
                variant="secondary"
                size="sm"
                onClick={() => setMenuOpen((openMenu) => !openMenu)}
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
                  {(!directory.exists || !directory.writable) && (
                    <p className="qs-quick-alert" role="status">
                      {t("quickNotes.directoryUnavailable")}
                    </p>
                  )}
                  {directory.looks_like_sync_folder && (
                    <p className="qs-quick-caption">
                      {t("quickNotes.directorySyncHint")}
                    </p>
                  )}
                  <Button
                    type="button"
                    variant="secondary"
                    size="sm"
                    onClick={() => void commands.quickNoteOpenRootFolder()}
                  >
                    {t("quickNotes.openFolder")}
                  </Button>
                  <Button
                    type="button"
                    variant="secondary"
                    size="sm"
                    onClick={() => void changeFolder()}
                  >
                    {t("quickNotes.changeFolder")}
                  </Button>
                  {!directory.is_default && (
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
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
          <p className="qs-quick-caption">
            {binding
              ? t("quickNotes.shortcutBound", { shortcut: binding })
              : t("quickNotes.shortcutUnbound")}
          </p>
          <div className="qs-quick-header-actions">
            <Button
              type="button"
              variant="secondary"
              size="sm"
              onClick={() => setShortcutOpen((openShortcut) => !openShortcut)}
            >
              {t("quickNotes.configureShortcut")}
            </Button>
            {onOpenSettings && (
              <Button
                type="button"
                variant="ghost"
                size="sm"
                onClick={onOpenSettings}
              >
                {t("quickNotes.openShortcutSettings")}
              </Button>
            )}
          </div>
          {shortcutOpen && (
            <ShortcutInput shortcutId="quick_note" descriptionMode="inline" />
          )}
        </div>
      </header>

      <div className="qs-quick-hold">
        <button
          type="button"
          className="qs-quick-hold-button"
          data-active={recording || preparing}
          disabled={phase === "busy"}
          onPointerDown={(event) => {
            event.preventDefault();
            void startHold(event);
          }}
          onPointerUp={() => void stopHold()}
          onPointerCancel={() => void stopHold()}
          onLostPointerCapture={() => void stopHold()}
        >
          {recording
            ? t("quickNotes.capture.recording", {
                time: formatQuickNoteDuration(elapsedMs),
              })
            : preparing
              ? t("quickNotes.capture.preparing")
              : saving
                ? t("quickNotes.capture.saving")
                : t("quickNotes.holdToRecord")}
        </button>
        <p className="qs-quick-caption">{t("quickNotes.holdHint")}</p>
        {phase === "saved" && (
          <p className="qs-quick-caption" role="status">
            {t("quickNotes.capture.saved")}
          </p>
        )}
        {captureError && (
          <p className="qs-quick-alert" role="alert">
            {t(captureError, { path: capture?.recovery_path ?? "" })}
          </p>
        )}
        {phase === "empty_discarded" && (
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
            const status = listStatusKind(entry.status);
            const recorded = entry.created_at
              ? new Date(entry.created_at).toLocaleString(i18n.language)
              : "";
            return (
              <button
                type="button"
                key={entry.id}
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
