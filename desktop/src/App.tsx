import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { toast, Toaster } from "sonner";
import { useTranslation } from "react-i18next";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import "./App.css";
import {
  Sidebar,
  type SidebarSection,
  SECTIONS_CONFIG,
} from "./components/Sidebar";
import { Button } from "./components/ui/Button";
import { useSettings } from "./hooks/useSettings";
import { commands } from "@/bindings";
import type { ModelStateEvent, RecordingErrorEvent } from "./lib/types/events";
import { getLanguageDirection, initializeRTL } from "@/lib/utils/rtl";
import { DictationDataProvider } from "./hooks/DictationData";
import { DictationStatus } from "./components/settings/DictationStatus";
import { pasteErrorCode } from "./lib/dictationState";
import { useOsType } from "./hooks/useOsType";
import { useMacInputStatus } from "./hooks/useMacInputStatus";
import AccessibilityPermissions from "./components/AccessibilityPermissions";
import { MacOnboarding } from "./components/onboarding/MacOnboarding";
import { useMacOnboarding } from "./hooks/useMacOnboarding";

function App() {
  const { t, i18n } = useTranslation();
  const isMac = useOsType() === "macos";
  const [currentSection, setCurrentSection] =
    useState<SidebarSection>("history");
  const onboarding = useMacOnboarding(isMac);
  const [microphoneDenied, setMicrophoneDenied] = useState(false);
  const {
    settings,
    isLoading,
    refreshSettings,
    refreshAudioDevices,
    refreshOutputDevices,
  } = useSettings();
  const macInput = useMacInputStatus(
    isMac && !!settings,
    settings?.bindings?.transcribe?.current_binding,
  );
  const initialized = useRef(false);
  const scrollRef = useRef<HTMLDivElement>(null);

  useLayoutEffect(() => {
    scrollRef.current?.scrollTo({ top: 0 });
  }, [currentSection]);
  useEffect(() => {
    initializeRTL(i18n.language);
  }, [i18n.language]);

  const checkMicrophone = useCallback(async () => {
    try {
      const status = await commands.getWindowsMicrophonePermissionStatus();
      setMicrophoneDenied(
        status.supported && status.overall_access === "denied",
      );
    } catch {
      // Device errors still surface through recording-error if this OS query is unavailable.
    }
  }, []);

  useEffect(() => {
    if (!settings || initialized.current) return;
    initialized.current = true;
    if (isMac) {
      void refreshOutputDevices();
      return;
    }
    void Promise.all([
      commands.initializeEnigo(),
      commands.initializeShortcuts(),
    ])
      .then((results) => {
        if (results.some((result) => result.status !== "ok"))
          toast.error(t("dictation.initializationFailed"));
      })
      .catch(() => toast.error(t("dictation.initializationFailed")));
    void refreshAudioDevices();
    void refreshOutputDevices();
    void checkMicrophone();
  }, [
    settings,
    isMac,
    refreshAudioDevices,
    refreshOutputDevices,
    checkMicrophone,
    t,
  ]);

  useEffect(() => {
    let disposed = false;
    const unlisteners: UnlistenFn[] = [];
    const register = async <T,>(
      name: string,
      callback: (payload: T) => void,
    ) => {
      const stop = await listen<T>(name, (event) => callback(event.payload));
      if (disposed) stop();
      else unlisteners.push(stop);
    };
    void register<RecordingErrorEvent>("recording-error", (event) => {
      if (event.error_type === "microphone_permission_denied") {
        setMicrophoneDenied(true);
        toast.error(t("errors.micPermissionDeniedTitle"), {
          description: t(
            isMac
              ? "errors.micPermissionDenied.macos"
              : "errors.micPermissionDenied.windows",
          ),
        });
      } else if (event.error_type === "no_input_device") {
        toast.error(t("errors.noInputDeviceTitle"), {
          description: t("errors.noInputDevice"),
        });
      } else {
        toast.error(t("dictation.recordingFailed"));
      }
    });
    void register<unknown>("paste-error", (payload) => {
      if (
        typeof payload === "object" &&
        payload !== null &&
        "clipboard_copied" in payload &&
        payload.clipboard_copied === true
      )
        return; // The native recovery panel already confirms the copy.
      const code = pasteErrorCode(payload);
      toast.error(
        t(
          code === "failed"
            ? "errors.pasteFailedTitle"
            : `dictation.autoPaste.${code}.title`,
        ),
        {
          description: t(
            code === "failed"
              ? "errors.pasteFailed"
              : `dictation.autoPaste.${code}.description`,
          ),
        },
      );
    });
    void register("transcription-error", () => {
      toast.error(t("errors.transcriptionFailedTitle"), {
        description: t("dictation.transcriptionFailed"),
      });
    });
    void register("playback-mute-error", () => {
      toast.error(t("dictation.muteFailed"));
    });
    void register<boolean>("dictation-copy-result", (copied) => {
      if (copied) toast.success(t("dictation.history.copied"));
      else toast.error(t("dictation.history.copyLatestFailed"));
    });
    void register<{ outcome: string; error_code?: string }>(
      "dictation-manual-paste",
      ({ outcome, error_code }) => {
        const outcomes = new Set([
          "read_observed",
          "input_sent",
          "busy",
          "no_result",
          "cancelled",
          "keys_held",
          "unavailable",
          "history_failed",
          "unsupported",
          "failed",
          "binding_conflict",
          "keyboard_unavailable",
          "release_to_retry",
        ]);
        const key = outcomes.has(outcome) ? outcome : "failed";
        const message =
          key === "failed" &&
          error_code &&
          /^manual_paste_[a-z_]{1,48}$/.test(error_code)
            ? t(`dictation.manualPaste.errors.${error_code}`, {
                defaultValue: t("dictation.manualPaste.failed"),
              })
            : t(`dictation.manualPaste.${key}`);
        if (
          key === "read_observed" ||
          key === "input_sent" ||
          key === "cancelled"
        )
          toast.info(message);
        else toast.error(message);
      },
    );
    void register<ModelStateEvent>("model-state-changed", (event) => {
      if (event.event_type === "loading_failed")
        toast.error(t("dictation.model.actionFailed"));
    });
    return () => {
      disposed = true;
      unlisteners.forEach((stop) => stop());
    };
  }, [isMac, t]);

  // Mount settings controls only after the shared store finishes its first read.
  // Each control uses the same hook; mounting them sooner would repeat startup I/O.
  const loadingOnboarding = isMac && !onboarding.step;
  if (isLoading || !settings || loadingOnboarding) {
    return (
      <div className="h-screen flex flex-col items-center justify-center gap-4">
        <p role="status" className="text-sm text-text/60">
          {t(
            isLoading || loadingOnboarding
              ? "common.loading"
              : "dictation.settingsFailed",
          )}
        </p>
        {!isLoading && !loadingOnboarding && (
          <Button onClick={refreshSettings} variant="secondary">
            {t("dictation.retry")}
          </Button>
        )}
      </div>
    );
  }

  if (
    isMac &&
    (onboarding.step === "pending" ||
      onboarding.step === "permissions" ||
      onboarding.step === "shortcut")
  ) {
    return (
      <div dir={getLanguageDirection(i18n.language)}>
        <Toaster theme="system" richColors closeButton />
        <MacOnboarding input={macInput} onboarding={onboarding} />
      </div>
    );
  }

  const statusAtTop = currentSection === "history";
  const inputStatus = macInput.status;
  const needsMacAttention =
    isMac &&
    inputStatus &&
    (inputStatus.microphone !== "granted" ||
      inputStatus.accessibility !== "granted" ||
      inputStatus.shortcuts !== "ready" ||
      inputStatus.paste !== "ready");
  const status = <DictationStatus key="status" atTop={statusAtTop} />;

  return (
    <DictationDataProvider>
      <div
        dir={getLanguageDirection(i18n.language)}
        className="qs-shell h-screen flex select-none cursor-default overflow-hidden"
      >
        <Toaster theme="system" richColors closeButton />
        <Sidebar
          activeSection={currentSection}
          onSectionChange={setCurrentSection}
        />
        <main
          className={`flex-1 min-w-0 flex flex-col overflow-hidden${statusAtTop ? " qs-home-active" : ""}`}
        >
          {!statusAtTop && currentSection !== "meetings" && (
            <header key="title" className="qs-page-header shrink-0">
              <h1 className="qs-page font-semibold text-2xl">
                {t(SECTIONS_CONFIG[currentSection].labelKey)}
              </h1>
            </header>
          )}
          {statusAtTop && status}
          <div
            key="content"
            ref={scrollRef}
            className={`qs-content flex-1 overflow-y-auto${currentSection === "meetings" ? " qs-meeting-container" : ""}`}
          >
            {needsMacAttention && statusAtTop && (
              <div className="qs-mac-setup flex items-center justify-between gap-4 px-4 py-1 text-xs">
                <span>{t("onboarding.mac.attention")}</span>
                <Button
                  variant="secondary"
                  size="sm"
                  onClick={() => setCurrentSection("general")}
                >
                  {t("onboarding.mac.openPermissions")}
                </Button>
              </div>
            )}
            {isMac && currentSection === "general" && (
              <div className="qs-page mb-5 space-y-3">
                <AccessibilityPermissions input={macInput} />
                {onboarding.saveFailed && (
                  <p role="alert" className="text-xs">
                    {t("onboarding.mac.saveFailed")}
                  </p>
                )}
                {onboarding.step === "deferred" && (
                  <Button
                    variant="secondary"
                    size="sm"
                    onClick={() => void onboarding.goTo("permissions")}
                  >
                    {t("onboarding.mac.resume")}
                  </Button>
                )}
              </div>
            )}
            {!isMac && microphoneDenied && (
              <div className="max-w-3xl mx-auto mb-5 rounded-lg border border-warning/25 bg-warning/10 p-4 space-y-3">
                <p className="text-sm">
                  {t("errors.micPermissionDenied.windows")}
                </p>
                <div className="flex gap-2">
                  <Button
                    variant="secondary"
                    onClick={() => commands.openMicrophonePrivacySettings()}
                  >
                    {t("dictation.openMicrophoneSettings")}
                  </Button>
                  <Button
                    variant="secondary"
                    onClick={async () => {
                      await checkMicrophone();
                      await refreshAudioDevices();
                    }}
                  >
                    {t("dictation.retry")}
                  </Button>
                </div>
              </div>
            )}
            {(Object.keys(SECTIONS_CONFIG) as SidebarSection[]).map((id) => {
              const Section =
                id === "history" ? null : SECTIONS_CONFIG[id].component;
              return (
                <div
                  key={id}
                  hidden={currentSection !== id}
                  className={
                    id === "meetings"
                      ? "qs-meeting-section"
                      : id === "history"
                        ? "qs-history-section"
                        : undefined
                  }
                >
                  {Section ? (
                    <Section
                      {...(id === "general" && isMac
                        ? {
                            macShortcutDisabled:
                              inputStatus?.accessibility !== "granted" ||
                              inputStatus?.shortcuts === "backend_failed" ||
                              inputStatus?.shortcuts === "waiting",
                          }
                        : {})}
                    />
                  ) : (
                    <SECTIONS_CONFIG.history.component
                      active={statusAtTop}
                      onOpenUsage={() => setCurrentSection("usage")}
                    />
                  )}
                </div>
              );
            })}
          </div>
          {!statusAtTop && status}
        </main>
      </div>
    </DictationDataProvider>
  );
}

export default App;
