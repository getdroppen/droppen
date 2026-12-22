/**
 * Per-(machine, chatId) store for API chat drafts and active streaming turns.
 *
 * Lives above the view tree so responsive breakpoint remounts (crossing 768px)
 * and pane split/close remounts neither drop unsent drafts nor abort an
 * in-flight reply. Streaming chunks accumulate in memory and only wake mounted
 * views that are currently visible (`usePaneVisible`), letting hidden panes
 * catch up in a single render when shown again.
 */
import type { QueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useRef, useSyncExternalStore } from "react";
import { authHeader, noteUnauthorized } from "@/lib/auth";
import type { MachineKey } from "@/lib/machines/key";
import { mq } from "@/lib/machines/query";
import { transportFor } from "@/lib/machines/registry";
import { registerUnsavedState } from "@/lib/unsaved-state";

interface StreamEvent {
  type: "delta" | "done" | "error";
  text?: string;
  content?: string;
  error?: string;
}

export interface ApiChatStreamSnapshot {
  readonly streaming: string | null;
  readonly pendingUser: string | null;
  readonly pendingBaseLen: number | null;
  readonly sendError: string | null;
  readonly busy: boolean;
}

const IDLE_STREAM: ApiChatStreamSnapshot = {
  streaming: null,
  pendingUser: null,
  pendingBaseLen: null,
  sendError: null,
  busy: false,
};

/** Throttle interval for committing incoming SSE deltas to visible views. */
const STREAM_FLUSH_MS = 50;

interface ApiChatEntry {
  draft: string;
  streaming: string | null;
  pendingUser: string | null;
  pendingBaseLen: number | null;
  sendError: string | null;
  busy: boolean;
  dirty: boolean;
  snapshot: ApiChatStreamSnapshot;
  paintedFirst: boolean;
  abort: AbortController | null;
  flushTimer: ReturnType<typeof setTimeout> | null;
  queryClient: QueryClient | null;
  releaseUnsaved: (() => void) | null;
  draftListeners: Set<() => void>;
  visibleListeners: Set<() => void>;
}

const entries = new Map<string, ApiChatEntry>();

function chatKey(machine: MachineKey, id: string): string {
  return `${machine}\0${id}`;
}

function getOrCreateEntry(key: string): ApiChatEntry {
  let entry = entries.get(key);
  if (!entry) {
    entry = {
      draft: "",
      streaming: null,
      pendingUser: null,
      pendingBaseLen: null,
      sendError: null,
      busy: false,
      dirty: false,
      snapshot: IDLE_STREAM,
      paintedFirst: false,
      abort: null,
      flushTimer: null,
      queryClient: null,
      releaseUnsaved: null,
      draftListeners: new Set(),
      visibleListeners: new Set(),
    };
    entries.set(key, entry);
  }
  return entry;
}

function maybePrune(key: string, entry: ApiChatEntry): void {
  if (
    !entry.busy &&
    entry.draft === "" &&
    entry.streaming === null &&
    entry.pendingUser === null &&
    entry.sendError === null &&
    entry.draftListeners.size === 0 &&
    entry.visibleListeners.size === 0
  ) {
    entries.delete(key);
  }
}

function snapshotOf(entry: ApiChatEntry | undefined): ApiChatStreamSnapshot {
  if (!entry) return IDLE_STREAM;
  if (entry.dirty) {
    entry.snapshot =
      !entry.busy &&
      entry.streaming === null &&
      entry.pendingUser === null &&
      entry.pendingBaseLen === null &&
      entry.sendError === null
        ? IDLE_STREAM
        : {
            streaming: entry.streaming,
            pendingUser: entry.pendingUser,
            pendingBaseLen: entry.pendingBaseLen,
            sendError: entry.sendError,
            busy: entry.busy,
          };
    entry.dirty = false;
  }
  return entry.snapshot;
}

function notifyDraft(entry: ApiChatEntry): void {
  for (const listener of [...entry.draftListeners]) listener();
}

function flushVisible(entry: ApiChatEntry): void {
  if (entry.flushTimer !== null) {
    clearTimeout(entry.flushTimer);
    entry.flushTimer = null;
  }
  if (entry.visibleListeners.size === 0) return;
  for (const listener of [...entry.visibleListeners]) listener();
}

