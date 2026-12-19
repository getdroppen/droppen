/*
 * Shared mount harness for `web/ui-audit/` fixtures backed by the shared
 * `web/fixtures/` mock kernel (`createMockServer` + `createDefaultMockState`).
 */
import { IconContext } from "@phosphor-icons/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { GlobalFeedProvider } from "@/app/global-feed";
import type { AcpAgentInfo } from "@/features/sessions/acp-agent";
import type { AcpAgentPreset } from "@/features/sessions/acp-agent-presets";
import type { ComposerAttachments } from "@/features/sessions/composer-box";
import type { AcpCheck } from "@/features/settings/agents/agents-tabs";
import { ICON_CONTEXT } from "@/lib/icon";
import { MachineProvider } from "@/lib/machines/context";
import { LOCAL, type MachineKey } from "@/lib/machines/key";
import { openMachine, setShell, type MachineDriver } from "@/lib/machines/registry";
import type { MachineInfo } from "@/lib/machines/runtime";
import { constantStore } from "@/lib/machines/store";
import type { Transport } from "@/lib/transport/types";
import { createClock, type Clock } from "../fixtures/datasets/common";
import {
  createDefaultMockState,
  createMockServer,
  type MockServerHandle,
  type MockServerState,
} from "../fixtures/mock-transport";

export const noop = () => undefined;

/** Nothing attached, and nothing can be: a read-only composer's attachments. */
export const NO_ATTACHMENTS = {
  attachments: [],
  addFiles: noop,
  remove: noop,
  clear: noop,
  take: () => [],
  putBack: noop,
  refused: [],
  heldBack: 0,
  anyUploading: false,
  anyFailed: false,
} as unknown as ComposerAttachments;

export function clearLocalStorageSafely(): void {
  try {
    localStorage.clear();
  } catch {
    // storage unavailable: the fixture still draws
  }
}

export interface AuditAcpData {
  readonly readyCheck: AcpCheck;
  readonly failedCheck: AcpCheck;
  readonly agents: AcpAgentInfo[];
  readonly presets: AcpAgentPreset[];
  readonly checkDetails: Map<string, AcpCheck>;
}

/** Shared synthetic ACP agents, presets, and probe checks used by `agents` and `accounts` audits. */
export function createAuditAcpData(
  clock: Clock = createClock(),
  homeDir = "/home/studio",
  inlineFailedError = false,
): AuditAcpData {
  const readyCheck: AcpCheck = {
    checkedAt: clock.minutesAgo(2),
    state: "ready",
    resolvedPath: `${homeDir}/.local/bin/bub`,
    protocolVersion: 1,
    agentInfo: { name: "bub-acp-server", version: "0.1.0" },
    capabilities: {
      loadSession: true,
      image: true,
      audio: false,
      embeddedContext: true,
      mcpHttp: false,
      mcpSse: false,
    },
  };
  const failedCheck: AcpCheck = {
    checkedAt: clock.minutesAgo(5),
    state: "not_found",
    error: `lab-agent: no such executable\nPATH=/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:${homeDir}/.cargo/bin`,
  };
  const agents: AcpAgentInfo[] = [
    {
      id: "bub",
      name: "Bub",
      command: "bub",
      args: ["acp"],
      envNames: ["OPENROUTER_API_KEY"],
      lastCheck: readyCheck,
      homepage: "https://bub.build/",
    },
    {
      id: "lab-agent",
      name: "Lab agent",
      command: "lab-agent",
      args: ["--acp", "--stdio"],
      envNames: ["LAB_API_TOKEN"],
      lastCheck: inlineFailedError
        ? failedCheck
        : { checkedAt: failedCheck.checkedAt, state: failedCheck.state },
    },
    { id: "opencode", name: "OpenCode", command: "opencode", args: ["acp"], envNames: [] },
  ];
  const presets: AcpAgentPreset[] = [
    {
      id: "bub",
      name: "Bub",
      command: "bub",
      args: ["acp"],
      onPath: false,
      note: "Needs Bub's ACP server: bub install bub-acp-server@main",
    },
    { id: "opencode", name: "OpenCode", command: "opencode", args: ["acp"], onPath: true },
  ];
  const checkDetails = new Map<string, AcpCheck>([
    ["bub", readyCheck],
    ["lab-agent", failedCheck],
  ]);
  return { readyCheck, failedCheck, agents, presets, checkDetails };
}

export interface MountMockMachineOptions {
  readonly machineKey?: MachineKey;
  readonly machineName?: string;
  readonly shell?: "local" | "hub" | null;
  readonly clock?: Clock;
  readonly info?: MachineInfo;
  readonly holdSockets?: boolean;
  readonly wrapTransport?: (transport: Transport) => Transport;
}

/**
 * Boot an in-memory mock machine backed by `web/fixtures/mock-transport`'s
 * `createMockServer` and register it in the app's machine registry.
 */
export function mountMockMachine(
  customize?: (state: MockServerState, clock: Clock) => void,
  options: MountMockMachineOptions = {},
): MockServerHandle {
  const machineKey = options.machineKey ?? LOCAL;
  const clock = options.clock ?? createClock();
  const state = createDefaultMockState(clock);
  if (options.holdSockets) state.connectionMode = "reconnecting";
  customize?.(state, clock);

  const machineName = options.machineName ?? "studio";
  const server = createMockServer(state, {
    machineKey,
    machineName,
    replyDelayMs: 0,
    reconnectHoldMs: Infinity,
  });
  const transport = options.wrapTransport ? options.wrapTransport(server.transport) : server.transport;
  const effectiveInfo =
    options.info ??
    (options.holdSockets
      ? { key: machineKey, name: machineName, state: "online" as const, since: 0, canManage: true, live: "live" as const }
      : undefined);
  const driver: MachineDriver = effectiveInfo
    ? { ...server.driver, info: constantStore(effectiveInfo), hold: () => noop }
    : { ...server.driver, hold: () => noop };

  openMachine(machineKey, transport, driver);
  if (options.shell !== null) {
    setShell(options.shell ?? "local", machineKey);
  }
  return server;
}

export interface RenderAuditAppOptions {
  readonly machine?: MachineKey;
  readonly queryClient?: QueryClient;
  readonly icons?: boolean;
  readonly globalFeed?: boolean;
}

/** Mount a fixture tree under the standard QueryClient + MachineProvider (+ optional IconContext / GlobalFeedProvider). */
export function renderAuditApp(children: ReactNode, options: RenderAuditAppOptions = {}): void {
  const client = options.queryClient ?? new QueryClient({ defaultOptions: { queries: { retry: false } } });
  let tree: ReactNode = children;
  if (options.globalFeed) tree = <GlobalFeedProvider>{tree}</GlobalFeedProvider>;
  tree = <MachineProvider machine={options.machine ?? LOCAL}>{tree}</MachineProvider>;
  if (options.icons) tree = <IconContext.Provider value={ICON_CONTEXT}>{tree}</IconContext.Provider>;
  createRoot(document.getElementById("root")!).render(
    <QueryClientProvider client={client}>{tree}</QueryClientProvider>,
  );
}
