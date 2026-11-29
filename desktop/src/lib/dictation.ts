import { invoke } from "@tauri-apps/api/core";

export const RECOGNITION_MODEL_ID = "sense-voice-int8";
export const DICTATION_CONFIG_REFRESH = "dictation-config-refresh";

export type CleanupMode = "cloud" | "local" | "off";
export type CleanupStrength = "faithful" | "light" | "clear";

export interface DictationConfig {
  mode: CleanupMode;
  local_base_url: string;
  local_model: string;
  timeout_ms: number;
  strength: CleanupStrength;
  natural_paragraphs: boolean;
}

export type DictationConfigView = DictationConfig;

export interface CleanupStatus {
  stage: "cleaning" | "ready" | "fallback";
  reason?: string;
}

export const dictationCommands = {
  getConfig: () => invoke<DictationConfigView>("get_dictation_config"),
  saveConfig: async (config: DictationConfig) => {
    const view = await invoke<DictationConfigView>("save_dictation_config", {
      config,
    });
    window.dispatchEvent(new Event(DICTATION_CONFIG_REFRESH));
    return view;
  },
};
