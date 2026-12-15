/*
 * What the new-chat form (`chat-home.tsx`) keeps on this browser for a device,
 * as `/sessions/new` keeps its own (`features/sessions/new-session.ts`): the
 * form is built anew when the window crosses the phone breakpoint, on a
 * reload, and on coming back to it, and finds the message where it was left.
 */
import type { MachineKey } from "@/lib/machines/key";
import { readMachineItem, removeMachineItem, writeMachineItem, type KeyValueStorage } from "@/lib/machines/storage";
import type { StoredAttachment } from "@/features/sessions/composer-box";

export type ChatBackend = "claude" | "codex" | "api";

/**
 * The message typed and attached in the new-chat form, and the backend it was
 * written for, until a chat is started with it. The account and the api model
 * picked are not here: they follow the device's start rule and provider.
 */
export interface ChatHomeDraft {
  text: string;
  attachments: StoredAttachment[];
  backend: ChatBackend;
}

export const EMPTY_CHAT_HOME_DRAFT: ChatHomeDraft = { text: "", attachments: [], backend: "claude" };

/** The draft's name on its device (`rh.draft.new-chat` on the local one). */
const DRAFT = "draft.new-chat";

const isString = (value: unknown): value is string => typeof value === "string";
const isBackend = (value: unknown): value is ChatBackend => value === "claude" || value === "codex" || value === "api";

function readAttachments(value: unknown): StoredAttachment[] {
  if (!Array.isArray(value)) return [];
  return value.flatMap((a: unknown) => {
    const { path, name, isImage } = (a ?? {}) as Record<string, unknown>;
    return isString(path) && path && isString(name) && typeof isImage === "boolean" ? [{ path, name, isImage }] : [];
  });
}

/** A device's draft, or the empty one; anything unreadable in it is dropped, not trusted. */
export function readChatHomeDraft(storage: KeyValueStorage | null, machine: MachineKey): ChatHomeDraft {
  if (!storage) return EMPTY_CHAT_HOME_DRAFT;
  let raw: string | null;
  try {
    raw = readMachineItem(storage, machine, DRAFT);
  } catch {
    return EMPTY_CHAT_HOME_DRAFT;
  }
  if (!raw) return EMPTY_CHAT_HOME_DRAFT;
  try {
    const stored = JSON.parse(raw) as Record<string, unknown>;
    const backend = isBackend(stored.backend) ? stored.backend : "claude";
    return {
      text: isString(stored.text) ? stored.text : "",
      // The api backend takes text only: nothing attached is offered to it.
      attachments: backend === "api" ? [] : readAttachments(stored.attachments),
      backend,
    };
  } catch {
    return EMPTY_CHAT_HOME_DRAFT;
  }
}

/** Whether a draft holds no message: nothing typed, nothing attached. A backend picked alone is not one. */
export function isEmptyChatHomeDraft(draft: ChatHomeDraft): boolean {
  return !draft.text && draft.attachments.length === 0;
}

/** Keep `draft` as the device's; one with no message removes the key, so a sent or emptied draft leaves nothing behind. */
export function writeChatHomeDraft(storage: KeyValueStorage | null, machine: MachineKey, draft: ChatHomeDraft): void {
  if (!storage) return;
  try {
    if (isEmptyChatHomeDraft(draft)) removeMachineItem(storage, machine, DRAFT);
    else writeMachineItem(storage, machine, DRAFT, JSON.stringify(draft));
  } catch {
    // storage unavailable: the form still works, it only forgets when built anew
  }
}

/**
 * What the box holds once `sent` (the request's text, trimmed) went out: the
 * message leaves it, and anything written since the press stays. It is also
 * what the draft keeps while that start is on its way, so a form built anew
 * before the answer — or after a reload — never offers the same message to be
 * sent twice. `sent` null: nothing on its way, the text as it is.
 */
export function textAfterSend(text: string, sent: string | null): string {
  return sent !== null && text.trim() === sent ? "" : text;
}
