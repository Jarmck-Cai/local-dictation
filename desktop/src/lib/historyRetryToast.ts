export const historyRetrySuccessKey = (
  engine: string,
  cleanupFallback: boolean,
):
  | "dictation.history.retryLocalSuccess"
  | "dictation.history.retryCloudSuccessCleanupFallback"
  | "dictation.history.retryCloudSuccess" => {
  if (engine === "local") return "dictation.history.retryLocalSuccess";
  if (cleanupFallback) {
    return "dictation.history.retryCloudSuccessCleanupFallback";
  }
  return "dictation.history.retryCloudSuccess";
};
