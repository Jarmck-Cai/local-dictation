import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChevronDown } from "lucide-react";
import { toast } from "sonner";
import {
  dictationCommands,
  type CleanupMode,
  type CleanupStrength,
  type DictationConfigView,
} from "@/lib/dictation";
import { dictationApi, type DictationTiming } from "@/lib/dictationApi";
import { cleanupFallbackReason } from "@/lib/dictationState";
import { Button } from "../ui/Button";
import { Input } from "../ui/Input";
import { SettingsGroup } from "../ui/SettingsGroup";
import { DictationCloudControl } from "./DictationCloudControl";

export const useDictationCleanupSettings = () => {
  const { t } = useTranslation();
  const [config, setConfig] = useState<DictationConfigView | null>(null);
  const [busy, setBusy] = useState(false);
  const [loadFailed, setLoadFailed] = useState(false);
  const [dirty, setDirty] = useState(false);

  const load = useCallback(async () => {
    setBusy(true);
    setLoadFailed(false);
    try {
      setConfig(await dictationCommands.getConfig());
      setDirty(false);
    } catch {
      setLoadFailed(true);
    } finally {
      setBusy(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const save = async () => {
    if (!config) return;
    setBusy(true);
    try {
      const {
        mode,
        local_base_url,
        local_model,
        timeout_ms,
        strength,
        natural_paragraphs,
      } = config;
      setConfig(
        await dictationCommands.saveConfig({
          mode,
          local_base_url: local_base_url.trim(),
          local_model: local_model.trim(),
          timeout_ms,
          strength,
          natural_paragraphs,
        }),
      );
      setDirty(false);
      toast.success(t("dictation.cleanup.saved"));
    } catch {
      toast.error(t("dictation.cleanup.saveFailed"));
    } finally {
      setBusy(false);
    }
  };

  return {
    config,
    setConfig,
    busy,
    loadFailed,
    dirty,
    setDirty,
    load,
    save,
  };
};

interface CleanupSettingsProps {
  settings: ReturnType<typeof useDictationCleanupSettings>;
}

export const DictationCleanup = ({ settings }: CleanupSettingsProps) => {
  const { t } = useTranslation();
  const { config, setConfig, busy, loadFailed, dirty, setDirty, load, save } =
    settings;
  const [latestTiming, setLatestTiming] = useState<DictationTiming | null>(
    null,
  );

  useEffect(() => {
    let cancelled = false;
    void dictationApi
      .getMetrics()
      .then((rows) => {
        if (!cancelled) setLatestTiming(rows[0] ?? null);
      })
      .catch(() => {
        if (!cancelled) setLatestTiming(null);
      });
    return () => {
      cancelled = true;
    };
  }, [config?.mode]);

  const fallbackReason = cleanupFallbackReason(latestTiming);

  return (
    <SettingsGroup title={t("dictation.cleanup.title")}>
      <div className="space-y-2 px-4 py-3">
        {loadFailed ? (
          <div className="flex items-center justify-between gap-3">
            <p role="alert" className="text-sm text-error">
              {t("dictation.cleanup.loadFailed")}
            </p>
            <Button variant="secondary" onClick={load} disabled={busy}>
              {t("dictation.retry")}
            </Button>
          </div>
        ) : !config ? (
          <p className="text-sm text-text/60">{t("common.loading")}</p>
        ) : (
          <>
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div
                className="flex flex-wrap gap-2"
                role="group"
                aria-label={t("dictation.cleanup.mode")}
              >
                {(["cloud", "local", "off"] as const).map(
                  (mode: CleanupMode) => (
                    <Button
                      key={mode}
                      variant={
                        config.mode === mode ? "primary-soft" : "secondary"
                      }
                      aria-pressed={config.mode === mode}
                      disabled={busy}
                      onClick={() => {
                        setConfig({ ...config, mode });
                        setDirty(true);
                      }}
                    >
                      {t(`dictation.cleanup.modes.${mode}`)}
                    </Button>
                  ),
                )}
              </div>
              <Button disabled={busy || !dirty} onClick={save}>
                {t("dictation.cleanup.save")}
              </Button>
            </div>
            <p className="text-xs text-text/65">
              {t(`dictation.cleanup.hints.${config.mode}`)}
            </p>
            {config.mode === "cloud" && <DictationCloudControl />}
            {config.mode === "cloud" && fallbackReason && (
              <p role="status" className="text-xs text-warning">
                {t("dictation.cloud.fallbackNotice", {
                  reason: t(`dictation.timing.outcomes.${fallbackReason}`, {
                    defaultValue: fallbackReason,
                  }),
                })}
              </p>
            )}
            {config.mode !== "off" && (
              <details className="group border-t border-mid-gray/15">
                <summary className="flex cursor-pointer list-none items-center justify-between gap-2 rounded-md py-2 text-sm font-medium hover:text-text/70 focus-visible:outline-2 focus-visible:outline-logo-primary [&::-webkit-details-marker]:hidden">
                  {t("dictation.cleanup.options")}
                  <ChevronDown
                    size={16}
                    className="shrink-0 text-text/65 group-open:rotate-180"
                    aria-hidden="true"
                  />
                </summary>
                <div className="space-y-3 pb-1 pt-2">
                  <p className="text-xs text-text/65">
                    {t("dictation.cleanup.description")}
                  </p>
                  {config.mode === "cloud" && (
                    <div className="space-y-1 text-xs text-text/65">
                      <p>{t("dictation.cloud.hint")}</p>
                      <p>{t("dictation.cloud.policy")}</p>
                    </div>
                  )}
                  {config.mode === "local" && (
                    <div className="grid gap-3">
                      <label className="grid gap-1.5 text-sm">
                        {t("dictation.cleanup.localAddress")}
                        <Input
                          value={config.local_base_url}
                          disabled={busy}
                          spellCheck={false}
                          placeholder={t(
                            "dictation.cleanup.localAddressPlaceholder",
                          )}
                          onChange={(event) => {
                            setConfig({
                              ...config,
                              local_base_url: event.target.value,
                            });
                            setDirty(true);
                          }}
                        />
                      </label>
                      <label className="grid gap-1.5 text-sm">
                        {t("dictation.cleanup.localModel")}
                        <Input
                          value={config.local_model}
                          disabled={busy}
                          spellCheck={false}
                          placeholder={t(
                            "dictation.cleanup.localModelPlaceholder",
                          )}
                          onChange={(event) => {
                            setConfig({
                              ...config,
                              local_model: event.target.value,
                            });
                            setDirty(true);
                          }}
                        />
                      </label>
                    </div>
                  )}
                  <div className="space-y-3">
                    <p className="text-sm font-medium">
                      {t("dictation.cleanup.strength")}
                    </p>
                    <div
                      className="grid grid-cols-3 gap-2"
                      role="group"
                      aria-label={t("dictation.cleanup.strength")}
                    >
                      {(["faithful", "light", "clear"] as const).map(
                        (strength: CleanupStrength) => (
                          <Button
                            key={strength}
                            variant={
                              config.strength === strength
                                ? "primary-soft"
                                : "secondary"
                            }
                            aria-pressed={config.strength === strength}
                            disabled={busy}
                            onClick={() => {
                              setConfig({ ...config, strength });
                              setDirty(true);
                            }}
                          >
                            {t(`dictation.cleanup.strengths.${strength}`)}
                          </Button>
                        ),
                      )}
                    </div>
                    <p className="text-xs text-text/65">
                      {t(`dictation.cleanup.strengthHints.${config.strength}`)}
                    </p>
                    <label className="flex items-start gap-2 text-sm cursor-pointer">
                      <input
                        type="checkbox"
                        className="mt-1 accent-logo-primary"
                        checked={config.natural_paragraphs}
                        disabled={busy}
                        onChange={(event) => {
                          setConfig({
                            ...config,
                            natural_paragraphs: event.target.checked,
                          });
                          setDirty(true);
                        }}
                      />
                      <span>
                        {t("dictation.cleanup.paragraphs")}
                        <span className="block text-xs text-text/60 mt-1">
                          {t("dictation.cleanup.paragraphsHint")}
                        </span>
                      </span>
                    </label>
                    <p className="text-xs text-text/55">
                      {t("dictation.cleanup.fidelity")}
                    </p>
                    <p className="text-xs text-text/55">
                      {t("dictation.cleanup.fallback")}
                    </p>
                  </div>
                </div>
              </details>
            )}
          </>
        )}
      </div>
    </SettingsGroup>
  );
};
