export const HISTORY_FULL_TEXT_MAX_HEIGHT = "14rem";

export const HISTORY_EXPANDED_SECTION_ORDER = [
  "audioActions",
  "originalUsed",
  "raw",
  "timing",
  "correction",
  "audioExpired",
  "delete",
] as const;

export const HISTORY_CORRECTION_COLLAPSED_BY_DEFAULT = true;

export const historyExpandedPrimaryActionsPrecedeCorrection = (): boolean => {
  const actions = HISTORY_EXPANDED_SECTION_ORDER.indexOf("audioActions");
  const correction = HISTORY_EXPANDED_SECTION_ORDER.indexOf("correction");
  const remove = HISTORY_EXPANDED_SECTION_ORDER.indexOf("delete");
  return actions === 0 && correction > actions && remove > correction;
};