/** POST the message to `machine`'s chat `id` and feed SSE deltas to the callback; resolves when done. */
async function streamTurn(
  machine: MachineKey,
  id: string,
  text: string,
  onDelta: (t: string) => void,
  signal?: AbortSignal,
): Promise<{ error: string | null }> {
  const res = await transportFor(machine).fetch(
    new Request(`/api/api-chats/${id}/message`, {
      method: "POST",
      // A streaming response, so this cannot go through the typed client: the
      // bearer token and the 401 handling its middleware does are by hand.
      headers: { "content-type": "application/json", ...authHeader() },
      body: JSON.stringify({ text }),
      signal,
    }),
  );
  if (res.status === 401) noteUnauthorized(`/api/api-chats/${id}/message`);
  if (!res.ok || !res.body) {
    const body = (await res.text().catch(() => "")).slice(0, 200);
    return { error: `HTTP ${res.status}${body ? ` — ${body}` : ""}` };
  }
  const reader = res.body.getReader();
  const onAbort = () => {
    void reader.cancel().catch(() => undefined);
  };
  signal?.addEventListener("abort", onAbort, { once: true });
  const decoder = new TextDecoder();
  let buffer = "";
  let error: string | null = null;
  try {
    for (;;) {
      if (signal?.aborted) break;
      const { done, value } = await reader.read();
      if (done || signal?.aborted) break;
      buffer += decoder.decode(value, { stream: true });
      const lines = buffer.split("\n");
      buffer = lines.pop() ?? "";
      for (const line of lines) {
        if (!line.startsWith("data:")) continue;
        try {
          const evt = JSON.parse(line.slice(5).trim()) as StreamEvent;
          if (evt.type === "delta" && evt.text) onDelta(evt.text);
          if (evt.type === "error") error = evt.error ?? "chat request failed";
        } catch {
          // partial line; ignored
        }
      }
    }
  } finally {
    signal?.removeEventListener("abort", onAbort);
  }
  return { error };
}

export function getApiChatDraft(machine: MachineKey, id: string): string {
  return entries.get(chatKey(machine, id))?.draft ?? "";
}

export function setApiChatDraft(machine: MachineKey, id: string, text: string): void {
  const key = chatKey(machine, id);
  const existing = entries.get(key);
  if (!existing && text === "") return;
  const entry = existing ?? getOrCreateEntry(key);
  if (entry.draft === text) return;
  entry.draft = text;
  notifyDraft(entry);
  maybePrune(key, entry);
}

/** Start a streaming turn for `(machine, id)` if one is not already running. */
export function startApiChatTurn({
  machine,
  id,
  text,
  baseLen,
  queryClient,
}: {
  machine: MachineKey;
  id: string;
  text: string;
  baseLen: number;
  queryClient: QueryClient;
}): void {
  const key = chatKey(machine, id);
  const entry = getOrCreateEntry(key);
  if (entry.busy) return;

  const controller = new AbortController();
  entry.busy = true;
  entry.abort = controller;
  entry.queryClient = queryClient;
  entry.sendError = null;
  entry.pendingBaseLen = baseLen;
  entry.pendingUser = text;
  entry.streaming = "";
  entry.paintedFirst = false;
  entry.dirty = true;
  entry.releaseUnsaved?.();
  entry.releaseUnsaved = registerUnsavedState("streaming-reply");
  flushVisible(entry);

  void (async () => {
    const { error } = await streamTurn(
      machine,
      id,
      text,
      (delta) => {
        if (controller.signal.aborted) return;
        entry.streaming = (entry.streaming ?? "") + delta;
        entry.dirty = true;
        if (entry.visibleListeners.size === 0) return;
        if (!entry.paintedFirst) {
          // Paint the first token immediately (0ms added TTFT), then throttle
          // subsequent chunks so rapid SSE streams coalesce cleanly.
          entry.paintedFirst = true;
          flushVisible(entry);
          return;
        }
        if (entry.flushTimer === null) {
          entry.flushTimer = setTimeout(() => flushVisible(entry), STREAM_FLUSH_MS);
        }
      },
      controller.signal,
    ).catch((e: Error) => ({ error: controller.signal.aborted ? null : e.message }));

    // Always flush the complete final text immediately when the stream ends,
    // before waiting on query invalidation.
    flushVisible(entry);

    const qc = entry.queryClient;
    if (qc && !controller.signal.aborted) {
      await qc.invalidateQueries({ queryKey: mq(machine, "api-chat", id) });
      await qc.invalidateQueries({ queryKey: mq(machine, "chats") });
    }

    entry.releaseUnsaved?.();
    entry.releaseUnsaved = null;
    if (entry.abort === controller) entry.abort = null;
    if (controller.signal.aborted) {
      entry.busy = false;
      maybePrune(key, entry);
      return;
    }

    entry.streaming = null;
    entry.pendingUser = null;
    entry.pendingBaseLen = null;
    entry.sendError = error;
    entry.busy = false;
    entry.dirty = true;
    flushVisible(entry);
    maybePrune(key, entry);
  })();
}

