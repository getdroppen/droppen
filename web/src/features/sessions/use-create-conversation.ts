import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError } from "@/api/errors";
import type { components } from "@/api/schema";
import { useGlobalFeedSelector, type GlobalFeedState } from "@/app/global-feed";
import { stashPendingMessage } from "@/features/chat/pending-message";
import { resolveModel } from "./composer-controls";
import { markOwnDefaultSession } from "./model-continuity";
import {
  canCreateConversation,
  creationAttempt,
  creationRequest,
  resolveCreatedSession,
  withStartedPermission,
  type CreationAttempt,
  type NewConversation,
  type SessionSource,
} from "./new-session-flow";
import { newClientMessageId } from "./send-receipts";
import { useApi, useMachine } from "@/lib/machines/context";
import { useMachineNavigate } from "@/app/machine-route";
import { mq } from "@/lib/machines/query";
import { registerUnsavedState } from "@/lib/unsaved-state";

type ComposerPrefs = components["schemas"]["ComposerPrefs"];
type ModelList = components["schemas"]["ModelList"];

/**
 * Promote `model` to index 0 of a cached Claude `fallback` model list so
 * another new session or chat opened within the 5-minute query cache window
 * stays on that model. Reuses `resolveModel` for sendability validation and
 * tier effort inheritance; non-fallback lists (`cache`, `account_env`) and
 * unsendable ids are returned untouched.
 */
export function promoteFallbackModelList(list: ModelList | undefined, model: string): ModelList | undefined {
  if (!list || list.source !== "fallback" || list.models.length === 0) return list;
  const trimmed = model.trim();
  if (!trimmed) return list;
  const idx = list.models.findIndex((entry) => entry.id === trimmed);
  if (idx === 0) return list;
  if (idx > 0) {
    const chosen = list.models[idx]!;
    return { ...list, models: [chosen, ...list.models.slice(0, idx), ...list.models.slice(idx + 1)] };
  }
  const resolved = resolveModel(list.models, trimmed, "claude", { preserveExact: true });
  if (!resolved.custom) return list;
  return { ...list, models: [resolved.active, ...list.models] };
}

/** What the server accepted: the request as it was sent, the id it answered, and the message id it went under. */
export interface AcceptedConversation {
  submitted: NewConversation;
  id: string;
  clientMessageId: string;
}

export interface CreateConversationOptions {
  /**
   * The attempt a start that may already have reached the server went under —
   * kept by the caller across a reload (the new-session draft), so pressing
   * send again after one is answered with the session it started.
   */
  attempt?: CreationAttempt | null;
  /** The attempt in force changed: a new request, or a start that went through (`null`). */
  onAttempt?: (attempt: CreationAttempt | null) => void;
}

/**
 * How long a started CLI conversation may take to show up before the view says
 * it is still starting. It is only a word to the user: the wait goes on.
 */
const DISCOVERY_PATIENCE_MS = 15_000;
let discoveryPatienceMs = DISCOVERY_PATIENCE_MS;

/** For the render tests: a shorter patience, or `null` for the real one. */
export function setDiscoveryPatienceForTests(ms: number | null): void {
  discoveryPatienceMs = ms ?? DISCOVERY_PATIENCE_MS;
}

/** A conversation the server started, as this page waits to see it listed. */
export interface StartedConversation {
  kind: "session" | "chat";
  source: SessionSource;
  id: string;
}

