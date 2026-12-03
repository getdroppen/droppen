import type { StoredAttachment } from "@/features/sessions/composer-box";
import type { SessionRef } from "@/lib/machines/key";
import { claimMachineItem, machineStorageKey } from "@/lib/machines/storage";

export interface DraftStorage {
  getItem: (key: string) => string | null;
  setItem: (key: string, value: string) => void;
  removeItem: (key: string) => void;
}

export interface SessionDraftSnapshot {
  text: string;
  attachments?: StoredAttachment[];
}

interface StoredSessionDraft {
  version: 1;
  text: string;
  attachments?: StoredAttachment[];
  revision: string;
}

type DraftListener = (snapshot: SessionDraftSnapshot) => void;
interface ListenerEntry {
  listener: DraftListener;
  sender?: object;
}

interface PendingDraftWrite {
  storage: DraftStorage;
  key: string;
  value: string;
  attachments?: StoredAttachment[];
  timer: ReturnType<typeof setTimeout>;
}

/** Default debounce delay for persisting typed draft text to storage. */
export const DRAFT_WRITE_DEBOUNCE_MS = 300;

const listeners = new Map<string, Set<ListenerEntry>>();
const pendingWrites = new Map<string, PendingDraftWrite>();
let lifecycleArmed = false;
let revisionSequence = 0;

function nextRevision(): string {
  revisionSequence += 1;
  return `${Date.now().toString(36)}-${revisionSequence.toString(36)}`;
}

interface DecodedSessionDraft {
  text: string;
  attachments?: StoredAttachment[];
  revision: string | null;
}

function readDraftAttachments(value: unknown): StoredAttachment[] | undefined {
  if (!Array.isArray(value)) return undefined;
  const out = value.flatMap((item: unknown) => {
    const { path, name, isImage } = (item ?? {}) as Record<string, unknown>;
    return typeof path === "string" && path && typeof name === "string" && typeof isImage === "boolean"
      ? [{ path, name, isImage }]
      : [];
  });
  return out.length > 0 ? out : undefined;
}

function decodeSessionDraft(raw: string | null): DecodedSessionDraft {
  if (raw === null) return { text: "", revision: null };
  try {
    const parsed = JSON.parse(raw) as Partial<StoredSessionDraft>;
    if (
      parsed.version === 1 &&
      typeof parsed.text === "string" &&
      typeof parsed.revision === "string"
    ) {
      const attachments = readDraftAttachments(parsed.attachments);
      return { text: parsed.text, ...(attachments ? { attachments } : {}), revision: parsed.revision };
    }
  } catch {
    // Drafts written before the versioned format were plain strings.
  }
  return { text: raw, revision: null };
}

function notifySessionDraft(key: string, snapshot: SessionDraftSnapshot, sender?: object): void {
  for (const entry of listeners.get(key) ?? []) {
    if (sender && entry.sender === sender) continue;
    entry.listener(snapshot);
  }
}

function commitSessionDraft(
  storage: DraftStorage,
  key: string,
  value: string,
  ready?: StoredAttachment[],
): void {
  try {
    if (value || ready) {
      const stored: StoredSessionDraft = {
        version: 1,
        text: value,
        ...(ready ? { attachments: ready } : {}),
        revision: nextRevision(),
      };
      storage.setItem(key, JSON.stringify(stored));
    } else {
      storage.removeItem(key);
    }
  } catch {
    // storage unavailable: callers keep their in-memory value
  }
}

function onLifecycleFlush(): void {
  flushSessionDraft();
}

function onVisibilityFlush(): void {
  if (typeof document !== "undefined" && document.visibilityState === "hidden") {
    flushSessionDraft();
  }
}

function armLifecycleFlush(): void {
  if (lifecycleArmed || typeof window === "undefined") return;
  lifecycleArmed = true;
  window.addEventListener("pagehide", onLifecycleFlush);
  window.addEventListener("beforeunload", onLifecycleFlush);
  if (typeof document !== "undefined") {
    document.addEventListener("visibilitychange", onVisibilityFlush);
  }
}

function disarmLifecycleFlushIfIdle(): void {
  if (!lifecycleArmed || pendingWrites.size > 0 || typeof window === "undefined") return;
  lifecycleArmed = false;
  window.removeEventListener("pagehide", onLifecycleFlush);
  window.removeEventListener("beforeunload", onLifecycleFlush);
  if (typeof document !== "undefined") {
    document.removeEventListener("visibilitychange", onVisibilityFlush);
  }
}

function cancelPendingWrite(key: string): void {
  const pending = pendingWrites.get(key);
  if (!pending) return;
  clearTimeout(pending.timer);
  pendingWrites.delete(key);
  disarmLifecycleFlushIfIdle();
}

/** What a session's draft is kept under on its machine (`lib/machines/storage.ts`). */
const draftName = (session: SessionRef) => `draft.${session.source}.${session.id}`;

/** The storage key of a session's draft: `rh.draft.<source>.<id>` on the local machine, as it always was. */
export function sessionDraftKey(session: SessionRef): string {
  return machineStorageKey(session.machine, draftName(session));
}

/**
 * When a stored draft was written, from its revision ({@link nextRevision}:
 * `<Date.now() base36>-<seq base36>`). The time is parsed rather than the
 * strings compared, since base36 strings of different lengths do not sort.
 * A draft with no revision — plain text, from before the versioned format —
 * is older than any with one, and one whose revision does not parse is older
 * than any whose does.
 */
