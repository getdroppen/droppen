/*
 * Resolves the starting model for a Claude account whose model list cannot be
 * read (`source: "fallback"`), without adding APIs or writing preferences:
 *
 * 1. The model this account last ran on this device (from active sessions +
 *    `composer-prefs` bulk snapshot / single-session GET supplement).
 * 2. If this account has never run (or no sendable model could be read), the
 *    first model from the local login's list (`GET /api/models?source=claude`)
 *    when that list is real (not `fallback`), preserving its concrete id and
 *    effort ladder just like an in-page carry.
 */
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useCallback, useMemo } from "react";
import type { components } from "@/api/schema";
import { useGlobalFeedSelector, type GlobalFeedState } from "@/app/global-feed";
import { useApi, useMachine } from "@/lib/machines/context";
import { mq } from "@/lib/machines/query";

type ComposerChoice = components["schemas"]["ComposerChoice"];
type ComposerPrefs = components["schemas"]["ComposerPrefs"];
type ModelInfo = components["schemas"]["ModelInfo"];
type SessionSummary = components["schemas"]["SessionSummary"];

/** `MODEL_PATTERN` in `drive/composer_prefs.rs`, and the same 100-char bound. */
const SENDABLE_MODEL = /^[A-Za-z0-9][\w.:-]*(?:\[[A-Za-z0-9]+\])?$/;

function isSendableModelId(id: string | null | undefined): id is string {
  return typeof id === "string" && id.length > 0 && id.length <= 100 && SENDABLE_MODEL.test(id);
}

/** Concrete sendable model id for a listed entry (matches `displayedModelId`). */
function concreteModelId(model: ModelInfo): string | null {
  if (isSendableModelId(model.label)) return model.label;
  return isSendableModelId(model.id) ? model.id : null;
}

/**
 * Maximum number of single-session `GET /api/composer-prefs/{source}/{id}`
 * lookups when recent sessions for an account are absent from the bulk cache.
 */
const MAX_SINGLE_PREFS_LOOKUPS = 5;

export type AccountSessionRow = Pick<SessionSummary, "id" | "source" | "accountId" | "updatedAt" | "createdAt"> & {
  archived?: boolean;
};

/**
 * Non-archived Claude sessions belonging to `accountId` on the current device,
 * newest `updatedAt` first. `accountId === null` matches only unbound local
 * login sessions and never mixes with gateway/managed accounts.
 */
export function accountSessionsFor(
  sessions: readonly AccountSessionRow[],
  accountId: string | null,
): AccountSessionRow[] {
  const target = accountId || null;
  const matches = sessions.filter(
    (s) => s.source === "claude" && s.archived !== true && (s.accountId || null) === target,
  );
  return matches.sort((a, b) =>
    b.updatedAt !== a.updatedAt
      ? b.updatedAt.localeCompare(a.updatedAt)
      : b.createdAt !== a.createdAt
        ? b.createdAt.localeCompare(a.createdAt)
        : b.id.localeCompare(a.id),
  );
}

export interface AccountLastModelResult {
  model: string | null;
  /** Optional model metadata (efforts/defaultEffort) when sourced from the local login's list. */
  template: ModelInfo | null;
  pending: boolean;
}

/**
 * Resolves the fallback starting model for a Claude account:
 * 1. The account's last-run session model on this device.
 * 2. Failing that, the local login's first listed model when its list is not
 *    fallback (only queried when step 1 finds no model).
 *
 * While `pending` is true the caller must not show or send `fable`. On error or
 * empty results, `pending` settles to false and `model` is `null`.
 */
