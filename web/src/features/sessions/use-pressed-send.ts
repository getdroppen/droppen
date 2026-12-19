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
 * And it goes as what it was pressed as: as the press read on the button. A
 * message pressed to join the queue, or one that meets a question when its
 * uploads land, joins the queue: it is no answer to it. An answer pressed for
 * one question goes only to that one, and only as an answer: asked another
 * since, or one it cannot tell apart, it is left in the composer to be read
 * again (`dropped`), never sent as an answer to what it was not written for,
 * and never queued as a message either. Until it can go as that answer (the
 * state current, the session's send lock free) it waits, in the composer.
 */
import { useEffect, useState, useSyncExternalStore } from "react";
import type { ComposerAttachment, ComposerAttachments } from "./composer-box";
import type { SessionQuestion } from "./session-questions";

/**
 * A composer's text as of its last change, counting its emptyings (`cleared`):
 * wherever it was emptied — this field, another pane's, a send — a press made
 * before is taken back, even with something typed since. A change is told to
 * whoever listens (`subscribe`): a notice about the draft as it was goes once
 * it is not.
 */
export interface DraftText {
  current: string;
  readonly cleared: number;
  subscribe(listener: () => void): () => void;
}

export function draftText(initial: string): DraftText {
  let value = initial;
  let cleared = 0;
  const listeners = new Set<() => void>();
  return {
    get current() {
      return value;
    },
    set current(next: string) {
      if (next === value) return;
      if (next.trim() === "" && value.trim() !== "") cleared++;
      value = next;
      for (const listener of [...listeners]) listener();
    },
    get cleared() {
      return cleared;
    },
    subscribe(listener) {
      listeners.add(listener);
      return () => void listeners.delete(listener);
    },
  };
}

/**
 * What a press was: a message, sent or joining the queue as the button said
 * (`queue`), or the answer to the question then open (by its request; `null`
 * for one that names none).
 */
export type PressedAs = { kind: "message"; queue: boolean } | { kind: "answer"; to: string | null };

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
 * attachments once they have landed, and whether a message must join the
 * queue (`queue`: pressed to, or meeting a question), and says whether it
 * went — or, a message, joined the queue: if not (an answer that cannot go as
 * one yet, a send still out), it is asked again at the next render.
 */
export function usePressedSend(
  attachments: ComposerAttachments,
  text: DraftText,
  asking: string | null | undefined,
  go: (pressed: PressedSend, held: ComposerAttachment[], queue: boolean) => boolean,
) {
  const [pressed, setPressed] = useState<PressedSend | null>(null);
  // The draft an answer was left in, unsent, and the attachments it carried
  // (`keys`): the notice is about it alone, and goes for good once it is sent,
  // emptied or written over, or an attachment of it is taken or removed — an
  // answer of attachments alone has no text to tell that by.
  const [left, setLeft] = useState<{ text: string; cleared: number; keys: readonly string[] } | null>(null);
  const kept = left !== null && left.keys.every((key) => attachments.latest().some((a) => a.key === key));
  const dropped = useSyncExternalStore(text.subscribe, () => left !== null && kept && text.cleared === left.cleared && text.current === left.text);
  useEffect(() => {
    if (left !== null && !dropped) setLeft(null);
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
      setLeft({ text: text.current, cleared: text.cleared, keys: pressed.keys });
      return;
    }
    if (go(pressed, held, pressed.as.kind === "message" && (pressed.as.queue || asking !== undefined))) setPressed(null);
  });
  return {
    waiting: pressed !== null,
    press: (next: Omit<PressedSend, "cleared">) => {
      setLeft(null);
      setPressed({ ...next, cleared: text.cleared });
    },
    /** An answer pressed for a question no longer the one open: left in the composer, unsent. */
    dropped,
  };
}
