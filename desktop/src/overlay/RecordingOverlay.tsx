import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import React, { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import "./RecordingOverlay.css";
import { commands, events } from "@/bindings";
import type {
  QuickNoteCaptureStatus,
  StreamPhase,
  StreamPhaseEvent,
  StreamTextEvent,
  StreamWorkKind,
} from "@/bindings";
import {
  CAPTURE_HINT_MS,
  captureElapsedMs,
  captureHintKey,
  endReasonKey,
  formatQuickNoteDuration,
  isCaptureActive,
  isNewerCaptureStatus,
  overlayAutoHideMs,
  overlayLabelKey,
  overlayVisibleForPhase,
  QUICK_NOTE_CAPTURE_EVENT,
} from "@/lib/quickNotes";
import i18n, { syncLanguageFromSettings } from "@/i18n";
import { useQuickNoteProgress } from "./useQuickNoteProgress";
import { getLanguageDirection } from "@/lib/utils/rtl";
import { pasteErrorCode } from "@/lib/dictationState";
import {
  CONFIRMED_COPY_TIMEOUT_MS,
  OverlayCopyController,
  type OverlayCopyState,
} from "./overlayCopyController";

type OverlayState =
  | "recording"
  | "streaming"
  | "transcribing"
  | "processing"
  | "error";

interface OverlayUpdate {
  state: OverlayState;
  failures: number;
  failure_generation: number;
  capture_generation: number;
  capture_ready: boolean;
  paste_error_code?: string;
  clipboard_copied?: boolean;
}

// Number of reactive bars in the waveform (the simple, smoothed style shared by
// every overlay form). Mic levels arrive as 16 FFT buckets; we take the first N.
const WAVE_BARS = 9;

const RecordingOverlay: React.FC = () => {
  const { t } = useTranslation();
  const [isVisible, setIsVisible] = useState(false);
  const [state, setState] = useState<OverlayState>("recording");
  const [failures, setFailures] = useState(0);
  const [pasteFailureCode, setPasteFailureCode] =
    useState<ReturnType<typeof pasteErrorCode>>("failed");
  const [copyState, setCopyState] = useState<OverlayCopyState>("idle");
  const [clipboardCopied, setClipboardCopied] = useState(false);
  const [countdownGeneration, setCountdownGeneration] = useState<number | null>(
    null,
  );
  const [copyController] = useState(
    () =>
      new OverlayCopyController({
        copy: () => invoke<void>("copy_latest_result"),
        dismiss: (failureGeneration) =>
          invoke<void>("dismiss_overlay_error", { failureGeneration }),
        onCopyState: setCopyState,
        onCountdown: setCountdownGeneration,
      }),
  );
  // `Stream::play()` returning does not mean hardware callbacks are flowing.
  // Stay visually in an arming state until the backend processes the first
  // actual microphone sample chunk.
  const [captureReady, setCaptureReady] = useState(false);
  const [levels, setLevels] = useState<number[]>(Array(WAVE_BARS).fill(0));
  const [streamText, setStreamText] = useState<StreamTextEvent>({
    committed: "",
    tentative: "",
  });
  const [phase, setPhase] = useState<StreamPhase>("listening");
  const [workKind, setWorkKind] = useState<StreamWorkKind>("transcribing");
  const [elapsed, setElapsed] = useState(0);
  // Bumped on each new streaming session so the Live card remounts fresh (replays
  // the pop-in, and never animates in from the previous panel's open size).
  const [session, setSession] = useState(0);
  // Overlay placement (top vs bottom of the screen). The Live panel grows downward
  // from a top overlay (oldest line under the pill) and upward from a bottom one.
  const [position, setPosition] = useState<"top" | "bottom">("bottom");
  // True once live text overflows the cap. A top overlay fades its top edge only
  // while overflowing, so the resting first line stays crisp flush under the pill.
  const [overflowing, setOverflowing] = useState(false);
  const [quickNote, setQuickNote] = useState<QuickNoteCaptureStatus | null>(
    null,
  );
  const [quickNoteNow, setQuickNoteNow] = useState(() => Date.now());
  const [quickNoteHint, setQuickNoteHint] = useState<string | null>(null);
  const quickNoteProgress = useQuickNoteProgress(quickNote?.note_id);
  const quickNoteVisibleRef = useRef(false);
  const quickNoteLatest = useRef<QuickNoteCaptureStatus | null>(null);
  const quickNoteHideTimer = useRef<number>();
  const quickNoteHintTimer = useRef<number>();

  const smoothedLevelsRef = useRef<number[]>(Array(16).fill(0));
  const captureGenerationRef = useRef(0);
  // Live-text scroll-back: the text region "sticks" to the newest line while the
  // user is at the bottom; if they scroll up to read history, auto-follow pauses
  // until they scroll back down.
  const capRef = useRef<HTMLDivElement>(null);
  const pinnedRef = useRef(true);
  const direction = getLanguageDirection(i18n.language);

  useEffect(() => {
    let disposed = false;
    let cleanup: (() => void) | undefined;
    const setupEventListeners = async () => {
      const unlistenUpdate = await listen<OverlayUpdate>(
        "overlay-update",
        async (event) => {
          if (disposed) return;
          const update = event.payload;
          // Invalidate old copy promises/timers synchronously, before rendering
          // or async settings reads can observe a newer card or capture.
          copyController.show(update);
          quickNoteVisibleRef.current = false;
          setQuickNote(null);
          // Apply visibility before any async settings reads. A late read must not
          // replace a newer error or bring back an already dismissed indicator.
          setState(update.state);
          setFailures(update.failures);
          setClipboardCopied(
            update.failures === 1 && update.clipboard_copied === true,
          );
          setPasteFailureCode(
            pasteErrorCode({
              code:
                (update.failures & 1) !== 0
                  ? update.paste_error_code
                  : undefined,
            }),
          );
          setIsVisible(true);
          // An error only covers the active capture. Restoring it must retain
          // readiness, elapsed time and live text; reset only for a new capture.
          if (captureGenerationRef.current !== update.capture_generation) {
            captureGenerationRef.current = update.capture_generation;
            setPhase("listening");
            setWorkKind("transcribing");
            setElapsed(0);
            setSession((s) => s + 1);
            smoothedLevelsRef.current = Array(16).fill(0);
            setLevels(Array(WAVE_BARS).fill(0));
            setStreamText({ committed: "", tentative: "" });
          }
          setCaptureReady(update.capture_ready);

          await syncLanguageFromSettings();
          // The Live panel flows downward from a top overlay and upward from a
          // bottom one; read the placement so the layout can flip to match.
          try {
            const settings = await commands.getAppSettings();
            if (settings.status === "ok") {
              setPosition(
                settings.data.overlay_position === "top" ? "top" : "bottom",
              );
            }
          } catch {
            // Keep the previous/default placement if settings can't be read.
          }
        },
      );

      const unlistenHide = await listen("hide-overlay", () => {
        if (disposed) return;
        if (quickNoteVisibleRef.current) return;
        copyController.hide();
        setIsVisible(false);
        setPasteFailureCode("failed");
        setCaptureReady(false);
      });

      const unlistenLevel = await listen<number[]>("mic-level", (event) => {
        const newLevels = event.payload as number[];
        // Exponential smoothing across the 16 buckets, then take the first N
        // bars for the shared waveform.
        const smoothed = smoothedLevelsRef.current.map((prev, i) => {
          const target = newLevels[i] || 0;
          return prev * 0.7 + target * 0.3;
        });
        smoothedLevelsRef.current = smoothed;
        setLevels(smoothed.slice(0, WAVE_BARS));
      });

      const unlistenStream = await events.streamTextEvent.listen((event) => {
        setStreamText(event.payload);
      });

      const unlistenPhase = await events.streamPhaseEvent.listen((event) => {
        const payload: StreamPhaseEvent = event.payload;
        setPhase(payload.phase);
        if (payload.kind) setWorkKind(payload.kind);
      });

      const unlistenShortcutCopy = await listen<boolean>(
        "dictation-copy-result",
        (event) => {
          if (disposed || event.payload !== true) return;
          void copyController.handleShortcutRecovery();
        },
      );

      const showQuickNote = (payload: QuickNoteCaptureStatus) => {
        if (disposed) return;
        if (!isNewerCaptureStatus(quickNoteLatest.current, payload)) return;
        quickNoteLatest.current = payload;
        window.clearTimeout(quickNoteHideTimer.current);
        const hint = captureHintKey(payload.hint);
        if (hint || payload.phase !== "recording") {
          window.clearTimeout(quickNoteHintTimer.current);
          setQuickNoteHint(hint);
          if (hint) {
            quickNoteHintTimer.current = window.setTimeout(
              () => setQuickNoteHint(null),
              CAPTURE_HINT_MS,
            );
          }
        }
        if (!overlayVisibleForPhase(payload.phase)) {
          quickNoteVisibleRef.current = false;
          setQuickNote(null);
          setIsVisible(false);
          return;
        }
        setQuickNoteNow(Date.now());
        quickNoteVisibleRef.current = true;
        setQuickNote(payload);
        setIsVisible(true);
        if (!hint) void syncLanguageFromSettings();
        const hideAfter = overlayAutoHideMs(payload.phase, payload.end_reason);
        if (hideAfter !== null) {
          quickNoteHideTimer.current = window.setTimeout(() => {
            quickNoteVisibleRef.current = false;
            setQuickNote(null);
            setIsVisible(false);
          }, hideAfter);
        }
      };

      const unlistenQuickNote = await listen<QuickNoteCaptureStatus>(
        QUICK_NOTE_CAPTURE_EVENT,
        (event) => showQuickNote(event.payload),
      );
      void commands
        .quickNoteGetCaptureStatus()
        .then((result) => {
          if (result.status === "ok" && isCaptureActive(result.data.phase))
            showQuickNote(result.data);
        })
        .catch(console.error);

      const unlistenShortcutPaste = await listen<{ outcome?: string }>(
        "dictation-manual-paste",
        (event) => {
          if (disposed) return;
          const outcome = event.payload?.outcome;
          if (outcome === "read_observed" || outcome === "input_sent") {
            void copyController.handleShortcutRecovery();
          }
        },
      );

      return () => {
        unlistenUpdate();
        unlistenHide();
        unlistenLevel();
        unlistenStream();
        unlistenPhase();
        unlistenShortcutCopy();
        unlistenShortcutPaste();
        unlistenQuickNote();
      };
    };

    void setupEventListeners().then((stop) => {
      if (disposed) stop();
      else cleanup = stop;
    });
    return () => {
      disposed = true;
      window.clearTimeout(quickNoteHideTimer.current);
      window.clearTimeout(quickNoteHintTimer.current);
      copyController.hide();
      cleanup?.();
    };
  }, [copyController]);

  useEffect(() => {
    if (quickNote?.phase !== "recording") return;
    const id = window.setInterval(() => setQuickNoteNow(Date.now()), 250);
    return () => window.clearInterval(id);
  }, [quickNote?.phase]);

  // Elapsed capture timer starts only once microphone samples are flowing.
  useEffect(() => {
    if (state !== "streaming" || !isVisible || !captureReady) return;
    const id = setInterval(() => setElapsed((e) => e + 1), 1000);
    return () => clearInterval(id);
  }, [state, isVisible, captureReady]);

  // Stick to the bottom as text streams in — but only while pinned, so a user who
  // has scrolled up to read history isn't yanked back down by the next chunk.
  useLayoutEffect(() => {
    const el = capRef.current;
    if (!el) return;
    // Fade the top edge only once text actually overflows the cap.
    setOverflowing(el.scrollHeight > el.clientHeight + 1);
    if (pinnedRef.current) el.scrollTop = el.scrollHeight;
  }, [streamText]);

  // Each fresh streaming session starts pinned to the bottom, fade cleared.
  useEffect(() => {
    pinnedRef.current = true;
    setOverflowing(false);
  }, [session]);

  if (!isVisible) return null;

  if (quickNote && overlayVisibleForPhase(quickNote.phase)) {
    const time = formatQuickNoteDuration(
      captureElapsedMs(quickNote, quickNoteNow),
    );
    const reasonKey = endReasonKey(quickNote.end_reason);
    const label = t(
      overlayLabelKey(quickNote, quickNoteHint, quickNoteProgress),
      {
        time,
        reason: reasonKey ? t(reasonKey) : "",
      },
    );
    const working = quickNote.phase !== "recording";
    const live = isCaptureActive(quickNote.phase);
    return (
      <div
        dir={direction}
        className={`ov-stage ${position} ov-fade ${isVisible ? "show" : ""}`}
      >
        <div
          className={`scard compact quick-note ${working ? "cworking" : ""} ${live ? "live" : ""} ${reasonKey && quickNote.phase === "saved" ? "wide" : ""}`}
        >
          <div className="sbase">
            <div className="sbase-l">
              <span
                className={`sdot ${quickNote.phase === "recording" ? "ready" : "arming"}`}
              />
            </div>
            <span
              className="swork-label"
              title={quickNoteHint ? t(quickNoteHint) : undefined}
            >
              {label}
            </span>
            <div className="sbase-r">
              {live && (
                <button
                  type="button"
                  className="quick-note-stop"
                  disabled={quickNote.phase === "saving"}
                  onClick={() => void commands.quickNoteStopRecording()}
                >
                  <svg viewBox="0 0 10 10" aria-hidden="true">
                    <rect width="10" height="10" rx="2" fill="currentColor" />
                  </svg>
                  {t("quickNotes.overlay.stop")}
                </button>
              )}
            </div>
          </div>
        </div>
      </div>
    );
  }

  if (failures !== 0) {
    const blockedBeforeInput =
      pasteFailureCode === "keys_held" ||
      pasteFailureCode === "keyboard_unavailable" ||
      pasteFailureCode === "clipboard_busy" ||
      pasteFailureCode === "input_requires_copy" ||
      pasteFailureCode === "input_target_unavailable";
    const copiedMessage = blockedBeforeInput
      ? "blockedAndCopied"
      : "uncertainAndCopied";
    return (
      <div dir={direction} className={`ov-stage ${position} ov-fade show`}>
        <div className="scard error">
          <div className="error-message" role="alert">
            {(failures & 1) !== 0 && (
              <div>
                <strong>
                  {t(
                    clipboardCopied
                      ? `dictation.autoPaste.${copiedMessage}.title`
                      : pasteFailureCode === "failed"
                        ? "errors.pasteFailedTitle"
                        : `dictation.autoPaste.${pasteFailureCode}.title`,
                  )}
                </strong>
                <p className={clipboardCopied ? undefined : "error-detail"}>
                  {t(
                    clipboardCopied
                      ? `dictation.autoPaste.${copiedMessage}.description`
                      : pasteFailureCode === "failed"
                        ? "errors.pasteFailed"
                        : `dictation.autoPaste.${pasteFailureCode}.description`,
                  )}
                </p>
              </div>
            )}
            {(failures & 2) !== 0 && <p>{t("dictation.muteFailed")}</p>}
            {(failures & 4) !== 0 && <p>{t("dictation.meetingCaptureBusy")}</p>}
          </div>
          <div>
            <div className="error-actions">
              {(failures & 3) !== 0 && (
                <button
                  type="button"
                  className="error-copy"
                  disabled={copyState === "copying"}
                  aria-busy={copyState === "copying"}
                  onClick={() => void copyController.copy()}
                >
                  {t(
                    copyState === "copied"
                      ? "dictation.history.copied"
                      : "dictation.history.copyFinal",
                  )}
                </button>
              )}
              <button
                type="button"
                onClick={() => void copyController.dismiss()}
              >
                {t("common.close")}
              </button>
            </div>
            <div role="status">
              {copyState === "failed" && (
                <p className="error-copy-failure">
                  {t("dictation.history.copyLatestFailed")}
                </p>
              )}
            </div>
          </div>
          {countdownGeneration !== null && (
            <div className="error-countdown" aria-hidden="true">
              <div
                key={countdownGeneration}
                style={{ animationDuration: `${CONFIRMED_COPY_TIMEOUT_MS}ms` }}
              />
            </div>
          )}
        </div>
      </div>
    );
  }

  // Re-pin when the user is within ~a line of the bottom; unpin otherwise.
  const handleStreamScroll = () => {
    const el = capRef.current;
    if (!el) return;
    pinnedRef.current = el.scrollHeight - el.scrollTop - el.clientHeight <= 16;
  };

  const fmtTime = (s: number) =>
    `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;

  // ---- Shared building blocks (one visual language for every overlay form) ----
  const waveform = (
    <div className={`swave ${captureReady ? "ready" : "arming"}`}>
      {levels.map((v, i) => (
        <i
          key={i}
          style={{
            height: `${Math.max(3, Math.min(18, 3 + Math.pow(v, 0.7) * 15))}px`,
          }}
        />
      ))}
    </div>
  );

  const cancelBtn = (
    <button
      className="sx"
      aria-label={t("dictation.status.cancel")}
      onClick={() => commands.cancelOperation()}
    >
      <svg viewBox="0 0 16 16" aria-hidden="true">
        <path
          d="M4 4 L12 12 M12 4 L4 12"
          stroke="currentColor"
          strokeWidth="1.6"
          strokeLinecap="round"
        />
      </svg>
    </button>
  );

  // dot (left) | waveform (center) | timer + cancel (right) — same structure for
  // pill & panel, so the Live morph is a pure width change.
  const listeningRow = (showTimer: boolean, showCancel: boolean) => (
    <div className="sbase">
      <div className="sbase-l">
        <span className={`sdot ${captureReady ? "ready" : "arming"}`} />
      </div>
      {waveform}
      <div className="sbase-r">
        {showTimer && <span className="stimer">{fmtTime(elapsed)}</span>}
        {showCancel && cancelBtn}
      </div>
    </div>
  );

  // spinner (left) | label (center) | cancel (right) — same 3-zone grid as the
  // listening row, so the label is centered.
  const workingRow = (label: string, showCancel: boolean) => (
    <div className="sbase">
      <div className="sbase-l">
        <span className="sspinner" />
      </div>
      <span className="swork-label">{label}</span>
      <div className="sbase-r">{showCancel && cancelBtn}</div>
    </div>
  );

  // ---- Live overlay: a pill that sculpts open into a panel ----
  if (state === "streaming") {
    const hasText =
      streamText.committed.length > 0 || streamText.tentative.length > 0;
    const working = phase === "working";
    // Keep the panel open whenever there's text — even while finalizing — so the
    // transcript stays put under a working spinner instead of collapsing and
    // squishing the text mid-stream. Only fall back to the small working pill
    // when there was no text to preserve.
    const open = hasText;
    const collapsed = working && !hasText;

    return (
      <div dir={direction} className={`ov-stage ${position}`}>
        <div
          key={session}
          className={`scard ${open ? "open" : ""} ${collapsed ? "working" : ""} ${
            isVisible ? "" : "leaving"
          }`}
        >
          <div className="stext">
            <div className="stext-clip">
              <div
                className={`stext-cap ${overflowing ? "overflowing" : ""}`}
                ref={capRef}
                onScroll={handleStreamScroll}
              >
                <p>
                  <span className="committed">
                    {streamText.committed ? streamText.committed + " " : ""}
                  </span>
                  <span className="tentative">{streamText.tentative}</span>
                  {/* Drop the blinking caret once finalizing — it's no longer
                      capturing, and a static spinner conveys the work. */}
                  {!working && <span className="scaret" />}
                </p>
              </div>
            </div>
          </div>
          {working
            ? workingRow(
                workKind === "polishing"
                  ? t("overlay.processing")
                  : t("overlay.transcribing"),
                true,
              )
            : listeningRow(open, true)}
        </div>
      </div>
    );
  }

  // ---- Minimal overlay: exactly one row at a time — waveform (recording), or a
  // spinner + label (transcribing / processing). Never both. The pill animates its
  // width between them; the cancel button is in both rows so it stays put.
  const working = state === "transcribing" || state === "processing";
  const workLabel =
    state === "processing"
      ? t("overlay.processing")
      : t("overlay.transcribing");

  return (
    <div
      dir={direction}
      className={`ov-stage ${position} ov-fade ${isVisible ? "show" : ""}`}
    >
      <div
        className={`scard compact ${working && isVisible ? "cworking" : ""}`}
      >
        {working ? workingRow(workLabel, true) : listeningRow(false, true)}
      </div>
    </div>
  );
};

export default RecordingOverlay;
