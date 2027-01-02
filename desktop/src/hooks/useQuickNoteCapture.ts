import { listen } from "@tauri-apps/api/event";
import { useEffect, useRef, useState } from "react";
import { commands, type QuickNoteCaptureStatus } from "@/bindings";
import {
  CAPTURE_HINT_MS,
  captureElapsedMs,
  captureHintKey,
  isCaptureActive,
  isNewerCaptureStatus,
  QUICK_NOTE_CAPTURE_EVENT,
} from "@/lib/quickNotes";

/**
 * Follows backend capture state. A capture already running when the
 * component mounts is restored; finished ones are not replayed.
 */
export function useQuickNoteCapture(
  onStatus?: (status: QuickNoteCaptureStatus) => void,
) {
  const [status, setStatus] = useState<QuickNoteCaptureStatus | null>(null);
  const [hint, setHint] = useState<string | null>(null);
  const [now, setNow] = useState(() => Date.now());
  const latest = useRef<QuickNoteCaptureStatus | null>(null);
  const callback = useRef(onStatus);
  callback.current = onStatus;

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    let hintTimer: number | undefined;
    const accept = (next: QuickNoteCaptureStatus) => {
      if (disposed || !isNewerCaptureStatus(latest.current, next)) return;
      latest.current = next;
      setStatus(next);
      setNow(Date.now());
      const hintKey = captureHintKey(next.hint);
      if (hintKey || !isCaptureActive(next.phase)) {
        window.clearTimeout(hintTimer);
        setHint(hintKey);
        if (hintKey) {
          hintTimer = window.setTimeout(() => setHint(null), CAPTURE_HINT_MS);
        }
      }
      callback.current?.(next);
    };
    void (async () => {
      const stop = await listen<QuickNoteCaptureStatus>(
        QUICK_NOTE_CAPTURE_EVENT,
        ({ payload }) => accept(payload),
      );
      if (disposed) {
        stop();
        return;
      }
      unlisten = stop;
      const result = await commands.quickNoteGetCaptureStatus();
      if (result.status === "ok" && isCaptureActive(result.data.phase)) {
        accept(result.data);
      }
    })().catch(console.error);
    return () => {
      disposed = true;
      unlisten?.();
      window.clearTimeout(hintTimer);
    };
  }, []);

  const recording = status?.phase === "recording";
  useEffect(() => {
    if (!recording) return;
    const timer = window.setInterval(() => setNow(Date.now()), 250);
    return () => window.clearInterval(timer);
  }, [recording]);

  return { status, hint, elapsedMs: captureElapsedMs(status, now) };
}
