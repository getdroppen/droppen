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
 */
import { useEffect, useState } from "react";
import type { ComposerAttachment, ComposerAttachments } from "./composer-box";

export interface PressedSend {
  text: string;
  keys: readonly string[];
}

/**
 * `go` is handed the press and its attachments once they have landed, and
 * says whether the message went: if not (a send still out), it is asked again
 * at the next render.
 */
export function usePressedSend(
  attachments: ComposerAttachments,
  textNow: () => string,
  go: (pressed: PressedSend, held: ComposerAttachment[]) => boolean,
) {
  const [pressed, setPressed] = useState<PressedSend | null>(null);
  useEffect(() => {
    if (pressed === null) return;
    const held = attachments.latest().filter((a) => pressed.keys.includes(a.key));
    const emptied = pressed.text.trim() !== "" && textNow().trim() === "";
    if (emptied || held.length < pressed.keys.length || held.some((a) => a.status === "error")) {
      setPressed(null);
      return;
    }
    if (held.some((a) => a.status === "uploading")) return;
    if (go(pressed, held)) setPressed(null);
  });
  return { waiting: pressed !== null, press: setPressed };
}
