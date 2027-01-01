import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  HISTORY_CORRECTION_COLLAPSED_BY_DEFAULT,
  HISTORY_EXPANDED_SECTION_ORDER,
  HISTORY_FULL_TEXT_MAX_HEIGHT,
  historyExpandedPrimaryActionsPrecedeCorrection,
} from "./historyCardLayout";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const settings = readFileSync(
  join(root, "components/settings/history/HistorySettings.tsx"),
  "utf8",
);
const css = readFileSync(
  join(root, "components/settings/history/historyWorkspace.css"),
  "utf8",
);

assert.equal(HISTORY_FULL_TEXT_MAX_HEIGHT, "14rem");
assert.equal(HISTORY_CORRECTION_COLLAPSED_BY_DEFAULT, true);
assert.deepEqual(HISTORY_EXPANDED_SECTION_ORDER[0], "audioActions");
assert.equal(historyExpandedPrimaryActionsPrecedeCorrection(), true);
assert.ok(
  HISTORY_EXPANDED_SECTION_ORDER.indexOf("delete") >
    HISTORY_EXPANDED_SECTION_ORDER.indexOf("correction"),
);

assert.match(css, /\.qs-record-full[\s\S]*max-height:\s*14rem/);
assert.match(css, /\.qs-record-full[\s\S]*overflow-y:\s*auto/);
assert.match(settings, /qs-record-audio-actions/);
assert.match(settings, /qs-correction-toggle/);
assert.match(settings, /HISTORY_CORRECTION_COLLAPSED_BY_DEFAULT/);
assert.match(
  settings,
  /qs-record-audio-actions[\s\S]*qs-correction-toggle/,
  "primary audio actions stay above the collapsed correction section",
);
assert.match(settings, /revealItemInDir/);
assert.match(settings, /HISTORY_EXPORT_TOAST_DURATION_MS/);
assert.match(settings, /RefreshCw/);
assert.match(settings, /reduceHistoryInlineConfirm/);

console.log(
  "history card layout: action bar, full-text clamp, collapsed correction, and export reveal passed",
);
