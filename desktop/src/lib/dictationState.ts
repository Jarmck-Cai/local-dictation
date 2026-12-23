import type { CloudStatus, DictationTiming } from "./dictationApi";

export function pasteErrorCode(
  payload: unknown,
):
  | "clipboard_busy"
  | "clipboard_restore_failed"
  | "clipboard_copy_failed"
  | "input_requires_copy"
  | "input_target_unavailable"
  | "input_unconfirmed"
  | "keys_held"
  | "keyboard_unavailable"
  | "failed" {
  const code =
    typeof payload === "object" && payload !== null
      ? (payload as { code?: unknown }).code
      : undefined;
  if (
    code === "clipboard_busy" ||
    code === "clipboard_restore_failed" ||
    code === "clipboard_copy_failed" ||
    code === "input_requires_copy" ||
    code === "input_target_unavailable" ||
    code === "input_unconfirmed" ||
    code === "keys_held" ||
    code === "keyboard_unavailable"
  )
    return code;
  return "failed";
}

/** Prevent old snapshots from overwriting a live event, retry, or unmounted view. */
export class SnapshotGuard {
  private generation = 0;
  private disposed = false;

  begin(): number {
    return ++this.generation;
  }

  invalidate(): void {
    this.generation += 1;
  }

  isCurrent(ticket: number): boolean {
    return !this.disposed && ticket === this.generation;
  }

  isAlive(): boolean {
    return !this.disposed;
  }

  dispose(): void {
    this.disposed = true;
    this.invalidate();
  }
}

export function mergeTiming(
  previous: DictationTiming[],
  next: DictationTiming,
  limit = 100,
): DictationTiming[] {
  return [next, ...previous.filter((item) => item.id !== next.id)]
    .sort((left, right) => right.recorded_at_ms - left.recorded_at_ms)
    .slice(0, limit);
}

export function cloudState(
  status: CloudStatus,
  receivedAt: number,
  now: number,
): "manual" | "cooldown" | "nextRecording" | "active" {
  if (status.manual_paused) return "manual";
  if (status.cooldown_remaining_ms > 0) {
    return now - receivedAt < status.cooldown_remaining_ms
      ? "cooldown"
      : "nextRecording";
  }
  // A fresh snapshot after expiry has no remaining milliseconds, but failures
  // still mark the half-open state until a normal recording retries the cloud.
  if (status.consecutive_failures >= 3) return "nextRecording";
  return "active";
}

export function distinctCleanupReason(timing: DictationTiming): string | null {
  const reason = timing.cleanup_reason?.trim();
  return reason && reason !== timing.outcome ? reason : null;
}

const CLEANUP_FALLBACK_OUTCOMES = new Set([
  "cloud_paused",
  "cloud_cooldown",
  "cloud_paused_during_cleanup",
  "cleanup_timeout",
  "cleanup_request_failed",
  "cleanup_http_error",
  "cleanup_redirect_rejected",
  "cleanup_not_configured",
  "cleanup_rejected",
  "cleanup_failed",
]);

export function cleanupFallbackReason(
  timing: DictationTiming | null | undefined,
): string | null {
  if (!timing) return null;
  const reason = distinctCleanupReason(timing) ?? timing.outcome;
  if (
    CLEANUP_FALLBACK_OUTCOMES.has(timing.outcome) ||
    CLEANUP_FALLBACK_OUTCOMES.has(reason) ||
    reason.startsWith("cleanup_")
  ) {
    return reason;
  }
  return null;
}
