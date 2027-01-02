import React, { useEffect, useState, useRef, useCallback } from "react";
import { useTranslation } from "react-i18next";
import { listen } from "@tauri-apps/api/event";
import { formatKeyCombination } from "../../lib/utils/keyboard";
import { ResetButton } from "../ui/ResetButton";
import { SettingContainer } from "../ui/SettingContainer";
import { useSettings } from "../../hooks/useSettings";
import { useOsType } from "../../hooks/useOsType";
import { commands } from "@/bindings";
import { toast } from "sonner";
import { shortcutErrorMessage } from "@/lib/shortcutErrors";
import { openUrl } from "@tauri-apps/plugin-opener";
import { SECURE_INPUT_HELP_URL } from "../SecureInputWarning";

interface HandyKeysShortcutInputProps {
  descriptionMode?: "inline" | "tooltip";
  grouped?: boolean;
  shortcutId: string;
  disabled?: boolean;
  /** Extra controls shown beside the key while not recording one. */
  actions?: React.ReactNode;
  hideReset?: boolean;
}

interface HandyKeysEvent {
  modifiers: string[];
  key: string | null;
  is_key_down: boolean;
  hotkey_string: string;
}

export const HandyKeysShortcutInput: React.FC<HandyKeysShortcutInputProps> = ({
  descriptionMode = "tooltip",
  grouped = false,
  shortcutId,
  disabled = false,
  actions,
  hideReset = false,
}) => {
  const { t } = useTranslation();
  const { getSetting, updateBinding, resetBinding, isUpdating, isLoading } =
    useSettings();
  const [isRecording, setIsRecording] = useState(false);
  const [currentKeys, setCurrentKeys] = useState<string>("");
  const [originalBinding, setOriginalBinding] = useState<string>("");
  const shortcutRef = useRef<HTMLDivElement | null>(null);
  const unlistenRef = useRef<(() => void) | null>(null);
  const currentKeysRef = useRef<string>("");
  const keyedShortcutRef = useRef<string>("");
  const modifierOnlyShortcutRef = useRef<string>("");
  const isRecordingRef = useRef(false);
  const originalBindingRef = useRef("");
  const osType = useOsType();

  const bindings = getSetting("bindings") || {};

  const clearListen = () => {
    if (unlistenRef.current) {
      unlistenRef.current();
      unlistenRef.current = null;
    }
  };

  const resetLocalRecordingState = () => {
    isRecordingRef.current = false;
    setIsRecording(false);
    setCurrentKeys("");
    currentKeysRef.current = "";
    keyedShortcutRef.current = "";
    modifierOnlyShortcutRef.current = "";
    originalBindingRef.current = "";
    setOriginalBinding("");
  };

  const stopBackendRecording = async () => {
    await commands.stopHandyKeysRecording().catch(console.error);
  };

  const restoreOriginalBinding = async () => {
    try {
      await updateBinding(shortcutId, originalBindingRef.current);
    } catch (error) {
      console.error("Failed to restore original binding:", error);
      toast.error(t("settings.general.shortcut.errors.restore"));
    }
  };

  const cancelRecording = useCallback(async () => {
    if (!isRecordingRef.current) return;
    isRecordingRef.current = false;

    clearListen();
    await stopBackendRecording();
    await restoreOriginalBinding();
    resetLocalRecordingState();
  }, [shortcutId, updateBinding, t]);

  const commitAndStop = async (keysToCommit: string) => {
    if (!isRecordingRef.current) return;
    isRecordingRef.current = false;
    try {
      await updateBinding(shortcutId, keysToCommit);
    } catch (error) {
      console.error("Failed to change binding:", error);
      toast.error(shortcutErrorMessage(error));
      await restoreOriginalBinding();
    }

    clearListen();
    await stopBackendRecording();
    resetLocalRecordingState();
  };

  useEffect(() => {
    isRecordingRef.current = isRecording;
  }, [isRecording]);

  useEffect(() => {
    originalBindingRef.current = originalBinding;
  }, [originalBinding]);

  // Unmount: drop the event listener, and stop the global recorder only if
  // this instance is the one currently capturing.
  useEffect(() => {
    return () => {
      clearListen();
      if (isRecordingRef.current) {
        void commands.stopHandyKeysRecording().catch(console.error);
      }
    };
  }, []);

  // Handle click outside
  useEffect(() => {
    if (!isRecording) return;

    const handleClickOutside = (e: MouseEvent) => {
      if (
        shortcutRef.current &&
        !shortcutRef.current.contains(e.target as Node)
      ) {
        void cancelRecording();
      }
    };

    window.addEventListener("click", handleClickOutside);
    return () => window.removeEventListener("click", handleClickOutside);
  }, [isRecording, cancelRecording]);

  // While recording, keep keys out of WebView2 (F6/F8 tab focus, Tab, Space)
  // and treat a lone Escape as cancel rather than a saved shortcut.
  useEffect(() => {
    const suppressBrowserKeys = (e: KeyboardEvent) => {
      if (!isRecordingRef.current) return;
      e.preventDefault();
      e.stopPropagation();
      if (
        e.type === "keydown" &&
        e.key === "Escape" &&
        !e.repeat &&
        !e.ctrlKey &&
        !e.altKey &&
        !e.metaKey &&
        !e.shiftKey
      ) {
        void cancelRecording();
      }
    };

    window.addEventListener("keydown", suppressBrowserKeys, true);
    window.addEventListener("keyup", suppressBrowserKeys, true);
    return () => {
      window.removeEventListener("keydown", suppressBrowserKeys, true);
      window.removeEventListener("keyup", suppressBrowserKeys, true);
    };
  }, [cancelRecording]);

  const startRecording = async () => {
    if (isRecordingRef.current || disabled) return;

    const storedBinding = bindings[shortcutId]?.current_binding || "";
    originalBindingRef.current = storedBinding;
    setOriginalBinding(storedBinding);

    // Clear previous capture state before listen/start so early events survive.
    setCurrentKeys("");
    currentKeysRef.current = "";
    keyedShortcutRef.current = "";
    modifierOnlyShortcutRef.current = "";
    isRecordingRef.current = true;
    setIsRecording(true);

    try {
      // Listen before starting the backend recorder so the first key events
      // cannot be dropped. The ref is set first so those events are accepted.
      const unlisten = await listen<HandyKeysEvent>(
        "handy-keys-event",
        async (event) => {
          if (!isRecordingRef.current) return;

          const { hotkey_string, is_key_down, key, modifiers } = event.payload;

          if (key === "escape" && modifiers.length === 0) {
            if (is_key_down) {
              await cancelRecording();
            }
            return;
          }

          if (is_key_down && hotkey_string) {
            if (key) {
              keyedShortcutRef.current = hotkey_string;
            } else {
              modifierOnlyShortcutRef.current = hotkey_string;
            }
            currentKeysRef.current = hotkey_string;
            setCurrentKeys(hotkey_string);
          } else if (!is_key_down && key) {
            const keysToCommit = keyedShortcutRef.current || hotkey_string;
            if (keysToCommit) {
              await commitAndStop(keysToCommit);
            }
          } else if (
            !is_key_down &&
            !key &&
            modifiers.length === 0 &&
            !keyedShortcutRef.current &&
            modifierOnlyShortcutRef.current
          ) {
            await commitAndStop(modifierOnlyShortcutRef.current);
          }
        },
      );
      unlistenRef.current = unlisten;

      const result = await commands.startHandyKeysRecording(shortcutId);
      if (result.status === "error") {
        isRecordingRef.current = false;
        setIsRecording(false);
        clearListen();
        originalBindingRef.current = "";
        setOriginalBinding("");
        if (String(result.error).includes("secure-input-active")) {
          toast.error(t("secureInput.recorderBlocked"), {
            action: {
              label: t("secureInput.learnMore"),
              onClick: () => openUrl(SECURE_INPUT_HELP_URL),
            },
          });
        } else {
          toast.error(
            t("settings.general.shortcut.errors.set", {
              error: String(result.error),
            }),
          );
        }
        return;
      }
    } catch (error) {
      isRecordingRef.current = false;
      setIsRecording(false);
      clearListen();
      originalBindingRef.current = "";
      setOriginalBinding("");
      console.error("Failed to start recording:", error);
      toast.error(
        t("settings.general.shortcut.errors.set", { error: String(error) }),
      );
    }
  };

  const formatCurrentKeys = (): string => {
    if (!currentKeys) return t("settings.general.shortcut.pressKeys");
    return formatKeyCombination(currentKeys, osType);
  };

  const formatBoundKeys = (bindingValue: string): string => {
    const formatted = formatKeyCombination(bindingValue, osType);
    return formatted || t("settings.general.shortcut.unbound");
  };

  if (isLoading) {
    return (
      <SettingContainer
        title={t("settings.general.shortcut.title")}
        description={t("settings.general.shortcut.description")}
        descriptionMode={descriptionMode}
        grouped={grouped}
      >
        <div className="text-sm text-mid-gray">
          {t("settings.general.shortcut.loading")}
        </div>
      </SettingContainer>
    );
  }

  if (Object.keys(bindings).length === 0) {
    return (
      <SettingContainer
        title={t("settings.general.shortcut.title")}
        description={t("settings.general.shortcut.description")}
        descriptionMode={descriptionMode}
        grouped={grouped}
      >
        <div className="text-sm text-mid-gray">
          {t("settings.general.shortcut.none")}
        </div>
      </SettingContainer>
    );
  }

  const binding = bindings[shortcutId];
  if (!binding) {
    return (
      <SettingContainer
        title={t("settings.general.shortcut.title")}
        description={t("settings.general.shortcut.notFound")}
        descriptionMode={descriptionMode}
        grouped={grouped}
      >
        <div className="text-sm text-mid-gray">
          {t("settings.general.shortcut.none")}
        </div>
      </SettingContainer>
    );
  }

  const translatedName = t(
    `settings.general.shortcut.bindings.${shortcutId}.name`,
    binding.name,
  );
  const translatedDescription = t(
    `settings.general.shortcut.bindings.${shortcutId}.description`,
    binding.description,
  );

  return (
    <SettingContainer
      title={translatedName}
      description={translatedDescription}
      descriptionMode={descriptionMode}
      grouped={grouped}
      disabled={disabled}
      layout="horizontal"
    >
      <div className="flex items-center space-x-1">
        {isRecording ? (
          <div
            ref={shortcutRef}
            className="px-2 py-1 text-sm font-semibold border border-logo-primary bg-logo-primary/30 rounded-md"
          >
            {formatCurrentKeys()}
          </div>
        ) : (
          <div
            className="px-2 py-1 text-sm font-semibold bg-mid-gray/10 border border-mid-gray/80 hover:bg-logo-primary/10 rounded-md cursor-pointer hover:border-logo-primary"
            onClick={() => {
              void startRecording();
            }}
          >
            {formatBoundKeys(binding.current_binding)}
          </div>
        )}
        {!isRecording && actions}
        {!hideReset && (
          <ResetButton
            onClick={() => resetBinding(shortcutId)}
            disabled={isUpdating(`binding_${shortcutId}`)}
          />
        )}
      </div>
    </SettingContainer>
  );
};
