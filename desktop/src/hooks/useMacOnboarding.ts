import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

export type MacOnboardingStep =
  | "pending"
  | "permissions"
  | "shortcut"
  | "completed"
  | "deferred";

export function useMacOnboarding(enabled: boolean) {
  const [step, setStep] = useState<MacOnboardingStep>();
  const [saveFailed, setSaveFailed] = useState(false);
  useEffect(() => {
    if (!enabled) return;
    let active = true;
    void invoke<MacOnboardingStep>("get_mac_onboarding").then(
      (next) => {
        if (active) setStep(next);
      },
      () => {
        if (!active) return;
        setSaveFailed(true);
        setStep("deferred");
      },
    );
    return () => {
      active = false;
    };
  }, [enabled]);

  const goTo = useCallback(async (next: MacOnboardingStep) => {
    try {
      await invoke("set_mac_onboarding", { step: next });
      setSaveFailed(false);
    } catch {
      setSaveFailed(true);
    }
    setStep(next);
  }, []);

  return { step, saveFailed, goTo };
}