/** Both CLI surfaces wait for discovery; API chats exist as soon as POST returns. */
export function useCreateConversation(
  input: NewConversation,
  onAccepted: (accepted: AcceptedConversation) => void,
  onCreated?: (source: SessionSource, id: string) => void,
  options: CreateConversationOptions = {},
) {
  const api = useApi();
  const machine = useMachine();
  const navigate = useMachineNavigate();
  const queryClient = useQueryClient();
  const [pending, setPending] = useState<StartedConversation | null>(null);
  // Past the patience, and still not listed. The server *did* start it, so
  // nothing is put back to be sent again: the wait goes on (and opens it the
  // moment it appears), and the view says so, with a way to open it now.
  const [slow, setSlow] = useState(false);
  const sessions = useGlobalFeedSelector(useCallback(
    (state: GlobalFeedState) => pending?.kind === "session" ? state.sessions : null,
    [pending?.kind],
  ));
  const { data: chats } = useQuery({
    queryKey: mq(machine, "chats"),
    queryFn: async () => {
      const res = await api.GET("/api/chats");
      if (!res.data) throw new Error("cannot load chats");
      return res.data.chats;
    },
    enabled: pending?.kind === "chat",
    // Asked less often once it is late: it is still asked.
    refetchInterval: pending?.kind === "chat" ? (slow ? 2_000 : 500) : false,
  });

  const open = useCallback((started: StartedConversation) => {
    setPending(null);
    setSlow(false);
    if (started.kind === "chat") {
      void navigate({ to: started.source === "claude" ? "/chat/claude/$id" : "/chat/codex/$id", params: { id: started.id } });
    } else if (onCreated) {
      onCreated(started.source, started.id);
    } else {
      void navigate({ to: "/sessions/$source/$id", params: { source: started.source, id: started.id } });
    }
  }, [navigate, onCreated]);

  useEffect(() => {
    const available = pending?.kind === "chat"
      ? chats?.flatMap((chat) => chat.kind === "api" ? [] : [{ source: chat.kind, id: chat.id }]) ?? null
      : sessions;
    if (pending && resolveCreatedSession(pending, available)) open(pending);
  }, [pending, sessions, chats, open]);

  useEffect(() => {
    if (!pending) return;
    const timer = setTimeout(() => setSlow(true), discoveryPatienceMs);
    return () => clearTimeout(timer);
  }, [pending]);

  // Kept across retries of the same request, so a start whose answer was lost
  // is answered with the session it made instead of making a second one.
  const attempt = useRef<CreationAttempt | null>(options.attempt ?? null);
  const onAttempt = useRef(options.onAttempt);
  onAttempt.current = options.onAttempt;
  const mutation = useMutation({
    // `override`: the request as the caller assembled it at the moment of
    // sending (a composer whose attachments just finished uploading), rather
    // than whatever the last render handed this hook.
    mutationFn: async (override: NewConversation | void) => {
      // Capture the submitted settings/text, not whatever the form shows when POST finishes.
      const submitted = override ?? input;
      const release = registerUnsavedState(submitted.kind === "chat" ? "chat-home-draft" : "new-session-draft");
      try {
        const next = creationAttempt(attempt.current, submitted, newClientMessageId);
        if (next !== attempt.current) onAttempt.current?.(next);
        attempt.current = next;
        const request = creationRequest(submitted, next.clientMessageId);
        const res = request.path === "/api/sessions/new"
          ? await api.POST(request.path, { body: request.body })
          : await api.POST(request.path, { body: request.body });
        // An ApiError, so a refusal with a reason of its own (an attachment no
        // longer on the device) reads as that reason, not as its bare token.
        if (res.error) throw new ApiError(res.error);
        if (!res.data.id) throw new Error("created conversation has no id");
        return { submitted, id: res.data.id, clientMessageId: next.clientMessageId };
      } finally {
        release();
      }
    },
    onSuccess: (accepted) => {
      const { submitted, id } = accepted;
      // Started: the next start is a new session.
      attempt.current = null;
      onAttempt.current?.(null);
      // The server recorded the start's permission on the session's own row;
      // put the same row in this page's cache before the session opens, so its
      // composer shows — and sends — that mode rather than the CLI default
      // while its first prefs refetch is still in flight.
      if (submitted.kind === "session") {
        const { source, permission } = submitted;
        if (permission) {
          queryClient.setQueryData<ComposerPrefs>(mq(machine, "composer-prefs"), (old) =>
            withStartedPermission(old, source, id, permission),
          );
        }
      }
      if (submitted.source === "claude") {
        if (submitted.model) {
          const accountId = submitted.accountId ?? submitted.fallbackCacheAccountId ?? null;
          if (accountId) {
            queryClient.setQueryData<ModelList>(mq(machine, "models", "claude", accountId), (old) =>
              promoteFallbackModelList(old, submitted.model),
            );
          }
        } else {
          markOwnDefaultSession(machine, id);
        }
      }
      if (submitted.kind === "chat") void queryClient.invalidateQueries({ queryKey: mq(machine, "chats") });
      if (submitted.source === "api") {
        stashPendingMessage(machine, id, submitted.text.trim());
        void navigate({ to: "/chat/api/$id", params: { id } });
      } else {
        setSlow(false);
        setPending({ kind: submitted.kind, source: submitted.source, id });
      }
      onAccepted(accepted);
    },
  });
  // Still pending while it is late: the start went through, and a second press
  // would be a second conversation.
  const isPending = mutation.isPending || pending !== null;
  const stalled = slow ? pending : null;
  const openStalled = useCallback(() => {
    if (pending) open(pending);
  }, [pending, open]);
  return { ...mutation, isPending, stalled, openStalled, canStart: canCreateConversation(input, isPending) };
}
