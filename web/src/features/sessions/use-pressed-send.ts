/*
 * A session composer's send, pressed while attachments of it are still going
 * up: the message as it was at the press — its text and which attachments —
 * held until those land, and then sent. That batch alone: what was added since,
 * here or in another pane of the same draft, stays for the next message, and a
 * press used to send it along (and clear it from both panes) because it read
 * the attachments again when the uploads landed.
 *
 * Removing a held attachment, its upload failing, or the text being emptied
 * lets the press go, as the conversation starters' does (`use-pressed-start`).
 *
 * And it goes as what it was pressed as. A message pressed with no question
 * open that meets one when its uploads land is no answer to it: it joins the
 * queue. An answer pressed for one question goes only to that one: asked
 * another since, or one it cannot tell apart, it is left in the composer to be
 * read again (`dropped`), never sent as an answer to what it was not written
 * for.
 */
import { useEffect, useState } from "react";
import type { ComposerAttachment, ComposerAttachments } from "./composer-box";
import type { SessionQuestion } from "./session-questions";

/**
 * A composer's text as of its last change, counting its emptyings (`cleared`):
 * wherever it was emptied — this field, another pane's, a send — a press made
 * before is taken back, even with something typed since.
 */
export interface DraftText {
  current: string;
  readonly cleared: number;
}

export function draftText(initial: string): DraftText {
  let value = initial;
  let cleared = 0;
  return {
    get current() {
      return value;
    },
    set current(next: string) {
      if (next.trim() === "" && value.trim() !== "") cleared++;
      value = next;
    },
    get cleared() {
      return cleared;
    },
  };
}

/** What a press was: a message, or the answer to the question then open (by its request; `null` for one that names none). */
export type PressedAs = { kind: "message" } | { kind: "answer"; to: string | null };

/**
 * The question a message typed now answers, given whether it answers one
 * (`composerAnswersQuestion`): the one open, by its request; `null` when that
 * cannot be told (several open, or the agent asking with no record of it);
 * `undefined` with none.
 */
export function questionAsked(answering: boolean, questions: readonly SessionQuestion[] | null | undefined): string | null | undefined {
  if (!answering) return undefined;
  const open = questions?.filter((question) => question.state === "pending") ?? [];
  return open.length === 1 ? open[0]!.requestId : null;
}

export interface PressedSend {
  text: string;
  keys: readonly string[];
  as: PressedAs;
  /** [`DraftText.cleared`] at the press. */
  cleared: number;
}

/**
 * `asking` is the question a message typed now answers, as [`PressedAs`]
 * names it, or `undefined` with none open. `go` is handed the press and its
 * attachments once they have landed, and whether it must join the queue
 * (`queue`: a message that meets a question), and says whether the message
 * went: if not (a send still out), it is asked again at the next render.
 */
export function usePressedSend(
  attachments: ComposerAttachments,
  text: DraftText,
  asking: string | null | undefined,
  go: (pressed: PressedSend, held: ComposerAttachment[], queue: boolean) => boolean,
) {
  const [pressed, setPressed] = useState<PressedSend | null>(null);
  const [dropped, setDropped] = useState(false);
  useEffect(() => {
    if (pressed === null) return;
    const held = attachments.latest().filter((a) => pressed.keys.includes(a.key));
    const emptied = text.cleared !== pressed.cleared;
    if (emptied || held.length < pressed.keys.length || held.some((a) => a.status === "error")) {
      setPressed(null);
      return;
    }
    if (held.some((a) => a.status === "uploading")) return;
    if (pressed.as.kind === "answer" && (pressed.as.to === null || asking !== pressed.as.to)) {
      setPressed(null);
      setDropped(true);
      return;
    }
    if (go(pressed, held, pressed.as.kind === "message" && asking !== undefined)) setPressed(null);
  });
  return {
    waiting: pressed !== null,
    press: (next: Omit<PressedSend, "cleared">) => {
      setDropped(false);
      setPressed({ ...next, cleared: text.cleared });
    },
    /** An answer pressed for a question no longer the one open: left in the composer, unsent. */
    dropped,
  };
}
