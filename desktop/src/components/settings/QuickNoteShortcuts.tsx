import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { useSettings } from "../../hooks/useSettings";
import { MAPPING_PRESET_KEYS } from "@/lib/quickNotes";
import { shortcutErrorMessage } from "@/lib/shortcutErrors";
import { Button } from "../ui/Button";
import { ShortcutInput } from "./ShortcutInput";

const QuickNoteShortcut = ({
  id,
  presets = false,
}: {
  id: string;
  presets?: boolean;
}) => {
  const { t } = useTranslation();
  const { getSetting, updateBinding, isUpdating } = useSettings();
  const current = getSetting("bindings")?.[id]?.current_binding?.trim() ?? "";
  const busy = isUpdating(`binding_${id}`);
  const apply = (binding: string) =>
    updateBinding(id, binding).catch((error) =>
      toast.error(shortcutErrorMessage(error)),
    );

  return (
    <ShortcutInput
      shortcutId={id}
      descriptionMode="inline"
      grouped
      hideReset={presets}
      actions={
        <span className="flex items-center gap-1 whitespace-nowrap">
          {presets && (
            <select
              aria-label={t("quickNotes.presetLabel")}
              title={t("quickNotes.presetLabel")}
              className="h-7 rounded-md border border-mid-gray/40 bg-background px-1 text-xs text-text cursor-pointer"
              value={MAPPING_PRESET_KEYS.includes(current) ? current : ""}
              disabled={busy}
              onChange={(event) => {
                if (event.target.value) void apply(event.target.value);
              }}
            >
              <option value="" disabled>
                {t("quickNotes.presetPlaceholder")}
              </option>
              {MAPPING_PRESET_KEYS.map((key) => (
                <option key={key} value={key}>
                  {key.toUpperCase()}
                </option>
              ))}
            </select>
          )}
          {current && (
            <Button
              type="button"
              variant="ghost"
              size="sm"
              disabled={busy}
              onClick={() => void apply("")}
            >
              {t("quickNotes.clearShortcut")}
            </Button>
          )}
        </span>
      }
    />
  );
};

export const QuickNoteShortcuts = () => (
  <>
    <QuickNoteShortcut id="quick_note" />
    <QuickNoteShortcut id="quick_note_toggle" presets />
  </>
);
