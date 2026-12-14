/*
 * TanStack Query hooks and mutations for `/api/voice/*`.
 *
 * An older server without the routes answers 404 and a scoped or plugin
 * caller 403; both become states of the list rather than thrown errors.
 */
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ApiError } from "@/api/errors";
import { useApi, useMachine } from "@/lib/machines/context";
import type { MachineKey } from "@/lib/machines/key";
import { mq } from "@/lib/machines/query";
import { isStaleVoiceList, voiceErrorText } from "./voice-errors";
import { hasAvailableVoiceProvider, type VoiceProviderInfo, type VoiceProviderList, type VoiceProviderUpdate } from "./voice-model";

export const voiceProvidersKey = (machine: MachineKey) => mq(machine, "voice-providers");

export type VoiceProvidersQueryResult =
  | { status: "ok"; list: VoiceProviderList }
  | { status: "unsupported" }
  | { status: "forbidden"; message: string };

/** Retry cadence after a cold list read fails before any data has arrived. */
export const VOICE_PROVIDERS_ERROR_RETRY_MS = 30_000;

/**
 * Poll at low frequency only while the initial load is in error (never read
 * successfully yet); once any response is cached, stop polling.
 */
export function voiceProvidersRefetchInterval(state: { status: string; data: unknown }): number | false {
  return state.status === "error" && state.data === undefined ? VOICE_PROVIDERS_ERROR_RETRY_MS : false;
}

/**
 * Whether voice input has an available provider from this query state:
 * the list was read (`status: "ok"`), the query is not in a cold loading error
 * (`!isLoadingError`), and the default provider transcription calls is usable.
 * Pending, cold errors (5xx / network before any successful read), 404
 * (`unsupported`), and 403 (`forbidden`) count as unavailable; a transient
 * background refetch error preserves the last successfully read list.
 */
export function isVoiceProviderAvailable(data: VoiceProvidersQueryResult | undefined, isLoadingError = false): boolean {
  if (isLoadingError || data?.status !== "ok") return false;
  return hasAvailableVoiceProvider(data.list);
}

/**
 * The speech-to-text providers configured on this device, and the default;
 * not asked for while `enabled` is off (a composer with no voice input).
 */
export function useVoiceProviders(enabled = true) {
  const api = useApi();
  const machine = useMachine();
  return useQuery<VoiceProvidersQueryResult>({
    queryKey: voiceProvidersKey(machine),
    enabled,
    queryFn: async () => {
      const res = await api.GET("/api/voice/providers");
      if (res.response.status === 404) return { status: "unsupported" };
      if (res.response.status === 403) return { status: "forbidden", message: voiceErrorText(new ApiError(res.error)) };
      if (!res.data) throw new ApiError(res.error);
      return { status: "ok", list: res.data };
    },
    staleTime: 60_000,
    refetchOnWindowFocus: "always",
    refetchInterval: (query) => voiceProvidersRefetchInterval(query.state),
  });
}

/**
 * Add (`create`) or update a provider (`PUT /api/voice/providers/{id}`).
 * Adding sends `?create=true`, so an id another device took meanwhile is
 * refused rather than overwritten; either way a refusal that says the list
 * is out of date reads it again.
 */
export function useSaveVoiceProvider() {
  const api = useApi();
  const machine = useMachine();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: async ({ id, body, create }: { id: string; body: VoiceProviderUpdate; create: boolean }): Promise<VoiceProviderInfo> => {
      const res = await api.PUT("/api/voice/providers/{id}", {
        params: { path: { id }, ...(create ? { query: { create: true } } : {}) },
        body,
      });
      if (!res.data) throw new ApiError(res.error);
      return res.data;
    },
    // Adding the first one changes the default too: read the list again.
    onSuccess: () => void queryClient.invalidateQueries({ queryKey: voiceProvidersKey(machine) }),
    onError: (error) => {
      if (isStaleVoiceList(error)) void queryClient.invalidateQueries({ queryKey: voiceProvidersKey(machine) });
    },
  });
}

/** Remove a provider and its key (`DELETE /api/voice/providers/{id}`). */
export function useDeleteVoiceProvider() {
  const api = useApi();
  const machine = useMachine();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: async (id: string): Promise<string> => {
      const res = await api.DELETE("/api/voice/providers/{id}", { params: { path: { id } } });
      if (!res.response.ok) throw new ApiError(res.error);
      return id;
    },
    onSuccess: () => void queryClient.invalidateQueries({ queryKey: voiceProvidersKey(machine) }),
    onError: (error) => {
      if (isStaleVoiceList(error)) void queryClient.invalidateQueries({ queryKey: voiceProvidersKey(machine) });
    },
  });
}

/** Choose the provider voice input uses (`PUT /api/voice/default`). */
export function useSetDefaultVoiceProvider() {
  const api = useApi();
  const machine = useMachine();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: async (id: string): Promise<VoiceProviderList> => {
      const res = await api.PUT("/api/voice/default", { body: { id } });
      if (!res.data) throw new ApiError(res.error);
      return res.data;
    },
    onSuccess: (list) => {
      const next: VoiceProvidersQueryResult = { status: "ok", list };
      queryClient.setQueryData(voiceProvidersKey(machine), next);
    },
    onError: (error) => {
      if (isStaleVoiceList(error)) void queryClient.invalidateQueries({ queryKey: voiceProvidersKey(machine) });
    },
  });
}