export function useAccountLastModel({
  enabled,
  accountId,
  prefs,
  prefsPending,
  prefsFailed,
}: {
  enabled: boolean;
  accountId: string | null;
  prefs: ComposerPrefs | undefined;
  prefsPending: boolean;
  prefsFailed: boolean;
}): AccountLastModelResult {
  const api = useApi();
  const machine = useMachine();
  const queryClient = useQueryClient();

  const feedSessions = useGlobalFeedSelector(
    useCallback((state: GlobalFeedState) => (state.machine === machine ? state.sessions : null), [machine]),
  );

  // When the live websocket session list has not arrived yet (e.g. cold page
  // reload with cleared cache), fetch the device's Claude sessions via HTTP so
  // the last-run model resolves without waiting on the socket handshake.
  const sessionsQuery = useQuery({
    queryKey: mq(machine, "account-last-model-sessions", "claude"),
    queryFn: async () => {
      const res = await api.GET("/api/sessions", {
        params: { query: { source: "claude", scope: "all" } },
      });
      if (!res.data) throw new Error("cannot load sessions");
      return res.data.sessions;
    },
    enabled: enabled && !prefsFailed && feedSessions === null,
    staleTime: 30_000,
    retry: false,
  });

  const sessions = feedSessions ?? sessionsQuery.data ?? null;
  const sessionsPending = enabled && !prefsFailed && feedSessions === null && sessionsQuery.isPending;

  const candidates = useMemo(
    () => (enabled && sessions ? accountSessionsFor(sessions, accountId) : []),
    [enabled, sessions, accountId],
  );

  // Fast synchronous hit: the newest session for this account already has a
  // sendable model in the bulk `composer-prefs` snapshot.
  const newestBulkModel = useMemo(() => {
    if (!enabled || !prefs || candidates.length === 0) return null;
    const newest = candidates[0]!;
    const model = prefs.sessions[`claude/${newest.id}`]?.model;
    return isSendableModelId(model) ? model : null;
  }, [enabled, prefs, candidates]);

  const needsSingleLookup =
    enabled &&
    !prefsPending &&
    !prefsFailed &&
    prefs !== undefined &&
    !sessionsPending &&
    candidates.length > 0 &&
    newestBulkModel === null;

  const candidateKey = useMemo(
    () => candidates.slice(0, MAX_SINGLE_PREFS_LOOKUPS).map((c) => c.id).join(","),
    [candidates],
  );

  const singleQuery = useQuery({
    queryKey: mq(machine, "account-last-model", "claude", accountId ?? "__local__", candidateKey),
    queryFn: async (): Promise<string | null> => {
      let fetches = 0;
      for (const candidate of candidates) {
        const bulkModel = prefs?.sessions[`claude/${candidate.id}`]?.model;
        if (isSendableModelId(bulkModel)) return bulkModel;

        const cached = queryClient.getQueryData<ComposerChoice>(
          mq(machine, "composer-prefs-session", "claude", candidate.id),
        );
        if (cached !== undefined) {
          if (isSendableModelId(cached.model)) return cached.model;
          continue;
        }

        if (fetches >= MAX_SINGLE_PREFS_LOOKUPS) continue;
        fetches += 1;
        try {
          const res = await api.GET("/api/composer-prefs/{source}/{id}", {
            params: { path: { source: "claude", id: candidate.id } },
          });
          if (!res.data) return null;
          queryClient.setQueryData<ComposerChoice>(
            mq(machine, "composer-prefs-session", "claude", candidate.id),
            res.data,
          );
          if (isSendableModelId(res.data.model)) return res.data.model;
        } catch {
          return null;
        }
      }
      return null;
    },
    enabled: needsSingleLookup,
    staleTime: 60_000,
    retry: false,
  });

  const step1Pending =
    enabled && !prefsFailed && (prefsPending || sessionsPending || (needsSingleLookup && singleQuery.isPending));
  const step1Model =
    !enabled || prefsFailed || step1Pending
      ? null
      : (newestBulkModel ?? (needsSingleLookup ? (singleQuery.data ?? null) : null));

  // Step 2: only when this managed account has never run (no last-run model
  // found), check the local login's model list (`GET /api/models?source=claude`).
  const needsLocalList = enabled && !step1Pending && step1Model === null && accountId !== null;
  const localModelsQuery = useQuery({
    queryKey: mq(machine, "models", "claude", null),
    queryFn: async () => {
      const res = await api.GET("/api/models", { params: { query: { source: "claude" } } });
      if (!res.data) throw new Error("cannot load local models");
      return res.data;
    },
    enabled: needsLocalList,
    staleTime: 5 * 60_000,
    retry: false,
  });

  if (!enabled) return { model: null, template: null, pending: false };
  if (step1Pending) return { model: null, template: null, pending: true };
  if (step1Model !== null) return { model: step1Model, template: null, pending: false };
  if (needsLocalList && localModelsQuery.isPending) return { model: null, template: null, pending: true };

  const localData = needsLocalList ? localModelsQuery.data : undefined;
  if (localData && localData.source !== "fallback" && localData.models.length > 0) {
    const first = localData.models[0]!;
    const id = concreteModelId(first);
    if (id) {
      return {
        model: id,
        template: {
          id,
          label: null,
          efforts: first.efforts ?? null,
          defaultEffort: first.defaultEffort ?? null,
        },
        pending: false,
      };
    }
  }
  return { model: null, template: null, pending: false };
}
