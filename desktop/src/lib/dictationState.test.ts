import assert from "node:assert/strict";
import {
  SnapshotGuard,
  mergeTiming,
  cloudState,
  cleanupFallbackReason,
  distinctCleanupReason,
  pasteErrorCode,
} from "./dictationState";
import type { DictationTiming } from "./dictationApi";

for (const code of [
  "clipboard_copy_failed",
  "input_requires_copy",
  "input_target_unavailable",
]) {
  assert.equal(
    pasteErrorCode({ code }),
    code,
    "remote input states reach their dedicated recovery message",
  );
}

assert.equal(
  pasteErrorCode({ code: "keys_held", detail: "private synthetic key detail" }),
  "keys_held",
  "a keyboard release rejection must reach the dedicated recovery message",
);
assert.equal(
  pasteErrorCode({ code: "keyboard_unavailable" }),
  "keyboard_unavailable",
  "unavailable key state must not be presented as a held key or generic failure",
);

assert.equal(pasteErrorCode({ code: "clipboard_busy" }), "clipboard_busy");
assert.equal(
  pasteErrorCode({ code: "clipboard_restore_failed" }),
  "clipboard_restore_failed",
);
assert.equal(
  pasteErrorCode({ code: "input_unconfirmed" }),
  "input_unconfirmed",
);
for (const payload of [
  undefined,
  null,
  {},
  "arbitrary text",
  { code: "arbitrary text" },
  { code: "__proto__" },
  { code: "keys_held: private synthetic key detail" },
  { code: "keyboard_unavailable: private synthetic diagnostic" },
  { code: "KEYS_HELD" },
  { code: "failed" },
]) {
  assert.equal(
    pasteErrorCode(payload),
    "failed",
    "old or unknown error payloads use the generic safe fallback",
  );
}

const requests = new SnapshotGuard();
const first = requests.begin();
const retry = requests.begin();
assert.equal(
  requests.isCurrent(first),
  false,
  "a retry supersedes its old snapshot",
);
assert.equal(requests.isCurrent(retry), true);
requests.invalidate();
assert.equal(
  requests.isCurrent(retry),
  false,
  "live events supersede in-flight snapshots",
);
const final = requests.begin();
requests.dispose();
assert.equal(
  requests.isCurrent(final),
  false,
  "unmounted consumers cannot accept responses",
);
assert.equal(requests.isAlive(), false);

const timing = (
  id: string,
  timestamp: number,
  paste: number | null,
): DictationTiming => ({
  id,
  recorded_at_ms: timestamp,
  history_id: 1,
  asr_ms: 300,
  cleanup_ms: 1200,
  paste_ms: paste,
  total_ms: 1600,
  cleanup_budget_ms: 3000,
  mode: "claude",
  outcome: "ready",
});
const progress = timing("same", 100, null);
const complete = timing("same", 100, 30);
const merged = mergeTiming([timing("new", 200, 20), progress], complete);
assert.deepEqual(
  merged.map((item) => item.id),
  ["new", "same"],
);
assert.equal(
  merged[1].paste_ms,
  30,
  "a completion replaces its in-progress measurement",
);
assert.equal(mergeTiming([complete], timing("old", 1, 5), 1)[0].id, "same");

assert.equal(
  cloudState(
    {
      manual_paused: true,
      cooldown_remaining_ms: 100,
      consecutive_failures: 3,
    },
    1000,
    5000,
  ),
  "manual",
);
assert.equal(
  cloudState(
    {
      manual_paused: false,
      cooldown_remaining_ms: 10000,
      consecutive_failures: 3,
    },
    1000,
    5000,
  ),
  "cooldown",
);
assert.equal(
  cloudState(
    {
      manual_paused: false,
      cooldown_remaining_ms: 10000,
      consecutive_failures: 3,
    },
    1000,
    11000,
  ),
  "nextRecording",
);
assert.equal(
  cloudState(
    { manual_paused: false, cooldown_remaining_ms: 0, consecutive_failures: 0 },
    1000,
    1000,
  ),
  "active",
);
assert.equal(
  cloudState(
    { manual_paused: false, cooldown_remaining_ms: 0, consecutive_failures: 3 },
    600000,
    600000,
  ),
  "nextRecording",
  "a first snapshot after cooldown expiry still awaits the next recording and offers resume",
);
assert.equal(
  cloudState(
    { manual_paused: false, cooldown_remaining_ms: 0, consecutive_failures: 2 },
    600000,
    600000,
  ),
  "active",
  "failures below the cooldown threshold do not pause the cloud",
);
const timeoutAndPasteFailure: DictationTiming = {
  ...complete,
  outcome: "paste_failed",
  cleanup_reason: "cleanup_timeout",
};
assert.equal(timeoutAndPasteFailure.outcome, "paste_failed");
assert.equal(
  distinctCleanupReason(timeoutAndPasteFailure),
  "cleanup_timeout",
  "an insertion failure does not hide an earlier cleanup timeout",
);
assert.equal(
  distinctCleanupReason({ ...timeoutAndPasteFailure, outcome: "cancelled" }),
  "cleanup_timeout",
  "a later cancellation can retain its independent cleanup reason",
);
assert.equal(
  distinctCleanupReason({
    ...timeoutAndPasteFailure,
    outcome: "cleanup_timeout",
  }),
  null,
  "the same cleanup reason is not displayed twice",
);
assert.equal(
  distinctCleanupReason(complete),
  null,
  "old records without cleanup_reason remain readable",
);
assert.equal(
  distinctCleanupReason({ ...complete, cleanup_reason: null }),
  null,
);
assert.equal(
  distinctCleanupReason({ ...complete, cleanup_reason: "  " }),
  null,
);
assert.equal(
  cleanupFallbackReason({ ...complete, outcome: "cloud_paused" }),
  "cloud_paused",
  "manual pause fallback stays visible",
);
assert.equal(
  cleanupFallbackReason(timeoutAndPasteFailure),
  "cleanup_timeout",
  "cleanup timeout remains visible after a later paste failure",
);
assert.equal(
  cleanupFallbackReason({
    ...complete,
    outcome: "ready",
    cleanup_reason: "cleanup_not_configured",
  }),
  "cleanup_not_configured",
);
assert.equal(cleanupFallbackReason(complete), null);
console.log(
  "dictation state: async response, timing reconciliation, and cooldown assertions passed",
);
