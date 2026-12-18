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
 * the last one has gone (a microtask later: StrictMode's replayed mount keeps
 * it): the stored draft is written from it, so the next one reads it back.
 */
import type { StoredAttachment } from "./composer-box";

export interface DraftAttachments {
  /** The uploaded attachments, in the order they were added. */
  ready(): readonly StoredAttachment[];
  /** Places taken: the uploaded ones and the uploads still going in any composer of the draft. */
  count(): number;
  /** An upload landed; one already there (by path) is not added twice. */
  add(attachment: StoredAttachment): void;
  /** Put back in front of the others: a refused message's attachments, there first. */
  restore(attachments: readonly StoredAttachment[]): void;
  /** These are gone: removed, or taken by a message. */
  remove(paths: readonly string[]): void;
  /** Hold `n` places for uploads under way; the call returned gives one back. */
  reserve(n: number): () => void;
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

function changed(entry: Entry) {
  for (const listener of [...entry.listeners]) listener();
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
      changed(it);
    },
    restore: (attachments) => {
      const back = attachments.filter((a, i) => attachments.findIndex((b) => b.path === a.path) === i);
      it.ready = [...back, ...it.ready.filter((a) => !back.some((b) => b.path === a.path))];
      changed(it);
    },
    remove: (paths) => {
      const next = it.ready.filter((a) => !paths.includes(a.path));
      if (next.length === it.ready.length) return;
      it.ready = next;
      changed(it);
    },
    reserve: (n) => {
      it.reserved += n;
      let left = n;
      return () => {
        if (left === 0) return;
        left--;
        it.reserved--;
      };
    },
    subscribe: (listener) => {
      it.listeners.add(listener);
      it.holders++;
      return () => {
        it.listeners.delete(listener);
        it.holders--;
        queueMicrotask(() => {
          if (it.holders === 0 && it.reserved === 0 && entries.get(key) === it) entries.delete(key);
        });
      };
    },
  };
}
