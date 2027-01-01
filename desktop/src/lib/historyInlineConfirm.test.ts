import assert from "node:assert/strict";
import {
  HISTORY_RETRY_CONFIRM_TIMEOUT_MS,
  historyRowLocked,
  idleHistoryInlineConfirm,
  reduceHistoryInlineConfirm,
} from "./historyInlineConfirm";

assert.equal(HISTORY_RETRY_CONFIRM_TIMEOUT_MS, 4000);

let state = idleHistoryInlineConfirm();
let step = reduceHistoryInlineConfirm(state, { type: "click" });
assert.equal(
  step.state.phase,
  "confirming",
  "first click asks for confirmation",
);
assert.equal(step.startRetry, false);

step = reduceHistoryInlineConfirm(step.state, { type: "click" });
assert.equal(
  step.state.phase,
  "running",
  "second click starts re-transcription",
);
assert.equal(step.startRetry, true);

step = reduceHistoryInlineConfirm(step.state, { type: "escape" });
assert.equal(
  step.state.phase,
  "running",
  "escape does not cancel an in-flight retry",
);
assert.equal(historyRowLocked(true), true);
assert.equal(historyRowLocked(false), false);

step = reduceHistoryInlineConfirm(step.state, { type: "finished" });
assert.equal(step.state.phase, "idle");

for (const cancel of [
  "timeout",
  "escape",
  "outside",
  "expand",
  "cancel",
] as const) {
  state = reduceHistoryInlineConfirm(idleHistoryInlineConfirm(), {
    type: "click",
  }).state;
  assert.equal(state.phase, "confirming");
  step = reduceHistoryInlineConfirm(state, { type: cancel });
  assert.equal(step.state.phase, "idle", `${cancel} clears the confirm state`);
  assert.equal(step.startRetry, false);
}

console.log(
  "history inline confirm: two-step click, escape, timeout, outside, expand, and row lock passed",
);