function draftWrittenAt(raw: string): number {
  const { revision } = decodeSessionDraft(raw);
  if (revision === null) return -Infinity;
  const time = /^([0-9a-z]+)-[0-9a-z]+$/.exec(revision);
  return time ? parseInt(time[1]!, 36) : 0;
}

/**
 * The newer of the machine's draft (`mine`) and one under the key from before
 * machines had keys (`old`), when a claim finds both (`lib/machines/storage.ts`).
 *
 * Either can be the newer: this build writes straight to the key
 * {@link claimSessionDraft} returned, without claiming again, and a tab still on
 * an older build writes the old key. Both tabs are in one browser, so their
 * clocks agree. A tie stays the machine's. Writing an empty draft removes its
 * key ({@link writeSessionDraft}) rather than storing an empty one, so a draft
 * cleared after the move is not here to compare: an old key found then is text
 * an older tab wrote since, and it is kept.
 */
export function newerSessionDraft(mine: string, old: string): string {
  return draftWrittenAt(old) > draftWrittenAt(mine) ? old : mine;
}

/**
 * {@link sessionDraftKey}, after taking over a draft kept from before
 * machines had keys where that is this machine's to take (droppen.app),
 * keeping the newer of the two when the machine has one too.
 */
export function claimSessionDraft(storage: DraftStorage, session: SessionRef): string {
  flushSessionDraft(sessionDraftKey(session));
  return claimMachineItem(storage, session.machine, draftName(session), newerSessionDraft);
}

export function readSessionDraftSnapshot(
  storage: DraftStorage,
  key: string,
): SessionDraftSnapshot {
  const pending = pendingWrites.get(key);
  if (pending && pending.storage === storage) {
    return pending.attachments
      ? { text: pending.value, attachments: pending.attachments }
      : { text: pending.value };
  }
  try {
    const decoded = decodeSessionDraft(storage.getItem(key));
    return decoded.attachments ? { text: decoded.text, attachments: decoded.attachments } : { text: decoded.text };
  } catch {
    return { text: "" };
  }
}

export function writeSessionDraft(
  storage: DraftStorage,
  key: string,
  value: string,
  attachments?: readonly StoredAttachment[],
  options?: { sender?: object },
): void {
  cancelPendingWrite(key);
  const ready = attachments && attachments.length > 0 ? [...attachments] : undefined;
  commitSessionDraft(storage, key, value, ready);
  notifySessionDraft(key, ready ? { text: value, attachments: ready } : { text: value }, options?.sender);
}

/**
 * Debounced draft write for interactive typing: updates other mounted
 * subscribers for the same session immediately in memory while coalescing
 * synchronous `localStorage.setItem` + `JSON.stringify` I/O to idle periods.
 * Pending writes are flushed synchronously on `pagehide`, `beforeunload`,
 * `visibilitychange` (hidden), session switch/unmount, or explicit
 * {@link flushSessionDraft} / {@link writeSessionDraft}.
 */
export function scheduleSessionDraftWrite(
  storage: DraftStorage,
  key: string,
  value: string,
  attachments?: readonly StoredAttachment[],
  options?: { delayMs?: number; sender?: object },
): void {
  const ready = attachments && attachments.length > 0 ? [...attachments] : undefined;
  const delayMs = options?.delayMs ?? DRAFT_WRITE_DEBOUNCE_MS;
  const existing = pendingWrites.get(key);
  if (existing) clearTimeout(existing.timer);
  const timer = setTimeout(() => {
    const current = pendingWrites.get(key);
    if (!current || current.timer !== timer) return;
    pendingWrites.delete(key);
    commitSessionDraft(current.storage, current.key, current.value, current.attachments);
    disarmLifecycleFlushIfIdle();
  }, delayMs);
  pendingWrites.set(key, { storage, key, value, attachments: ready, timer });
  armLifecycleFlush();
  notifySessionDraft(key, ready ? { text: value, attachments: ready } : { text: value }, options?.sender);
}

/** Synchronously persist a pending debounced draft (or all pending drafts when `key` is omitted). */
export function flushSessionDraft(key?: string): void {
  if (key !== undefined) {
    const pending = pendingWrites.get(key);
    if (!pending) return;
    clearTimeout(pending.timer);
    pendingWrites.delete(key);
    commitSessionDraft(pending.storage, pending.key, pending.value, pending.attachments);
    disarmLifecycleFlushIfIdle();
    return;
  }
  if (pendingWrites.size === 0) return;
  const entries = [...pendingWrites.values()];
  pendingWrites.clear();
  for (const pending of entries) {
    clearTimeout(pending.timer);
    commitSessionDraft(pending.storage, pending.key, pending.value, pending.attachments);
  }
  disarmLifecycleFlushIfIdle();
}

export function subscribeSessionDraft(
  key: string,
  listener: DraftListener,
  sender?: object,
): () => void {
  const keyListeners = listeners.get(key) ?? new Set<ListenerEntry>();
  const entry: ListenerEntry = { listener, sender };
  keyListeners.add(entry);
  listeners.set(key, keyListeners);
  return () => {
    keyListeners.delete(entry);
    if (keyListeners.size === 0) listeners.delete(key);
  };
}
