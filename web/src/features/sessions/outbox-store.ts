/**
 * A session's outbox (`rh.queue.<source>.<id>`): one for every composer of the
 * session. A session open in two panes is one outbox.
 *
 * Each composer used to read the stored outbox once and keep its own copy,
 * written back whole on every change. A message taken back in one pane stayed
 * in the other's copy, and went once the session could take it; two panes
 * each queuing a message left the one written last, the other lost at the
 * next reload. Here every composer of the session reads and writes the one
 * list, and takes the one lock a send holds from the press until it settles
 * (`take`), so the head is sent by one of them, once.
 *
 * Read from storage by the first composer to ask, and let go once the last
 * one has gone and no send is out (a microtask later: StrictMode's replayed
 * mount keeps it). The list is written to storage on every change, so the
 * next one reads it back.
 */
import { useMemo, useSyncExternalStore } from "react";
import { safeLocalStorage } from "@/lib/storage";
import type { OutgoingMessage } from "./send-receipts";

export interface SessionOutbox {
  /** The outbox as of the last change, which a render may not have drawn yet. */
  current(): OutgoingMessage[];
  /** Replace it, here and in storage. */
  set(next: OutgoingMessage[]): void;
  /** Take the session's send lock: false when a composer of it has a send out. */
  take(): boolean;
  /** The send that took the lock has settled. */
  release(): void;
  /** Whether a send of the session is out, from any of its composers. */
  sending(): boolean;
  subscribe(listener: () => void): () => void;
}

interface Entry {
  value: OutgoingMessage[];
  locked: boolean;
  holders: number;
  listeners: Set<() => void>;
}

const entries = new Map<string, Entry>();

function letGoLater(key: string, entry: Entry) {
  queueMicrotask(() => {
    if (entry.holders === 0 && !entry.locked && entries.get(key) === entry) entries.delete(key);
  });
}

/** The outbox stored at `key`, read with `read()` if no composer holds it yet. */
export function sessionOutbox(key: string, read: () => OutgoingMessage[]): SessionOutbox {
  let entry = entries.get(key);
  if (!entry) {
    entry = { value: read(), locked: false, holders: 0, listeners: new Set() };
    entries.set(key, entry);
  }
  const it = entry;
  return {
    current: () => it.value,
    set: (next) => {
      it.value = next;
      try {
        safeLocalStorage()?.setItem(key, JSON.stringify(next));
      } catch {
        // storage unavailable: the queue still works for this page
      }
      for (const listener of [...it.listeners]) listener();
    },
    take: () => {
      if (it.locked) return false;
      it.locked = true;
      return true;
    },
    release: () => {
      it.locked = false;
      if (it.holders === 0) letGoLater(key, it);
    },
    sending: () => it.locked,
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

/**
 * {@link sessionOutbox} for a composer: the list to draw, and the outbox to
 * read (`current`, never a render behind) and write.
 */
export function useSessionOutbox(key: string, read: () => OutgoingMessage[]): [OutgoingMessage[], SessionOutbox] {
  // `read` is the key's own reader: a new one comes with a new key.
  const outbox = useMemo(() => sessionOutbox(key, read), [key]);
  const queue = useSyncExternalStore(outbox.subscribe, outbox.current, outbox.current);
  return [queue, outbox];
}
