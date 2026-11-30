import assert from "node:assert/strict";
import { test } from "node:test";
import { createMacInputCheck } from "./macInputStatus";

test("checks permissions and restores each Mac input capability independently", async () => {
  const ok = { status: "ok" } as const;
  let access = false;
  let shortcuts = 0;
  let paste = 0;
  const recheck = createMacInputCheck({
    accessibility: async () => access,
    microphone: async () => true,
    shortcuts: async () => {
      shortcuts++;
      return {
        status: "error",
        error: "dictation_shortcut_registration_failed",
      };
    },
    paste: async () => {
      paste++;
      return ok;
    },
  });

  assert.deepEqual(await recheck(), {
    microphone: "granted",
    accessibility: "required",
    shortcuts: "waiting",
    paste: "waiting",
  });
  assert.equal(shortcuts, 0);
  assert.equal(paste, 0);

  access = true;
  const first = recheck();
  const second = recheck();
  assert.equal(first, second, "focus and button rechecks share one result");
  assert.deepEqual(await first, {
    microphone: "granted",
    accessibility: "granted",
    shortcuts: "binding_failed",
    paste: "ready",
  });
  assert.equal(shortcuts, 1);
  assert.equal(paste, 1);

  const partiallyReady = await createMacInputCheck({
    accessibility: async () => true,
    microphone: async () => {
      throw new Error("unavailable");
    },
    shortcuts: async () => ok,
    paste: async () => {
      throw new Error("unavailable");
    },
  })();
  assert.deepEqual(partiallyReady, {
    microphone: "unknown",
    accessibility: "granted",
    shortcuts: "ready",
    paste: "failed",
  });
});
