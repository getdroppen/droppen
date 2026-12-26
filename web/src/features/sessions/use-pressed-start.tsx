/*
 * Shared pressed-send state machine and attachment notices for conversation
 * starters (`chat-home.tsx` and `new-session-view.tsx`).
 *
 * When Send is pressed, the current text and attachment keys are captured and
 * held while any attachment uploads finish and (if left to the server) the
 * start-account recheck settles; emptying the text, removing a held attachment,
 * or a failed upload cancels the hold. On refusal, `putBack` restores the
 * attachments and records any that no longer fit beside newly added ones.
 */
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Notice } from "@/components/notice";
import type { StartVerdict } from "@/features/accounts/use-accounts";
import {
  attachmentPaths,
  MAX_ATTACHMENTS,
  type ComposerAttachment,
  type ComposerAttachments,
} from "./composer-box";

export interface PressedStartPayload {
  text: string;
  keys: string[];
  held: ComposerAttachment[];
  images: string[];
  files: string[];
  unplaced: boolean;
}

export function usePressedStart({
  text,
  attachments,
  recheck,
  needsRecheck,
  canPress,
  canProceed,
  paused = false,
  modelLoading = false,
  modelFromFallbackMemory = false,
  modelId = "",
  onSend,
}: {
  text: string;
  attachments: ComposerAttachments;
  recheck: { check: () => StartVerdict; cancel: () => void };
  needsRecheck: boolean;
  canPress: boolean;
  canProceed: boolean;
  paused?: boolean;
  /** True while a fallback account's starting model is still being resolved; holds the press like an upload. */
  modelLoading?: boolean;
  /** True when `modelId` came from fallback account memory (last-run or local list). */
  modelFromFallbackMemory?: boolean;
  /** Model id currently displayed on screen; if it changes after waiting, the hold cancels without sending. */
  modelId?: string;
  onSend: (payload: PressedStartPayload) => void;
}) {
  const [pressed, setPressed] = useState<{ text: string; keys: string[]; model: string; waitedModel: boolean } | null>(null);
  const [noRoom, setNoRoom] = useState<string[]>([]);

  const drop = () => {
    setPressed(null);
    recheck.cancel();
  };

  const press = () => {
    setNoRoom([]);
    if (!canPress || attachments.anyFailed) return;
    setPressed({ text, keys: attachments.attachments.map((a) => a.key), model: modelId, waitedModel: false });
  };

  const putBack = (held: ComposerAttachment[]) => {
    // Never `null` here: a new session's draft is this composer's alone.
    const dropped = attachments.putBack(held) ?? [];
    if (dropped.length) setNoRoom(dropped.map((a) => a.name));
    else setNoRoom([]);
  };

  useEffect(() => {
    if (pressed === null || paused) return;
    const held = attachments.attachments.filter((a) => pressed.keys.includes(a.key));
    const textCleared = !!pressed.text.trim() && !text.trim();
    if (!canProceed || textCleared || held.length < pressed.keys.length || held.some((a) => a.status === "error")) {
      drop();
      return;
    }
    if (held.some((a) => a.status === "uploading")) return;
    if (modelLoading) {
      if (!pressed.waitedModel) setPressed({ ...pressed, waitedModel: true });
      return;
    }
    if ((pressed.waitedModel || modelFromFallbackMemory) && pressed.model !== modelId) {
      drop();
      return;
    }
    let unplaced = false;
    if (needsRecheck) {
      const verdict = recheck.check();
      if (verdict === "wait") return;
      unplaced = verdict === "unplaced";
    } else {
      recheck.cancel();
    }
    setPressed(null);
    const { images, files } = attachmentPaths(held);
    onSend({ text: pressed.text, keys: pressed.keys, held, images, files, unplaced });
  });

  return {
    sendQueued: pressed !== null,
    noRoom,
    press,
    drop,
    putBack,
  };
}

/** Shared attachment rollback and failed-upload notices shown above the composer. */
export function AttachmentNotices({
  noRoom,
  attachments,
}: {
  noRoom: string[];
  attachments: Pick<ComposerAttachments, "anyFailed" | "attachments">;
}) {
  const { t } = useTranslation();
  return (
    <>
      {noRoom.length > 0 && (
        <Notice signal="warn">
          <span data-attachments-dropped="">
            {t("no room beside the returned message's attachments (at most {{max}}), so these were taken out: {{names}}", {
              max: MAX_ATTACHMENTS,
              names: noRoom.join(", "),
            })}
          </span>
        </Notice>
      )}
      {attachments.anyFailed && (
        <Notice signal="failed">
          {attachments.attachments.find((a) => a.error)?.error ?? t("upload failed")} — {t("remove the failed attachment to send")}
        </Notice>
      )}
    </>
  );
}
