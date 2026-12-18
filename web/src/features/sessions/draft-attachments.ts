/**
 * A session draft's uploaded attachments, one set for every composer of the
 * draft: a session open in two panes is one draft.
 *
 * Each composer used to keep its own list and copy the other's over it as
 * the draft synced — the whole list, as the other pane last wrote it. Two
 * uploads landing in the same moment, one in each pane, or one landing while
 * the other pane's keystroke was on its way, and the copy wiped one of them
 * out, with nothing on screen to say so. Here an attachment is added and
 * removed by itself, by its path on the device, and every composer of the
 * draft draws the one set. A composer's own uploads still going, and the ones
 * that failed, stay its own.
 *
 * The set also counts the uploads still going in every pane (`reserve`), so
 * the cap on a message ([`MAX_ATTACHMENTS`]) holds across them: two panes at
 * nineteen cannot make twenty-one.
 *
 * Seeded from the stored draft by the first composer to ask, and let go once
 * the last one has gone, no upload of it is still going and no send of it is
 * out (a microtask later: StrictMode's replayed mount keeps it): the stored
 * draft is written from it, so the next one reads it back. Checked again each
 * time one of those ends: an upload landing after the last pane closed used to
 * leave the set held for good, and a pane opened later drew that copy.
 *
 * While no composer draws it, a change is written to the stored draft here,
 * the text as it is stored: an upload that lands then, or a refused message's
 * attachments put back, are not lost to the next reload. A send out holds the
 * set (`hold`): a pane opened again before it settles draws the one its
 * refusal is put back into.
 */
import { safeLocalStorage } from "@/lib/storage";
import type { StoredAttachment } from "./composer-box";
import { readSessionDraftSnapshot, writeSessionDraft } from "./session-draft";

export interface DraftAttachments {
  /** The uploaded attachments, in the order they were added. */
  ready(): readonly StoredAttachment[];
  /** Places taken: the uploaded ones and the uploads still going in any composer of the draft. */
  count(): number;
  /** An upload landed; one already there (by path) is not added twice. */
  add(attachment: StoredAttachment): void;
  /**
   * Whether `attachments` put back would leave the draft at most `max`: counted
   * on the set as it is now — what every pane has landed (drawn or not yet,
   * written down or not yet), these, and every upload still going.
   */
  fits(attachments: readonly StoredAttachment[], max: number): boolean;
  /** Put back in front of the others: a refused message's attachments, there first. */
  restore(attachments: readonly StoredAttachment[]): void;
  /** These are gone: removed, or taken by a message. */
  remove(paths: readonly string[]): void;
  /** Hold a place for an upload under way; the call returned gives it back (once, however often it is called). */
  reserve(): () => void;
  /** Keep the set while a send of it is out; the call returned lets go (once). */
  hold(): () => void;
  /** Hear of every change; the call returned stops it. */
  subscribe(listener: () => void): () => void;
}

interface Entry {
  ready: StoredAttachment[];
  reserved: number;
  holders: number;
  listeners: Set<() => void>;
}

const entries = new Map<string, Entry>();

function changed(key: string, entry: Entry) {
  for (const listener of [...entry.listeners]) listener();
  if (entry.listeners.size > 0) return;
  try {
    const storage = safeLocalStorage();
    writeSessionDraft(storage, key, readSessionDraftSnapshot(storage, key).text, entry.ready);
  } catch {
    // storage unavailable: the set still holds it for this page
  }
}

function letGoLater(key: string, entry: Entry) {
  queueMicrotask(() => {
    if (entry.holders === 0 && entry.reserved === 0 && entries.get(key) === entry) entries.delete(key);
  });
}

/** `run`, the first time the call returned is made. */
function once(run: () => void): () => void {
  let done = false;
  return () => {
    if (done) return;
    done = true;
    run();
  };
}

/** The shared set for the draft at `key`, seeded with `seed()` if no composer holds it yet. */
export function draftAttachments(key: string, seed: () => readonly StoredAttachment[]): DraftAttachments {
  let entry = entries.get(key);
  if (!entry) {
    entry = { ready: [...seed()], reserved: 0, holders: 0, listeners: new Set() };
    entries.set(key, entry);
  }
  const it = entry;
  return {
    ready: () => it.ready,
    count: () => it.ready.length + it.reserved,
    add: (attachment) => {
      if (it.ready.some((a) => a.path === attachment.path)) return;
      it.ready = [...it.ready, attachment];
      changed(key, it);
    },
    fits: (attachments, max) =>
      new Set([...attachments, ...it.ready].map((a) => a.path)).size + it.reserved <= max,
    restore: (attachments) => {
      const back = attachments.filter((a, i) => attachments.findIndex((b) => b.path === a.path) === i);
      it.ready = [...back, ...it.ready.filter((a) => !back.some((b) => b.path === a.path))];
      changed(key, it);
    },
    remove: (paths) => {
      const next = it.ready.filter((a) => !paths.includes(a.path));
      if (next.length === it.ready.length) return;
      it.ready = next;
      changed(key, it);
    },
    reserve: () => {
      it.reserved++;
      return once(() => {
        it.reserved--;
        letGoLater(key, it);
      });
    },
    hold: () => {
      it.holders++;
      return once(() => {
        it.holders--;
        letGoLater(key, it);
      });
    },
    subscribe: (listener) => {
      it.listeners.add(listener);
      it.holders++;
      return () => {
        it.listeners.delete(listener);
        it.holders--;
        letGoLater(key, it);
      };
    },
  };
}
