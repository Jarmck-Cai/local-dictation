import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { relaunch } from "@tauri-apps/plugin-process";
import { useTranslation } from "react-i18next";
import {
  requestAccessibilityPermission,
  requestMicrophonePermission,
} from "tauri-plugin-macos-permissions-api";
import { commands } from "@/bindings";
import type { useMacInputStatus } from "@/hooks/useMacInputStatus";
import { Button } from "./ui/Button";

export type MacInput = ReturnType<typeof useMacInputStatus>;
const permissions = ["microphone", "accessibility"] as const;

export default function AccessibilityPermissions({
  input: { status, checking, recheck },
}: {
  input: MacInput;
}) {
  const { t } = useTranslation();
  const [actionFailed, setActionFailed] = useState(false);
  const [openedAccessibility, setOpenedAccessibility] = useState(false);

  const act = async (action: () => Promise<unknown>) => {
    setActionFailed(false);
    try {
      await action();
    } catch {
      setActionFailed(true);
    }
  };

  return (
    <section aria-labelledby="mac-permission-title" className="space-y-4">
      <h2 id="mac-permission-title" className="text-base font-semibold">
        {t("onboarding.permissions.title")}
      </h2>
      {permissions.map((permission) => (
        <div
          key={permission}
          className="rounded-lg border border-mid-gray/20 p-4 space-y-2"
        >
          <h3 className="text-sm font-semibold">
            {t(`onboarding.permissions.${permission}.title`)}
          </h3>
          <p className="text-xs text-text/70">
            {t(
              permission === "accessibility"
                ? "onboarding.permissions.macAccessibilityHelp"
                : "onboarding.permissions.macMicrophoneHelp",
            )}
          </p>
          <p role="status" className="text-xs font-medium">
            {t(
              !status
                ? "common.loading"
                : status[permission] === "granted"
                  ? "onboarding.permissions.granted"
                  : status[permission] === "required"
                    ? "onboarding.permissions.macRequired"
                    : "onboarding.permissions.errors.checkFailed",
            )}
          </p>
          {status?.[permission] !== "granted" && (
            <div className="flex flex-wrap gap-2">
              <Button
                variant="secondary"
                size="sm"
                disabled={checking}
                onClick={() =>
                  void act(async () => {
                    if (permission === "microphone")
                      await requestMicrophonePermission();
                    else {
                      await requestAccessibilityPermission();
                      setOpenedAccessibility(true);
                    }
                    await recheck();
                  })
                }
              >
                {t("onboarding.permissions.grant")}
              </Button>
              <Button
                variant="secondary"
                size="sm"
                onClick={() =>
                  void act(async () => {
                    const result =
                      await commands.openDictationPrivacySettings(permission);
                    if (result.status !== "ok") throw new Error(result.error);
                    if (permission === "accessibility")
                      setOpenedAccessibility(true);
                  })
                }
              >
                {t("accessibility.openSettings")}
              </Button>
            </div>
          )}
        </div>
      ))}
      {status?.accessibility === "granted" && (
        <ul className="space-y-1 text-sm" aria-live="polite">
          <li>{t(`onboarding.permissions.shortcuts.${status.shortcuts}`)}</li>
          <li>{t(`onboarding.permissions.paste.${status.paste}`)}</li>
        </ul>
      )}
      {status &&
        (status.shortcuts === "backend_failed" ||
          status.paste === "failed" ||
          (openedAccessibility && status.accessibility !== "granted")) && (
          <div className="space-y-2">
            <p className="text-xs text-text/70">
              {t("onboarding.permissions.macRecover")}
            </p>
            <div className="flex flex-wrap gap-2">
              <Button
                variant="secondary"
                size="sm"
                onClick={() => void act(() => invoke("reveal_dictation_app"))}
              >
                {t("onboarding.permissions.revealApp")}
              </Button>
              <Button
                variant="secondary"
                size="sm"
                onClick={() => void act(relaunch)}
              >
                {t("onboarding.permissions.relaunch")}
              </Button>
            </div>
          </div>
        )}
      {actionFailed && (
        <p role="alert" className="text-xs">
          {t("onboarding.permissions.errors.requestFailed")}
        </p>
      )}
      <Button
        variant="secondary"
        size="sm"
        disabled={checking}
        onClick={() => void recheck()}
      >
        {t(checking ? "common.loading" : "onboarding.permissions.recheck")}
      </Button>
    </section>
  );
}
