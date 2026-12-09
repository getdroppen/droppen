/*
 * Shared machine-scoped React Query hooks for common read/write endpoints
 * (`/api/prefs`, `/api/apps`, `/api/settings`, `/api/terminals`, and session
 * archiving). Keeping query keys (`mq(...)`) and error handling here prevents
 * drift across views.
 */
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { components } from "@/api/schema";
import { ApiError } from "@/api/errors";
import { useApi, useMachine } from "./context";
import { mq } from "./query";

type AppInfo = components["schemas"]["AppInfo"];
type Source = components["schemas"]["Source"];

/** Machine preferences (`/api/prefs`), cached 5 minutes by default. */
export function usePrefs(options?: { staleTime?: number }) {
  const api = useApi();
  const machine = useMachine();
  return useQuery({
    queryKey: mq(machine, "prefs"),
    queryFn: async () => (await api.GET("/api/prefs")).data,
    staleTime: options?.staleTime ?? 5 * 60_000,
  });
}

/** Running embedded apps (`/api/apps`). */
export function useApps(options?: { refetchInterval?: (query: { state: { data?: AppInfo[] } }) => number | false }) {
  const api = useApi();
  const machine = useMachine();
  return useQuery({
    queryKey: mq(machine, "apps"),
    queryFn: async () => (await api.GET("/api/apps")).data?.apps ?? [],
    ...(options?.refetchInterval ? { refetchInterval: options.refetchInterval } : {}),
  });
}

/** Machine runtime settings (`/api/settings`), cached 5 minutes by default. */
export function useMachineSettings(options?: { staleTime?: number }) {
  const api = useApi();
  const machine = useMachine();
  return useQuery({
    queryKey: mq(machine, "settings"),
    queryFn: async () => (await api.GET("/api/settings")).data,
    staleTime: options?.staleTime ?? 5 * 60_000,
  });
}

/** Terminal list (`/api/terminals`). When `strict` is true, missing data throws `ApiError`. */
export function useTerminals(options?: { enabled?: boolean; strict?: boolean; refetchInterval?: number | false }) {
  const api = useApi();
  const machine = useMachine();
  const strict = options?.strict ?? false;
  return useQuery({
    queryKey: mq(machine, "terminals"),
    queryFn: async () => {
      const res = await api.GET("/api/terminals");
      if (strict && !res.data) {
        throw new ApiError((res as { error?: unknown }).error ?? { error: `HTTP ${res.response.status}` });
      }
      return res.data;
    },
    ...(options?.enabled !== undefined ? { enabled: options.enabled } : {}),
    ...(options?.refetchInterval !== undefined ? { refetchInterval: options.refetchInterval } : {}),
  });
}

/**
 * Archive a session (`POST /api/sessions/{source}/{id}/archive`) and drop its
 * cached composer prefs immediately so unarchiving never restores a cleared
 * permission mode.
 */
export function useArchiveSession<TMeta = void>(callbacks?: {
  onSuccess?: (result: components["schemas"]["ArchiveResult"] | undefined, vars: { source: Source; id: string; meta: TMeta }) => void;
  onError?: (error: Error, vars: { source: Source; id: string; meta: TMeta }) => void;
}) {
  const api = useApi();
  const machine = useMachine();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: async ({ source, id }: { source: Source; id: string; meta: TMeta }) => {
      const res = await api.POST("/api/sessions/{source}/{id}/archive", {
        params: { path: { source, id } },
      });
      if (res.error) throw new ApiError(res.error);
      return res.data;
    },
    onSuccess: (result, vars) => {
      void queryClient.invalidateQueries({ queryKey: mq(machine, "composer-prefs") });
      void queryClient.invalidateQueries({ queryKey: mq(machine, "composer-prefs-session", vars.source, vars.id) });
      callbacks?.onSuccess?.(result, vars);
    },
    onError: callbacks?.onError,
  });
}