/** Discard draft and abort any running stream for a deleted API chat. */
export function clearApiChat(machine: MachineKey, id: string): void {
  const key = chatKey(machine, id);
  const entry = entries.get(key);
  if (!entry) return;
  if (entry.flushTimer !== null) {
    clearTimeout(entry.flushTimer);
    entry.flushTimer = null;
  }
  entry.abort?.abort();
  entry.abort = null;
  entry.releaseUnsaved?.();
  entry.releaseUnsaved = null;
  entry.draft = "";
  entry.streaming = null;
  entry.pendingUser = null;
  entry.pendingBaseLen = null;
  entry.sendError = null;
  entry.busy = false;
  entry.dirty = true;
  notifyDraft(entry);
  flushVisible(entry);
  maybePrune(key, entry);
}

/** Subscribe to the draft text of `(machine, id)`. */
export function useApiChatDraft(machine: MachineKey, id: string): [string, (next: string) => void] {
  const key = chatKey(machine, id);
  const subscribe = useCallback(
    (onStoreChange: () => void) => {
      const entry = getOrCreateEntry(key);
      entry.draftListeners.add(onStoreChange);
      return () => {
        entry.draftListeners.delete(onStoreChange);
        maybePrune(key, entry);
      };
    },
    [key],
  );
  const getSnapshot = useCallback(() => entries.get(key)?.draft ?? "", [key]);
  const text = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
  const setText = useCallback((next: string) => setApiChatDraft(machine, id, next), [machine, id]);
  return [text, setText];
}

/**
 * Subscribe to the streaming turn state of `(machine, id)`.
 *
 * When `visible` is false, the hook does not register a wake listener and holds
 * its last snapshot so background SSE chunks trigger zero React commits; once
 * `visible` returns to true, `getSnapshot` reads the latest accumulated state
 * in a single commit.
 */
export function useApiChatStream(
  machine: MachineKey,
  id: string,
  visible: boolean,
  queryClient: QueryClient,
): ApiChatStreamSnapshot {
  const key = chatKey(machine, id);

  useEffect(() => {
    const entry = entries.get(key);
    if (entry) entry.queryClient = queryClient;
  }, [key, queryClient]);

  const subscribe = useCallback(
    (onStoreChange: () => void) => {
      if (!visible) return () => undefined;
      const entry = getOrCreateEntry(key);
      entry.queryClient = queryClient;
      entry.visibleListeners.add(onStoreChange);
      return () => {
        entry.visibleListeners.delete(onStoreChange);
        if (entry.visibleListeners.size === 0 && entry.flushTimer !== null) {
          clearTimeout(entry.flushTimer);
          entry.flushTimer = null;
        }
        maybePrune(key, entry);
      };
    },
    [key, visible, queryClient],
  );

  const frozenRef = useRef<{ key: string; snapshot: ApiChatStreamSnapshot }>({
    key,
    snapshot: snapshotOf(entries.get(key)),
  });

  const getSnapshot = useCallback(() => {
    if (visible || frozenRef.current.key !== key) {
      const next = snapshotOf(entries.get(key));
      frozenRef.current = { key, snapshot: next };
      return next;
    }
    return frozenRef.current.snapshot;
  }, [key, visible]);

  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
}

/** Reset all module-level API chat state between unit tests. */
export function resetApiChatStoreForTests(): void {
  for (const entry of entries.values()) {
    if (entry.flushTimer !== null) clearTimeout(entry.flushTimer);
    entry.abort?.abort();
    entry.releaseUnsaved?.();
  }
  entries.clear();
}
