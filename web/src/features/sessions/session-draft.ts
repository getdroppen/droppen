import type { StoredAttachment } from "@/features/sessions/composer-box";
import type { SessionRef } from "@/lib/machines/key";
import { machineStorageKey } from "@/lib/machines/storage";
import { registerUnsavedState } from "@/lib/unsaved-state";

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
let releasePendingDraftGuard: (() => void) | null = null;
let lifecycleArmed = false;
let revisionSequence = 0;

function syncPendingDraftGuard(): void {
  if (pendingWrites.size > 0 && releasePendingDraftGuard === null) {
    releasePendingDraftGuard = registerUnsavedState("session-draft-flush", () => pendingWrites.size > 0);
  } else if (pendingWrites.size === 0 && releasePendingDraftGuard !== null) {
    releasePendingDraftGuard();
    releasePendingDraftGuard = null;
  }
}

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
  syncPendingDraftGuard();
  disarmLifecycleFlushIfIdle();
}

/** What a session's draft is kept under on its machine (`lib/machines/storage.ts`). */
const draftName = (session: SessionRef) => `draft.${session.source}.${session.id}`;

/** The storage key of a session's draft: `rh.draft.<source>.<id>` on the local machine, as it always was. */
export function sessionDraftKey(session: SessionRef): string {
  return machineStorageKey(session.machine, draftName(session));
}

/** Flush any pending debounced write and return {@link sessionDraftKey}. */
export function claimSessionDraft(_storage: DraftStorage | null, session: SessionRef): string {
  const key = sessionDraftKey(session);
  flushSessionDraft(key);
  return key;
}

export function readSessionDraftSnapshot(
  storage: DraftStorage | null,
  key: string,
): SessionDraftSnapshot {
  const pending = pendingWrites.get(key);
  if (pending && pending.storage === storage) {
    return pending.attachments
      ? { text: pending.value, attachments: pending.attachments }
      : { text: pending.value };
  }
  if (!storage) return { text: "" };
  try {
    const decoded = decodeSessionDraft(storage.getItem(key));
    return decoded.attachments ? { text: decoded.text, attachments: decoded.attachments } : { text: decoded.text };
  } catch {
    return { text: "" };
  }
}

export function writeSessionDraft(
  storage: DraftStorage | null,
  key: string,
  value: string,
  attachments?: readonly StoredAttachment[],
  options?: { sender?: object },
): void {
  cancelPendingWrite(key);
  const ready = attachments && attachments.length > 0 ? [...attachments] : undefined;
  if (storage) commitSessionDraft(storage, key, value, ready);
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
  storage: DraftStorage | null,
  key: string,
  value: string,
  attachments?: readonly StoredAttachment[],
  options?: { delayMs?: number; sender?: object },
): void {
  const ready = attachments && attachments.length > 0 ? [...attachments] : undefined;
  if (!storage) {
    notifySessionDraft(key, ready ? { text: value, attachments: ready } : { text: value }, options?.sender);
    return;
  }
  const delayMs = options?.delayMs ?? DRAFT_WRITE_DEBOUNCE_MS;
  const existing = pendingWrites.get(key);
  if (existing) clearTimeout(existing.timer);
  const timer = setTimeout(() => {
    const current = pendingWrites.get(key);
    if (!current || current.timer !== timer) return;
    pendingWrites.delete(key);
    commitSessionDraft(current.storage, current.key, current.value, current.attachments);
    syncPendingDraftGuard();
    disarmLifecycleFlushIfIdle();
  }, delayMs);
  pendingWrites.set(key, { storage, key, value, attachments: ready, timer });
  syncPendingDraftGuard();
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
    syncPendingDraftGuard();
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
  syncPendingDraftGuard();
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
