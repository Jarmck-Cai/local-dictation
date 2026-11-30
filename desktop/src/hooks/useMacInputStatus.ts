import { useCallback, useEffect, useRef, useState } from "react";
import {
  checkAccessibilityPermission,
  checkMicrophonePermission,
} from "tauri-plugin-macos-permissions-api";
import { commands } from "@/bindings";
import { createMacInputCheck, type MacInputStatus } from "@/lib/macInputStatus";
import { useSettingsStore } from "@/stores/settingsStore";

const checkMacInput = createMacInputCheck({
  accessibility: checkAccessibilityPermission,
  microphone: checkMicrophonePermission,
  shortcuts: commands.initializeShortcuts,
  paste: commands.initializeEnigo,
});

export function useMacInputStatus(enabled: boolean, binding?: string) {
  const refreshAudioDevices = useSettingsStore(
    (state) => state.refreshAudioDevices,
  );
  const [status, setStatus] = useState<MacInputStatus>();
  const [checking, setChecking] = useState(false);
  const hadMicrophone = useRef(false);
  const recheck = useCallback(async () => {
    if (!enabled) return;
    setChecking(true);
    try {
      const next = await checkMacInput();
      setStatus(next);
      if (next.microphone === "granted" && !hadMicrophone.current) {
        void refreshAudioDevices();
      }
      hadMicrophone.current = next.microphone === "granted";
    } finally {
      setChecking(false);
    }
  }, [enabled, refreshAudioDevices]);

  useEffect(() => {
    if (!enabled) return;
    void recheck();
    const onFocus = () => void recheck();
    window.addEventListener("focus", onFocus);
    window.addEventListener("mac-shortcuts-changed", onFocus);
    return () => {
      window.removeEventListener("focus", onFocus);
      window.removeEventListener("mac-shortcuts-changed", onFocus);
    };
  }, [enabled, recheck, binding]);

  return { status, checking, recheck };
}
