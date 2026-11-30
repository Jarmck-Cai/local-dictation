export type PermissionStatus = "granted" | "required" | "unknown";

type SetupResult = { status: "ok" } | { status: "error"; error: string };
export type MacInputStatus = {
  microphone: PermissionStatus;
  accessibility: PermissionStatus;
  shortcuts: "waiting" | "ready" | "backend_failed" | "binding_failed";
  paste: "waiting" | "ready" | "failed";
};

type InputChecks = {
  accessibility: () => Promise<boolean>;
  microphone: () => Promise<boolean>;
  shortcuts: () => Promise<SetupResult>;
  paste: () => Promise<SetupResult>;
};

async function permission(
  check: () => Promise<boolean>,
): Promise<PermissionStatus> {
  try {
    return (await check()) ? "granted" : "required";
  } catch {
    return "unknown";
  }
}

async function setup(run: () => Promise<SetupResult>): Promise<string | null> {
  try {
    const result = await run();
    return result.status === "ok" ? null : result.error;
  } catch {
    return "initialization_failed";
  }
}

export function createMacInputCheck(checks: InputChecks) {
  let pending: Promise<MacInputStatus> | undefined;
  let shortcuts: MacInputStatus["shortcuts"] = "waiting";

  async function check(): Promise<MacInputStatus> {
    const [accessibility, microphone] = await Promise.all([
      permission(checks.accessibility),
      permission(checks.microphone),
    ]);
    if (accessibility !== "granted") {
      shortcuts = "waiting";
      return { accessibility, microphone, shortcuts, paste: "waiting" };
    }

    const [shortcutError, pasteError] = await Promise.all([
      setup(checks.shortcuts),
      setup(checks.paste),
    ]);
    if (
      shortcutError === "accessibility_permission_required" ||
      pasteError === "accessibility_permission_required"
    ) {
      shortcuts = "waiting";
      return {
        accessibility: "required",
        microphone,
        shortcuts,
        paste: "waiting",
      };
    }
    if (shortcutError !== "shortcut_capture_active") {
      shortcuts =
        shortcutError === null
          ? "ready"
          : shortcutError === "dictation_shortcut_registration_failed"
            ? "binding_failed"
            : "backend_failed";
    }
    return {
      accessibility,
      microphone,
      shortcuts,
      paste: pasteError ? "failed" : "ready",
    };
  }

  return () => {
    pending ??= check().finally(() => {
      pending = undefined;
    });
    return pending;
  };
}
