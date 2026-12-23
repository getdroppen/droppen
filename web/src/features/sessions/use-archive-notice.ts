/*
 * What is asked before a session is archived: whether, with the scheduled
 * tasks that still send to it or report to it. Archived, it takes none of
 * that, and nothing on the way would have said so. With no such task it is
 * archived as it always was, with no question; and tasks that cannot be read,
 * or not soon, keep nobody from archiving.
 *
 * It is asked where the archiving was asked for. Somebody who has gone to
 * another page meanwhile is not asked there: the session stays as it is, and
 * the strip over the list of sessions says so.
 */
import { useCallback, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { ConfirmOptions } from "@/components/confirm-dialog";
import { useLeaveForm } from "@/features/schedule/editor/use-leave-form";
import type { SendingTask } from "@/features/schedule/session-tasks";
import { useApi } from "@/lib/machines/context";
import { emitSessionNotice, takeBackSessionNotice } from "./session-notice";

interface ArchivedSession {
  source: string;
  id: string;
  /** As the page shows it. */
  title: string;
}

/** The list is one small answer: a device that takes longer is not waited for. */
const WAIT_MS = 2_000;

/** More of them than this are counted, not named. */
const NAMED = 5;

const refOf = ({ source, id }: ArchivedSession) => `${source}/${id}`;

/** The sessions the notice in the strip is about, by ref, and the ids of the tasks that kept them. */
const kept = new Map<string, { title: string; tasks: readonly string[] }>();
let keptNotice = "";

/** One notice for all of them, however many were archived in a row; `words` says it in the reader's language. */
function sayKept(change: () => void, words: (titles: string[], tasks: number) => string) {
  // Dismissed, or gone from there for another reason: it starts over.
  if (!takeBackSessionNotice(keptNotice)) kept.clear();
  change();
  const all = [...kept.values()];
  keptNotice = all.length > 0 ? words(all.map(({ title }) => title), new Set(all.flatMap(({ tasks }) => tasks)).size) : "";
  emitSessionNotice(keptNotice, "warn");
}

export function useArchiveNotice() {
  const api = useApi();
  const { t, i18n } = useTranslation();
  const lang = i18n.language;
  const { ask, stays } = useLeaveForm("nothing");
  const busy = useRef(new Set<string>());
  const [checking, setChecking] = useState(false);

  /** Whether to go on. `question` is asked in any case, with the tasks added to it. */
  const agreed = useCallback(
    async (sessions: readonly ArchivedSession[], question?: string, options?: ConfirmOptions): Promise<boolean> => {
      const what = sessions.map(refOf).join(" ");
      // Pressed again before the first one was answered; another session is another matter.
      if (busy.current.has(what)) return false;
      busy.current.add(what);
      setChecking(true);
      const listed = (names: string[]) => names.slice(0, NAMED).join(/^(zh|ja)/.test(lang) ? "、" : ", ") + (names.length > NAMED ? "…" : "");
      const words = (titles: string[], n: number) =>
        t("Not archived: {{titles}}. Scheduled tasks still send or report there ({{n}}).", { titles: listed(titles), n });
      // Asked for again: that it was not is no longer the last word on it.
      if (sessions.some((session) => kept.has(refOf(session)))) sayKept(() => sessions.forEach((session) => kept.delete(refOf(session))), words);
      let timer: ReturnType<typeof setTimeout> | undefined;
      try {
        // Only here: the list of sessions is in the first thing the app loads, and this is not.
        const read = import("@/features/schedule/session-tasks").then(({ tasksSendingTo }) => tasksSendingTo(api, sessions));
        const late = new Promise<SendingTask[]>((resolve) => {
          timer = setTimeout(() => resolve([]), WAIT_MS);
        });
        const tasks = await Promise.race([read, late]).catch(() => []);
        setChecking(false);
        const left =
          tasks.length > 0
            ? t("Scheduled tasks still send or report here ({{n}}): {{names}}. What they send does not arrive while it is archived.", {
                n: tasks.length,
                names: listed(tasks.map(({ name }) => name)),
              })
            : null;
        const message = [question, left].filter(Boolean).join("\n\n");
        if (!message) return true;
        if (left && !(await stays())) {
          const ids = tasks.map(({ id }) => id);
          sayKept(() => sessions.forEach((session) => kept.set(refOf(session), { title: session.title, tasks: ids })), words);
          return false;
        }
        return await ask(message, options ?? { title: t("archive session"), confirmLabel: t("archive"), danger: true });
      } finally {
        clearTimeout(timer);
        setChecking(false);
        busy.current.delete(what);
      }
    },
    [api, ask, lang, stays, t],
  );
  return { agreed, checking };
}
