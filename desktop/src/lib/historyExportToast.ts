export const HISTORY_EXPORT_TOAST_DURATION_MS = 9000;

export const exportedFileName = (path: string): string => {
  const parts = path.split(/[/\\]/).filter(Boolean);
  return parts[parts.length - 1] ?? path;
};

export const withWavExtension = (path: string): string =>
  path.toLowerCase().endsWith(".wav") ? path : `${path}.wav`;

export type RevealItemInDir = (path: string) => Promise<void>;

export const revealExportedRecording = async (
  exportedPath: string,
  revealItemInDir: RevealItemInDir,
): Promise<boolean> => {
  try {
    await revealItemInDir(exportedPath);
    return true;
  } catch {
    return false;
  }
};
