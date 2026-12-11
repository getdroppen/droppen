/*
 * TanStack Query hooks and mutations for `/api/mcp-servers*`.
 *
 * Gracefully degrades when talking to older servers (404) or scoped / limited
 * sessions (403) without throwing unhandled errors.
 */
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ApiError, errorText } from "@/api/errors";
import { useApi, useMachine } from "@/lib/machines/context";
import type { MachineKey } from "@/lib/machines/key";
import { mq } from "@/lib/machines/query";
import type { McpServerCheck, McpServerInfo, McpServerUpdate } from "./mcp-model";
import type {
  McpImportCandidatesResponse,
  McpImportRequest,
  McpImportResponse,
} from "./mcp-import-model";

export const mcpServersKey = (machine: MachineKey) => mq(machine, "mcp-servers");
export const mcpImportCandidatesKey = (machine: MachineKey) => mq(machine, "mcp-import-candidates");

export type McpServersQueryResult =
  | { status: "ok"; servers: McpServerInfo[] }
  | { status: "unsupported" }
  | { status: "forbidden"; message: string };

export type McpImportCandidatesQueryResult =
  | { status: "ok"; data: McpImportCandidatesResponse }
  | { status: "unsupported" }
  | { status: "forbidden"; message: string };

/** List extra MCP servers configured on this device. */
export function useMcpServers(enabled = true) {
  const api = useApi();
  const machine = useMachine();
  return useQuery<McpServersQueryResult>({
    queryKey: mcpServersKey(machine),
    queryFn: async () => {
      const res = await api.GET("/api/mcp-servers");
      if (res.response.status === 404) {
        return { status: "unsupported" };
      }
      if (res.response.status === 403) {
        return { status: "forbidden", message: errorText(new ApiError(res.error)) };
      }
      if (!res.data) {
        throw new ApiError(res.error);
      }
      return { status: "ok", servers: res.data.servers };
    },
    staleTime: 60_000,
    enabled,
  });
}

function upsertInList(list: McpServersQueryResult | undefined, saved: McpServerInfo): McpServersQueryResult | undefined {
  if (!list || list.status !== "ok") return list;
  const exists = list.servers.some((item) => item.id === saved.id);
  const next = exists
    ? list.servers.map((item) => (item.id === saved.id ? saved : item))
    : [...list.servers, saved].sort((a, b) => a.id.localeCompare(b.id));
  return { status: "ok", servers: next };
}

/** Create or patch an extra MCP server via `PUT /api/mcp-servers/{id}`. */
export function useSaveMcpServer() {
  const api = useApi();
  const machine = useMachine();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: async ({ id, body }: { id: string; body: McpServerUpdate }): Promise<McpServerInfo> => {
      const res = await api.PUT("/api/mcp-servers/{id}", {
        params: { path: { id } },
        body,
      });
      if (!res.data) throw new ApiError(res.error);
      return res.data;
    },
    onSuccess: (saved) => {
      queryClient.setQueryData<McpServersQueryResult>(mcpServersKey(machine), (prev) => upsertInList(prev, saved));
      void queryClient.invalidateQueries({ queryKey: mcpServersKey(machine) });
    },
  });
}

/** Enable or disable an extra MCP server with a minimal `{ enabled }` patch. */
export function useToggleMcpServer() {
  const api = useApi();
  const machine = useMachine();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: async ({ id, enabled }: { id: string; enabled: boolean }): Promise<McpServerInfo> => {
      const res = await api.PUT("/api/mcp-servers/{id}", {
        params: { path: { id } },
        body: { enabled },
      });
      if (!res.data) throw new ApiError(res.error);
      return res.data;
    },
    onSuccess: (saved) => {
      queryClient.setQueryData<McpServersQueryResult>(mcpServersKey(machine), (prev) => upsertInList(prev, saved));
      void queryClient.invalidateQueries({ queryKey: mcpServersKey(machine) });
    },
  });
}

/** Remove an extra MCP server via `DELETE /api/mcp-servers/{id}`. */
export function useDeleteMcpServer() {
  const api = useApi();
  const machine = useMachine();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: async (id: string): Promise<string> => {
      const res = await api.DELETE("/api/mcp-servers/{id}", { params: { path: { id } } });
      if (!res.response.ok) throw new ApiError(res.error);
      return id;
    },
    onSuccess: (removedId) => {
      queryClient.setQueryData<McpServersQueryResult>(mcpServersKey(machine), (prev) => {
        if (!prev || prev.status !== "ok") return prev;
        return { status: "ok", servers: prev.servers.filter((item) => item.id !== removedId) };
      });
      void queryClient.invalidateQueries({ queryKey: mcpServersKey(machine) });
    },
  });
}

/** Run an active read-only connectivity check (`POST /api/mcp-servers/{id}/check`). */
export function useCheckMcpServer() {
  const api = useApi();
  const machine = useMachine();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: async (id: string): Promise<{ id: string; check: McpServerCheck }> => {
      const res = await api.POST("/api/mcp-servers/{id}/check", { params: { path: { id } } });
      if (!res.data) throw new ApiError(res.error);
      return { id, check: res.data };
    },
    onSuccess: ({ id, check }) => {
      queryClient.setQueryData<McpServersQueryResult>(mcpServersKey(machine), (prev) => {
        if (!prev || prev.status !== "ok") return prev;
        return {
          status: "ok",
          servers: prev.servers.map((item) => (item.id === id ? { ...item, lastCheck: check } : item)),
        };
      });
      void queryClient.invalidateQueries({ queryKey: mcpServersKey(machine) });
    },
  });
}

/**
 * Discover secret-free MCP server import candidates from trusted Claude Code
 * configuration files (`GET /api/mcp-servers/import/candidates`).
 */
export function useMcpImportCandidates(enabled: boolean) {
  const api = useApi();
  const machine = useMachine();
  return useQuery<McpImportCandidatesQueryResult>({
    queryKey: mcpImportCandidatesKey(machine),
    queryFn: async () => {
      const res = await api.GET("/api/mcp-servers/import/candidates");
      if (res.response.status === 404) {
        return { status: "unsupported" };
      }
      if (res.response.status === 403) {
        return { status: "forbidden", message: errorText(new ApiError(res.error)) };
      }
      if (!res.data) {
        throw new ApiError(res.error);
      }
      return { status: "ok", data: res.data };
    },
    staleTime: 0,
    gcTime: 0,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
    enabled,
  });
}

/**
 * Import selected MCP servers directly on the device from trusted Claude Code
 * configuration files (`POST /api/mcp-servers/import/run`).
 */
export function useImportMcpServers() {
  const api = useApi();
  const machine = useMachine();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: async (body: McpImportRequest): Promise<McpImportResponse> => {
      const res = await api.POST("/api/mcp-servers/import/run", { body });
      if (!res.data) throw new ApiError(res.error);
      return res.data;
    },
    onSuccess: (response) => {
      const imported = response.results
        .filter((item) => item.status === "imported" && item.server != null)
        .map((item) => item.server!);
      if (imported.length > 0) {
        queryClient.setQueryData<McpServersQueryResult>(mcpServersKey(machine), (prev) =>
          imported.reduce((acc, server) => upsertInList(acc, server), prev),
        );
      }
      void queryClient.invalidateQueries({ queryKey: mcpServersKey(machine) });
    },
  });
}
