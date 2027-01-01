export const HISTORY_RETRY_CONFIRM_TIMEOUT_MS = 4000;

export type HistoryInlineConfirmPhase = "idle" | "confirming" | "running";

export type HistoryInlineConfirmEvent =
  | { type: "click" }
  | { type: "cancel" }
  | { type: "timeout" }
  | { type: "escape" }
  | { type: "outside" }
  | { type: "expand" }
  | { type: "finished" };

export interface HistoryInlineConfirmState {
  phase: HistoryInlineConfirmPhase;
}

export const idleHistoryInlineConfirm = (): HistoryInlineConfirmState => ({
  phase: "idle",
});

export const reduceHistoryInlineConfirm = (
  state: HistoryInlineConfirmState,
  event: HistoryInlineConfirmEvent,
): { state: HistoryInlineConfirmState; startRetry: boolean } => {
  if (state.phase === "running") {
    if (event.type === "finished") {
      return { state: idleHistoryInlineConfirm(), startRetry: false };
    }
    return { state, startRetry: false };
  }

  if (event.type === "click") {
    if (state.phase === "idle") {
      return { state: { phase: "confirming" }, startRetry: false };
    }
    return { state: { phase: "running" }, startRetry: true };
  }

  if (
    state.phase === "confirming" &&
    (event.type === "cancel" ||
      event.type === "timeout" ||
      event.type === "escape" ||
      event.type === "outside" ||
      event.type === "expand")
  ) {
    return { state: idleHistoryInlineConfirm(), startRetry: false };
  }

  return { state, startRetry: false };
};

export const historyRowLocked = (retrying: boolean): boolean => retrying;
