/*
 * What is asked before a session is archived: whether, with the scheduled
 * tasks that still send to it or report to it. Archived, it takes none of
 * that, and nothing on the way would have said so. With no such task it is
 * archived as it always was, with no question; and tasks that cannot be read,
 * or not soon, keep nobody from archiving.
 *
 * It is asked where the archiving was asked for: by somebody who has gone to
 * another page meanwhile it is not, and then the session stays as it is.
 */
import { useCallback, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { ConfirmOptions } from "@/components/confirm-dialog";
import { useLeaveForm } from "@/features/schedule/editor/use-leave-form";
import { useApi } from "@/lib/machines/context";

interface ArchivedSession {
  source: string;
  id: string;
}

/** The list is one small answer: a device that takes longer is not waited for. */
const WAIT_MS = 2_000;

/** More of them than this are counted, not named. */
const NAMED = 5;

export function useArchiveNotice() {
  const api = useApi();
  const { t, i18n } = useTranslation();
  const lang = i18n.language;
  const { ask } = useLeaveForm("nothing");
  const busy = useRef(new Set<string>());
  const [checking, setChecking] = useState(false);

  /** Whether to go on. `question` is asked in any case, with the tasks added to it. */
  const agreed = useCallback(
    async (sessions: readonly ArchivedSession[], question?: string, options?: ConfirmOptions): Promise<boolean> => {
      const what = sessions.map(({ source, id }) => `${source}/${id}`).join(" ");
      // Pressed again before the first one was answered; another session is another matter.
      if (busy.current.has(what)) return false;
      busy.current.add(what);
      setChecking(true);
      let timer: ReturnType<typeof setTimeout> | undefined;
      try {
        // Only here: the list of sessions is in the first thing the app loads, and this is not.
        const read = import("@/features/schedule/session-tasks").then(({ tasksSendingTo }) => tasksSendingTo(api, sessions));
        const late = new Promise<string[]>((resolve) => {
          timer = setTimeout(() => resolve([]), WAIT_MS);
        });
        const names = await Promise.race([read, late]).catch(() => []);
        setChecking(false);
        const left =
          names.length > 0
            ? t("Scheduled tasks still send or report here ({{n}}): {{names}}. What they send does not arrive while it is archived.", {
                n: names.length,
                names: names.slice(0, NAMED).join(/^(zh|ja)/.test(lang) ? "、" : ", ") + (names.length > NAMED ? "…" : ""),
              })
            : null;
        const message = [question, left].filter(Boolean).join("\n\n");
        if (!message) return true;
        return await ask(message, options ?? { title: t("archive session"), confirmLabel: t("archive"), danger: true });
      } finally {
        clearTimeout(timer);
        setChecking(false);
        busy.current.delete(what);
      }
    },
    [api, ask, lang, t],
  );
  return { agreed, checking };
}
