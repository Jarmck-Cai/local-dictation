import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type Phase =
  | "arming"
  | "recording"
  | "recognizing"
  | "done"
  | "empty"
  | "failed"
  | "cancelled"
  | "closed";
type TrialEvent = { token: number; phase: Phase; text: string | null };
type TrialView = { phase: Phase | "idle" | "ready"; text?: string | null };

export function useMacOnboardingTrial() {
  const [view, setView] = useState<TrialView>({ phase: "idle" });
  const [connected, setConnected] = useState(false);
  const [busy, setBusy] = useState(false);
  const token = useRef<number>();
  const mounted = useRef(false);

  const close = useCallback(async () => {
    if (token.current !== undefined) {
      await invoke("close_mac_onboarding_trial", { token: token.current });
      token.current = undefined;
    }
    setView({ phase: "idle" });
  }, []);

  useEffect(() => {
    mounted.current = true;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void listen<TrialEvent>("mac-onboarding-trial", ({ payload }) => {
      if (disposed || token.current !== payload.token) return;
      if (payload.phase === "closed") {
        token.current = undefined;
        setView({ phase: "idle" });
      } else {
        setView({ phase: payload.phase, text: payload.text });
      }
    }).then(
      (stop) => {
        if (disposed) stop();
        else {
          unlisten = stop;
          setConnected(true);
        }
      },
      () => {
        if (!disposed) setView({ phase: "failed" });
      },
    );
    return () => {
      disposed = true;
      mounted.current = false;
      unlisten?.();
      const active = token.current;
      token.current = undefined;
      if (active !== undefined)
        void invoke("close_mac_onboarding_trial", { token: active }).catch(
          () => {},
        );
    };
  }, []);

  const arm = async () => {
    setBusy(true);
    try {
      await close();
      const active = await invoke<number>("arm_mac_onboarding_trial");
      if (!mounted.current) {
        await invoke("close_mac_onboarding_trial", { token: active });
        return;
      }
      token.current = active;
      setView({ phase: "ready" });
    } catch {
      if (mounted.current) setView({ phase: "failed" });
    } finally {
      if (mounted.current) setBusy(false);
    }
  };

  const cancel = async () => {
    setBusy(true);
    try {
      await close();
      setView({ phase: "cancelled" });
    } catch {
      setView({ phase: "failed" });
    } finally {
      setBusy(false);
    }
  };

  return { view, connected, busy, arm, close, cancel };
}
