import assert from "node:assert/strict";
import {
  exportedFileName,
  HISTORY_EXPORT_TOAST_DURATION_MS,
  revealExportedRecording,
  withWavExtension,
} from "./historyExportToast";

assert.equal(HISTORY_EXPORT_TOAST_DURATION_MS, 9000);
assert.equal(
  withWavExtension("C:\\\\Users\\\\me\\\\clip"),
  "C:\\\\Users\\\\me\\\\clip.wav",
);
assert.equal(
  exportedFileName("C:\\\\Users\\\\me\\\\qingshu-20270101-120000.wav"),
  "qingshu-20270101-120000.wav",
);
assert.equal(
  exportedFileName("/tmp/exports/qingshu-20270101-120000.wav"),
  "qingshu-20270101-120000.wav",
);

const revealed: string[] = [];
assert.equal(
  await revealExportedRecording("/tmp/exports/qingshu.wav", async (path) => {
    revealed.push(path);
  }),
  true,
);
assert.deepEqual(revealed, ["/tmp/exports/qingshu.wav"]);

assert.equal(
  await revealExportedRecording("/tmp/exports/qingshu.wav", async () => {
    throw new Error("reveal failed");
  }),
  false,
  "reveal errors stay on the toast path and do not throw",
);

console.log(
  "history export toast: duration, filename, reveal success and error handling passed",
);
