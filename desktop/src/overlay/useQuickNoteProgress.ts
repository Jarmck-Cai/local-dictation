import { listen } from "@tauri-apps/api/event";
import { useEffect, useState } from "react";
import {
  QUICK_NOTE_UPDATED_EVENT,
  type QuickNoteProgress,
} from "@/lib/quickNotes";

/** Latest pipeline progress per note, kept even if it precedes `saved`. */
export const useQuickNoteProgress = (
  noteId: string | null | undefined,
): QuickNoteProgress | null => {
  const [progress, setProgress] = useState<Record<string, QuickNoteProgress>>(
    {},
  );
  useEffect(() => {
    const stop = listen<QuickNoteProgress>(
      QUICK_NOTE_UPDATED_EVENT,
      ({ payload }) => {
        if (!payload?.note_id) return;
        setProgress((current) => {
          const recent = Object.values(current)
            .filter((item) => item.note_id !== payload.note_id)
            .slice(-7);
          return Object.fromEntries(
            [...recent, payload].map((item) => [item.note_id, item]),
          );
        });
      },
    );
    return () => {
      void stop.then((unlisten) => unlisten());
    };
  }, []);
  return noteId ? (progress[noteId] ?? null) : null;
};
