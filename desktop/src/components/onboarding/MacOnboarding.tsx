import { useState } from "react";
import { useTranslation } from "react-i18next";
import { useSettings } from "@/hooks/useSettings";
import { useMacOnboardingTrial } from "@/hooks/useMacOnboardingTrial";
import type { useMacOnboarding } from "@/hooks/useMacOnboarding";
import AccessibilityPermissions, {
  type MacInput,
} from "../AccessibilityPermissions";
import { ShortcutInput } from "../settings/ShortcutInput";
import { Button } from "../ui/Button";

export function MacOnboarding({
  input,
  onboarding: { step, saveFailed, goTo },
}: {
  input: MacInput;
  onboarding: ReturnType<typeof useMacOnboarding>;
}) {
  const { t } = useTranslation();
  const shortcutStep = step === "shortcut";
  const { getSetting } = useSettings();
  const trial = useMacOnboardingTrial();
  const [transitioning, setTransitioning] = useState(false);
  const [transitionFailed, setTransitionFailed] = useState(false);
  const activation = getSetting("shortcut_activation") ?? "push_to_talk";
  const status = input.status;
  const canEdit =
    status?.accessibility === "granted" &&
    (status.shortcuts === "ready" || status.shortcuts === "binding_failed");

  const canTry =
    status?.microphone === "granted" && status.shortcuts === "ready";
  const activeTrial = ["ready", "arming", "recording", "recognizing"].includes(
    trial.view.phase,
  );
  const go = async (next: Parameters<typeof goTo>[0]) => {
    setTransitioning(true);
    setTransitionFailed(false);
    try {
      await trial.close();
      await goTo(next);
    } catch {
      setTransitionFailed(true);
    } finally {
      setTransitioning(false);
    }
  };

  return (
    <main className="qs-shell h-screen overflow-y-auto">
      <div className="mx-auto max-w-lg px-8 py-10 space-y-6">
        <header className="space-y-2">
          <h1 className="text-2xl font-semibold">
            {t("onboarding.mac.title")}
          </h1>
          <p className="text-sm text-text/70">{t("onboarding.mac.intro")}</p>
        </header>
        {shortcutStep ? (
          <section
            className="space-y-3"
            aria-labelledby="mac-onboarding-shortcut"
          >
            <h2
              id="mac-onboarding-shortcut"
              className="text-base font-semibold"
            >
              {t("onboarding.mac.shortcut")}
            </h2>
            <ShortcutInput
              shortcutId="transcribe"
              descriptionMode="inline"
              disabled={!canEdit || activeTrial || trial.busy}
            />
            {status && status.shortcuts !== "ready" && (
              <p className="text-xs text-text/70">
                {t(`onboarding.permissions.shortcuts.${status.shortcuts}`)}
              </p>
            )}
            <div className="space-y-2 rounded-lg border border-mid-gray/20 p-4">
              <h3 className="text-sm font-semibold">
                {t("onboarding.mac.trial.title")}
              </h3>
              <p className="text-sm text-text/70">
                {t("onboarding.mac.trial.description")}
              </p>
              {trial.view.phase !== "idle" && (
                <p role="status" className="text-sm">
                  {t(
                    trial.view.phase === "ready"
                      ? `onboarding.mac.trial.activation.${activation}`
                      : `onboarding.mac.trial.phase.${trial.view.phase}`,
                  )}
                </p>
              )}
              {trial.view.text && (
                <p
                  className="select-text break-words rounded-md bg-mid-gray/10 p-3 text-sm"
                  dir="auto"
                >
                  {trial.view.text}
                </p>
              )}
              {activeTrial ? (
                <Button
                  variant="secondary"
                  size="sm"
                  disabled={trial.busy || transitioning}
                  onClick={() => void trial.cancel()}
                >
                  {t("onboarding.mac.trial.cancel")}
                </Button>
              ) : (
                <Button
                  variant="secondary"
                  size="sm"
                  disabled={
                    !canTry || !trial.connected || trial.busy || transitioning
                  }
                  onClick={() => void trial.arm()}
                >
                  {t(
                    trial.view.phase === "idle"
                      ? "onboarding.mac.trial.try"
                      : "onboarding.mac.trial.retry",
                  )}
                </Button>
              )}
            </div>
          </section>
        ) : (
          <AccessibilityPermissions input={input} />
        )}
        {transitionFailed && (
          <p role="alert" className="text-xs">
            {t("onboarding.mac.trial.phase.failed")}
          </p>
        )}
        {saveFailed && (
          <p role="alert" className="text-xs">
            {t("onboarding.mac.saveFailed")}
          </p>
        )}
        <footer className="flex flex-wrap items-center gap-3">
          {shortcutStep ? (
            <>
              <Button
                disabled={transitioning || trial.busy}
                onClick={() => void go("completed")}
              >
                {t("onboarding.mac.finish")}
              </Button>
              <Button
                variant="secondary"
                disabled={transitioning || trial.busy}
                onClick={() => void go("permissions")}
              >
                {t("onboarding.mac.back")}
              </Button>
            </>
          ) : (
            <Button
              disabled={transitioning || trial.busy}
              onClick={() => void go("shortcut")}
            >
              {t("onboarding.mac.next")}
            </Button>
          )}
          <Button
            variant="ghost"
            disabled={transitioning || trial.busy}
            onClick={() => void go("deferred")}
          >
            {t("onboarding.mac.later")}
          </Button>
        </footer>
      </div>
    </main>
  );
}
