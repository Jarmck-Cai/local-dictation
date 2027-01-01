import assert from "node:assert/strict";
import { historyRetrySuccessKey } from "./historyRetryToast";

assert.equal(
  historyRetrySuccessKey("cloud", false),
  "dictation.history.retryCloudSuccess",
);
assert.equal(
  historyRetrySuccessKey("cloud", true),
  "dictation.history.retryCloudSuccessCleanupFallback",
);
assert.equal(
  historyRetrySuccessKey("local", true),
  "dictation.history.retryLocalSuccess",
);

console.log("history retry toast: cloud cleanup fallback key passed");
