import i18next from "i18next";
import { shortcutConflictId } from "./quickNotes";

export const shortcutErrorMessage = (error: unknown): string => {
  const conflict = shortcutConflictId(error);
  if (conflict) {
    return i18next.t("settings.general.shortcut.errors.conflict", {
      name: i18next.t(
        `settings.general.shortcut.bindings.${conflict}.name`,
        conflict,
      ),
    });
  }
  return i18next.t("settings.general.shortcut.errors.set", {
    error: String(error),
  });
};
