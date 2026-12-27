/**
 * In-memory `Transport`, `MachineDriver`, and strongly typed `/api/events?v=2`
 * mux socket backed by OpenAPI-verified REST handlers.
 */
import i18next from "i18next";
import type { components, paths } from "@/api/schema";
import type {
  GlobalFeedClientFrame,
  GlobalFeedServerFrame,
  GlobalFeedSubRequest,
  ServerInfo,
} from "@/app/global-feed";
import { startAccountFor } from "@/features/accounts/use-accounts";
import { answerInputs } from "@/features/sessions/input-index";
import {
  MAX_HISTORY_ITEMS,
  RESUME_OVERLAP,
  type SessionDraftBlock,
  type SessionStateFields,
} from "@/features/sessions/session-feed-state";
import type { MachineKey } from "@/lib/machines/key";
import type { MachineDriver } from "@/lib/machines/registry";
import type { MachineInfo } from "@/lib/machines/runtime";
import { createStore, shallowEqual } from "@/lib/machines/store";
import { machineOffline, offlineState, restingRow } from "@/lib/transport/offline";
import type { CloudMode, SwitchingTransport } from "@/lib/transport/switching";
import type { SocketLike, Transport } from "@/lib/transport/types";
import { createDiagnosticLog } from "./diagnostics";
import { type MockGatewayDevice, MockGatewaySocket } from "./mock-gateway";
import {
  type Clock,
  createClock,
  OFFLINE_COPY_SEND_BLOCK_REASON,
  OFFLINE_NO_COPY_SEND_BLOCK_REASON,
  OFFLINE_UNAVAILABLE_HINT,
  SYNTHETIC_HOST,
  SYNTHETIC_PROJECTS,
} from "./datasets/common";
import {
  createCoreSessions,
  createResident,
  createSessionRecord,
  createSessionSummary,
  createTranscriptItem,
  type SessionPermission,
  type SessionQuestion,
  type SessionRecord,
  type SessionSummary,
  type TranscriptItem,
} from "./datasets/sessions";
import {
  decodeBase64Bytes,
  SYNTHETIC_CHART_PNG_BASE64,
  SYNTHETIC_CHART_PNG_PATH,
} from "./datasets/sessions-rich";
import {
  createAccountLimitEvents,
  createAccounts,
  createAcpAgents,
  createApps,
  createAuthStatus,
  createChatProvider,
  createChats,
  createCloudStatus,
  createComposerPrefs,
  createModelsBySource,
  createNotifyConfig,
  createPlugins,
  createPrefs,
  createQuota,
  createRecentFolders,
  createScreens,
  createServerInfo,
  createSettings,
  createSetupCommands,
  createSetupProgress,
  createSyntheticFs,
  createTerminals,
  createToolsReport,
  createUsageStats,
  type SyntheticFs,
} from "./datasets/settings";
import {
  createAccountEnvBlocks,
  createFullAuthSessions,
  createUsageStatsForDays,
} from "./datasets/settings-rich";
import { registerScheduleRoutes, type ScheduleState } from "./schedules";
import { createTypedRouter, type RequestInterceptor, type TypedRouter } from "./typed-router";
import {
  createEmptyVoiceProviders,
  createVoiceTranscribeMock,
  registerVoiceRoutes,
  type VoiceProviderList,
  type VoiceTranscribeMock,
} from "./voice";

const CONNECTING = 0;
const OPEN = 1;
const CLOSED = 3;
const PAGE_SIZE = 200;
const MIN_LIMIT = 20;

export {
  OFFLINE_COPY_SEND_BLOCK_REASON,
  OFFLINE_NO_COPY_SEND_BLOCK_REASON,
  OFFLINE_UNAVAILABLE_HINT,
};
export const MAX_USAGE_STATS_DAYS = 365;
export const DEFAULT_RECONNECT_HOLD_MS = 3_000;

function translateOfflineKey(key: string): string {
  return i18next.isInitialized ? i18next.t(key) : key;
}

export type MockConnectionMode = "online" | "offline-copy" | "reconnecting";

export type MockTransport = Transport & Pick<SwitchingTransport, "current" | "onMode">;

export type WriteErrorPreset = "403-limited" | "412-stale" | "503-offline" | "500-internal";

export type MockDiagnosticKind =
  | "unsupported-socket"
  | "unknown-frame"
  | "unhandled-route"
  | "blocked-network";

export interface MockDiagnostic {
  readonly id: number;
  readonly kind: MockDiagnosticKind;
  readonly detail: string;
  readonly message: string;
  readonly at: string;
}

/** SSE wire frame emitted by `POST /api/api-chats/{id}/message` (`api-chat-view.tsx`). */
export interface ApiChatStreamEvent {
  readonly type: "delta" | "done" | "error";
  readonly text?: string;
  readonly content?: string;
  readonly error?: string;
}

export interface MockBlobEntry {
  readonly contentType: string;
  readonly body: string | ArrayBuffer;
}

export interface MockServerState extends ScheduleState {
  authStatus: components["schemas"]["AuthStatus"];
  authSessions: components["schemas"]["AuthSessionList"];
  settings: components["schemas"]["Settings"];
  serverInfo: ServerInfo;
  prefs: components["schemas"]["Prefs"];
  composerPrefs: components["schemas"]["ComposerPrefs"];
  modelsBySource: Record<string, components["schemas"]["ModelList"]>;
  accounts: components["schemas"]["AccountList"];
  accountEnvBlocks: Map<string, string>;
  quota: components["schemas"]["Quota"];
  accountLimitEvents: components["schemas"]["AccountLimitEventList"];
  acpAgents: components["schemas"]["AcpAgentList"];
  acpCheckDetails: Map<string, components["schemas"]["AcpCheck"]>;
  mcpCheckDelay?: { id: string; ms: number };
  mcpServers: components["schemas"]["McpServerList"];
  mcpCheckDetails: Map<string, components["schemas"]["McpServerCheck"]>;
  mcpImportCandidates: components["schemas"]["McpImportCandidatesResponse"];
  voiceProviders: VoiceProviderList;
  /** The provider list answers 503, as a device that cannot be read does (`voice-unreachable`). */
  voiceProvidersDown?: boolean;
  /** How the mock transcription route answers (`fixtures/voice.ts`). */
  voiceTranscribe: VoiceTranscribeMock;
  cloudStatus: components["schemas"]["CloudStatus"];
  plugins: components["schemas"]["PluginList"];
  notifyConfig: components["schemas"]["NotifyConfigInfo"];
  usageStats: components["schemas"]["UsageStats"];
  usageStatsByDays: Record<number, components["schemas"]["UsageStats"]>;
  fs: SyntheticFs;
  terminals: components["schemas"]["TerminalList"];
  chats: components["schemas"]["ChatList"];
  apiChats: Map<string, components["schemas"]["ApiChat"]>;
  chatProvider: components["schemas"]["ChatProviderInfo"];
  chatModels: components["schemas"]["ChatModelList"];
  screens: components["schemas"]["ScreenList"];
  apps: components["schemas"]["AppList"];
  setupProgress: components["schemas"]["SetupProgress"];
  toolsReport: components["schemas"]["ToolsReport"];
  recentFolders: components["schemas"]["RecentFolders"];
  setupCommands: components["schemas"]["SetupCommandList"];
  recentCwds: string[];
  goneCwds: string[];
  sessions: Map<string, SessionRecord>;
  blobs: Map<string, MockBlobEntry>;
  connectionMode: MockConnectionMode;
  versionDriftTo: string | null;
  /** What a terminal has printed when it is opened, by id; the built-in sample otherwise. */
  terminalReplays?: Readonly<Record<string, string>>;
  /** The account's other computers, shown through the local gateway (`cloudStatus.seesOtherDevices`). */
  gateway?: readonly MockGatewayDevice[];
}

export function sessionRecordKey(source: string, id: string): string {
  return `${source}/${id}`;
}

export function createDefaultMockState(clock: Clock = createClock()): MockServerState {
  const settings = createSettings(clock);
  const sessions = new Map<string, SessionRecord>();
  for (const record of createCoreSessions(clock)) {
    sessions.set(sessionRecordKey(record.summary.source, record.summary.id), record);
  }
  const previewSvg = [
    '<svg xmlns="http://www.w3.org/2000/svg" width="320" height="180" viewBox="0 0 320 180">',
    '<rect width="320" height="180" fill="#f6f6f6" stroke="#e5e5e5"/>',
    '<text x="160" y="95" text-anchor="middle" font-family="monospace" font-size="14" fill="#1a1e23">Preview Asset</text>',
    "</svg>",
  ].join("");
  const chartPng = decodeBase64Bytes(SYNTHETIC_CHART_PNG_BASE64);
  const blobs = new Map<string, MockBlobEntry>([
    [
      `${SYNTHETIC_HOST.homeDir}/.droppen/uploads/preview-sample.svg`,
      { contentType: "image/svg+xml", body: previewSvg },
    ],
    [SYNTHETIC_CHART_PNG_PATH, { contentType: "image/png", body: chartPng }],
    [`${SYNTHETIC_PROJECTS.shopApi}/preview-chart.png`, { contentType: "image/png", body: chartPng }],
  ]);

  const usage30 = createUsageStatsForDays(clock, 30);

  return {
    authStatus: createAuthStatus(),
    authSessions: createFullAuthSessions(clock),
    settings,
    serverInfo: createServerInfo(settings),
    prefs: createPrefs(),
    composerPrefs: createComposerPrefs(),
    modelsBySource: createModelsBySource(),
    accounts: createAccounts(clock),
    accountEnvBlocks: createAccountEnvBlocks(),
    quota: createQuota(clock),
    accountLimitEvents: createAccountLimitEvents(),
    acpAgents: createAcpAgents(clock),
    acpCheckDetails: new Map<string, components["schemas"]["AcpCheck"]>(),
    mcpServers: { servers: [] },
    mcpCheckDetails: new Map<string, components["schemas"]["McpServerCheck"]>(),
    mcpImportCandidates: {
      sources: [
        { source: "local", status: "ok", serverCount: 0 },
        { source: "managed", status: "missing", serverCount: 0 },
      ],
      candidates: [],
    },
    voiceProviders: createEmptyVoiceProviders(),
    voiceTranscribe: createVoiceTranscribeMock(),
    cloudStatus: createCloudStatus(),
    plugins: createPlugins(),
    schedules: { schedules: [], total: 0, unsupported: [] },
    scheduleRuns: new Map(),
    notifyConfig: createNotifyConfig(),
    usageStats: createUsageStats(clock),
    usageStatsByDays: {
      7: createUsageStatsForDays(clock, 7),
      30: usage30,
      90: createUsageStatsForDays(clock, 90),
    },
    fs: createSyntheticFs(clock),
    terminals: createTerminals(clock),
    chats: createChats(),
    apiChats: new Map<string, components["schemas"]["ApiChat"]>(),
    chatProvider: createChatProvider(),
    chatModels: { models: ["preview-fast", "preview-balanced"] },
    screens: createScreens(),
    apps: createApps(),
    setupProgress: createSetupProgress(),
    toolsReport: createToolsReport(),
    recentFolders: createRecentFolders(clock),
    setupCommands: createSetupCommands(),
    recentCwds: [SYNTHETIC_PROJECTS.shopApi, SYNTHETIC_PROJECTS.webApp, SYNTHETIC_PROJECTS.docsSite],
    goneCwds: [],
    sessions,
    blobs,
    connectionMode: "online",
    versionDriftTo: null,
  };
}

function sessionSig(record: SessionRecord): string {
  return `preview:${record.summary.source}:${record.summary.id}:${record.sigSeq}`;
}

export function sessionPrefixFingerprint(sigSeq: number, endIndex: number): string {
  const cut = Math.max(0, endIndex - RESUME_OVERLAP);
  return `fp:${sigSeq}:${cut}`;
}

function prefixFingerprint(record: SessionRecord, endIndex: number): string {
  return sessionPrefixFingerprint(record.sigSeq, endIndex);
}

function startFingerprint(record: SessionRecord, startIndex: number): string {
  return `sfp:${record.sigSeq}:${startIndex}`;
}

function stateFieldsOf(record: SessionRecord): SessionStateFields {
  return {
    summary: record.summary,
    injection: record.injection,
    canSend: record.canSend,
    sendBlockReason: record.sendBlockReason,
    cliChoice: record.cliChoice,
    contextTokens: record.contextTokens,
    contextWindow: record.contextWindow,
    claudeRoot: record.claudeRoot,
    account: record.account,
    rotation: record.rotation,
    receipts: record.receipts,
    questions: record.questions,
    permissions: record.permissions,
    notices: record.notices,
  };
}

function stateFieldsForFrame(
  record: SessionRecord,
  fromCopy: boolean,
): SessionStateFields & { fromCopy?: true } {
  if (!fromCopy) return stateFieldsOf(record);
  const reason = translateOfflineKey(record.sendBlockReason ?? OFFLINE_COPY_SEND_BLOCK_REASON);
  return offlineState(restingRow(record.summary), reason);
}

function summaryForMode(record: SessionRecord, mode: MockConnectionMode): SessionSummary {
  return mode === "offline-copy" ? restingRow(record.summary) : record.summary;
}

function sessionPage(record: SessionRecord, before: number, limit: number) {
  const total = record.items.length;
  const endIndex = Math.max(0, Math.min(before, total));
  const startIndex = Math.max(0, endIndex - limit);
  return {
    items: record.items.slice(startIndex, endIndex),
    startIndex,
    endIndex,
    totalItems: total,
    hasMoreBefore: startIndex > 0,
    omittedItems: startIndex,
    prefixFp: prefixFingerprint(record, endIndex),
    startFp: startFingerprint(record, startIndex),
  };
}

interface SubscribedChannel {
  readonly sub: number;
  readonly source: string;
  readonly id: string;
}

function isObjectRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function parseClientFrame(raw: string): GlobalFeedClientFrame | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return null;
  }
  if (!isObjectRecord(parsed) || typeof parsed.type !== "string") return null;
  if (parsed.type === "ping") return { type: "ping" };
  if (parsed.type === "sub" && Array.isArray(parsed.feeds)) {
    const feeds: GlobalFeedSubRequest[] = [];
    for (const item of parsed.feeds) {
      if (!isObjectRecord(item)) continue;
      if (typeof item.sub === "number" && typeof item.source === "string" && typeof item.id === "string") {
        feeds.push({
          sub: item.sub,
          source: item.source,
          id: item.id,
          ...(typeof item.since === "number" ? { since: item.since } : {}),
          ...(typeof item.fp === "string" || item.fp === null ? { fp: item.fp } : {}),
          ...(typeof item.limit === "number" ? { limit: item.limit } : {}),
        });
      }
    }
    return { type: "sub", feeds };
  }
  if (parsed.type === "unsub" && Array.isArray(parsed.subs)) {
    const subs = parsed.subs.filter((s): s is number => typeof s === "number");
    return { type: "unsub", subs };
  }
  if (parsed.type === "resync" && typeof parsed.sub === "number") {
    return {
      type: "resync",
      sub: parsed.sub,
      ...(typeof parsed.since === "number" ? { since: parsed.since } : {}),
      ...(typeof parsed.fp === "string" ? { fp: parsed.fp } : {}),
    };
  }
  return null;
}

/**
 * In-memory `/api/events?v=2` mux socket speaking strictly typed
 * `GlobalFeedServerFrame` frames.
 */
export class MockMuxSocket implements SocketLike {
  readyState = CONNECTING;
  binaryType = "blob";
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;

  private readonly channels = new Map<number, SubscribedChannel>();
  private readonly draftCursors = new Map<string, { turn: number; v: number; active: boolean }>();
  private highestSub = 0;

  constructor(
    private readonly state: MockServerState,
    private readonly onClosed: (socket: MockMuxSocket) => void,
    private holdOpen = false,
    private readonly onUnknownFrame?: (raw: string) => void,
  ) {
    if (!this.holdOpen) {
      queueMicrotask(() => this.open());
    }
  }

  /** Complete opening a socket that was held in `CONNECTING` during a simulated reconnect outage. */
  releaseOpen(): void {
    if (!this.holdOpen) return;
    this.holdOpen = false;
    if (this.readyState === CONNECTING) {
      queueMicrotask(() => this.open());
    }
  }

  private nextDraftCursor(source: string, id: string, blocks: readonly SessionDraftBlock[]): { turn: number; v: number } {
    const key = sessionRecordKey(source, id);
    const hasBlocks = blocks.length > 0;
    const prev = this.draftCursors.get(key);
    if (!prev) {
      const next = { turn: 1, v: 1, active: hasBlocks };
      this.draftCursors.set(key, next);
      return { turn: next.turn, v: next.v };
    }
    const turn = !prev.active && hasBlocks ? prev.turn + 1 : prev.turn;
    const v = prev.v + 1;
    this.draftCursors.set(key, { turn, v, active: hasBlocks });
    return { turn, v };
  }

  private open(): void {
    if (this.readyState !== CONNECTING || this.holdOpen) return;
    this.readyState = OPEN;
    this.onopen?.({});
    this.emit({ type: "hello", features: ["sub", "ping"], compress: null });
    const offlineCopy = this.state.connectionMode === "offline-copy";
    this.emit({
      ...this.state.serverInfo,
      ...(offlineCopy ? { fromCopy: true } : {}),
      type: "settings",
    });
    this.emit({
      type: "sessions:snapshot",
      sessions: [...this.state.sessions.values()].map((r) => summaryForMode(r, this.state.connectionMode)),
    });
  }

  emit(frame: GlobalFeedServerFrame): void {
    if (this.readyState !== OPEN) return;
    this.onmessage?.({ data: JSON.stringify(frame) });
  }

  pushSessionsDelta(upserts: SessionSummary[], removed: string[] = []): void {
    if (upserts.length === 0 && removed.length === 0) return;
    this.emit({ type: "sessions:delta", upserts, removed });
  }

  pushSessionDelta(source: string, id: string, fromIndex: number): void {
    const record = this.state.sessions.get(sessionRecordKey(source, id));
    if (!record) return;
    const total = record.items.length;
    const safeFrom = Math.max(0, Math.min(fromIndex, total));
    for (const ch of this.channels.values()) {
      if (ch.source !== source || ch.id !== id) continue;
      this.emit({
        sub: ch.sub,
        type: "delta",
        sig: sessionSig(record),
        fromIndex: safeFrom,
        items: record.items.slice(safeFrom),
        endIndex: total,
        totalItems: total,
        prefixFp: prefixFingerprint(record, total),
      });
    }
  }

  pushSessionState(source: string, id: string): void {
    const record = this.state.sessions.get(sessionRecordKey(source, id));
    if (!record) return;
    const fromCopy = record.fromCopy === true || this.state.connectionMode === "offline-copy";
    const fields = stateFieldsForFrame(record, fromCopy);
    for (const ch of this.channels.values()) {
      if (ch.source !== source || ch.id !== id) continue;
      this.emit({
        sub: ch.sub,
        type: "state",
        ...fields,
      });
    }
  }

  pushSessionDraft(source: string, id: string, blocks: readonly SessionDraftBlock[]): void {
    let cursor: { turn: number; v: number } | null = null;
    for (const ch of this.channels.values()) {
      if (ch.source !== source || ch.id !== id) continue;
      cursor ??= this.nextDraftCursor(source, id, blocks);
      this.emit({
        sub: ch.sub,
        type: "draft",
        turn: cursor.turn,
        v: cursor.v,
        blocks,
      });
    }
  }

  pushSessionProgress(source: string, id: string, stage: "copy" | "read", done?: number, total?: number): void {
    for (const ch of this.channels.values()) {
      if (ch.source !== source || ch.id !== id) continue;
      this.emit({
        sub: ch.sub,
        type: "progress",
        stage,
        ...(done !== undefined ? { done } : {}),
        ...(total !== undefined ? { total } : {}),
      });
    }
  }

  pushSettings(info: ServerInfo): void {
    this.emit({ ...info, type: "settings" });
  }

  send(data: string): void {
    if (this.readyState === CONNECTING) {
      throw new DOMException("Still connecting", "InvalidStateError");
    }
    if (this.readyState !== OPEN) return;
    const frame = parseClientFrame(data);
    if (!frame) {
      this.onUnknownFrame?.(data);
      return;
    }
    switch (frame.type) {
      case "ping":
        queueMicrotask(() => this.emit({ type: "pong" }));
        return;
      case "sub":
        for (const req of frame.feeds) this.subscribe(req);
        return;
      case "unsub":
        for (const sub of frame.subs) this.channels.delete(sub);
        return;
      case "resync":
        this.resync(frame.sub, frame.since, frame.fp);
        return;
    }
  }

  private subscribe(req: GlobalFeedSubRequest): void {
    if (!Number.isInteger(req.sub) || req.sub <= this.highestSub) {
      queueMicrotask(() => this.emit({ sub: req.sub, type: "closed", reason: "reused" }));
      return;
    }
    this.highestSub = req.sub;
    const record = this.state.sessions.get(sessionRecordKey(req.source, req.id));
    if (!record) {
      queueMicrotask(() => this.emit({ sub: req.sub, type: "closed" }));
      return;
    }
    this.channels.set(req.sub, { sub: req.sub, source: req.source, id: req.id });
    const limit =
      typeof req.limit === "number" ? Math.min(PAGE_SIZE, Math.max(MIN_LIMIT, Math.floor(req.limit))) : PAGE_SIZE;

    queueMicrotask(() => {
      if (!this.channels.has(req.sub) || this.readyState !== OPEN) return;
      if (record.openingProgress) {
        const prog = record.openingProgress;
        setTimeout(() => {
          if (!this.channels.has(req.sub) || this.readyState !== OPEN) return;
          this.emit({
            sub: req.sub,
            type: "progress",
            stage: prog.stage,
            done: prog.done,
            total: prog.total,
          });
        }, 0);
        return;
      }
      const total = record.items.length;
      const fromCopy = record.fromCopy === true || this.state.connectionMode === "offline-copy";
      const fields = stateFieldsForFrame(record, fromCopy);
      if (
        typeof req.since === "number" &&
        typeof req.fp === "string" &&
        req.since <= total &&
        req.fp === prefixFingerprint(record, req.since)
      ) {
        const from = Math.max(0, req.since - RESUME_OVERLAP);
        this.emit({
          sub: req.sub,
          type: "delta",
          sig: sessionSig(record),
          fromIndex: from,
          items: record.items.slice(from),
          endIndex: total,
          totalItems: total,
          prefixFp: prefixFingerprint(record, total),
        });
        this.emit({
          sub: req.sub,
          type: "state",
          ...fields,
        });
        return;
      }
      const page = sessionPage(record, total, limit);
      this.emit({
        sub: req.sub,
        type: "snapshot",
        sig: sessionSig(record),
        ...fields,
        ...page,
      });
      if (!fromCopy && record.initialDraft && record.initialDraft.length > 0) {
        const cursor = this.nextDraftCursor(req.source, req.id, record.initialDraft);
        this.emit({
          sub: req.sub,
          type: "draft",
          turn: cursor.turn,
          v: cursor.v,
          blocks: record.initialDraft,
        });
      }
    });
  }

  private resync(sub: number, since: number | undefined, fp: string | undefined): void {
    const ch = this.channels.get(sub);
    if (!ch) return;
    const record = this.state.sessions.get(sessionRecordKey(ch.source, ch.id));
    if (!record) {
      this.channels.delete(sub);
      this.emit({ sub, type: "closed" });
      return;
    }
    const total = record.items.length;
    if (typeof since === "number" && typeof fp === "string" && since <= total && fp === prefixFingerprint(record, since)) {
      const from = Math.max(0, since - RESUME_OVERLAP);
      this.emit({
        sub,
        type: "delta",
        sig: sessionSig(record),
        fromIndex: from,
        items: record.items.slice(from),
        endIndex: total,
        totalItems: total,
        prefixFp: prefixFingerprint(record, total),
      });
      return;
    }
    const page = sessionPage(record, total, PAGE_SIZE);
    this.emit({
      sub,
      type: "reset",
      sig: sessionSig(record),
      ...page,
    });
  }

  /**
   * Simulate a server restart / disconnect: notify every subscribed feed with a
   * `{ sub, type: "closed" }` frame (matching real server shutdown semantics so
   * open transcripts show `"connection lost — reconnecting…"`), then close the
   * mux socket.
   */
  closeForReconnect(): void {
    if (this.readyState === OPEN) {
      for (const ch of this.channels.values()) {
        this.emit({ sub: ch.sub, type: "closed" });
      }
    }
    this.close();
  }

  close(): void {
    if (this.readyState === CLOSED) return;
    this.readyState = CLOSED;
    this.channels.clear();
    this.onClosed(this);
    queueMicrotask(() => this.onclose?.({}));
  }
}

/**
 * Interactive terminal socket for `/api/terminals/{id}/ws` preview playback.
 * Emits `[terminal not found]` as the first raw text frame when the terminal
 * does not exist (`isTerminalGoneFrame`), otherwise plays synthetic ANSI output
 * and handles `resize` + `input` frames (`help`, `ls`, `git status`, `clear`).
 */
export class MockTerminalSocket implements SocketLike {
  readyState = CONNECTING;
  binaryType = "blob";
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;

  private lineBuffer = "";
  private releaseHold: (() => void) | null = null;

  constructor(
    private readonly cwd: string,
    private readonly title: string,
    private readonly exists: boolean = true,
    private readonly holdGate?: (emit: () => void) => (() => void) | null,
    private readonly onInput?: (data: string) => void,
    private readonly replay?: string,
  ) {
    queueMicrotask(() => {
      if (this.readyState !== CONNECTING) return;
      this.readyState = OPEN;
      this.onopen?.({});
      const emitFirstFrame = () => {
        this.releaseHold = null;
        if (this.readyState !== OPEN) return;
        if (!this.exists) {
          this.onmessage?.({ data: "[terminal not found]\r\n" });
          this.close();
          return;
        }
        const replay = this.replay ?? [
          `\x1b[36m${this.title}\x1b[0m (${SYNTHETIC_HOST.hostname}) ${this.cwd}`,
          "\x1b[90m$ pnpm test src/retry.test.ts\x1b[0m",
          "\x1b[32mPASS\x1b[0m src/retry.test.ts (4 passed · 118ms)",
          "\x1b[90mType `help`, `ls`, `git status`, or `clear`.\x1b[0m",
          "$ ",
        ].join("\r\n");
        this.onmessage?.({ data: replay });
      };
      const cancelHold = this.holdGate?.(emitFirstFrame) ?? null;
      if (cancelHold) {
        this.releaseHold = cancelHold;
      } else {
        emitFirstFrame();
      }
    });
  }

  private runCommand(rawCmd: string): string {
    const cmd = rawCmd.trim();
    if (!cmd) return "";
    if (cmd === "clear") return "\x1b[2J\x1b[H";
    if (cmd === "help") {
      return "\r\nAvailable preview commands: help, ls, git status, clear";
    }
    if (cmd === "ls") {
      return "\r\nREADME.md  package.json  preview-chart.png  src/";
    }
    if (cmd === "git status") {
      return "\r\nOn branch feat/webhook-retry\r\nnothing to commit, working tree clean";
    }
    return `\r\npreview-shell: echoed "${cmd}"`;
  }

  send(data: string): void {
    if (this.readyState !== OPEN) return;
    let payload = data;
    try {
      const parsed: unknown = JSON.parse(data);
      if (isObjectRecord(parsed) && parsed.type === "resize") return;
      if (isObjectRecord(parsed) && typeof parsed.data === "string") payload = parsed.data;
    } catch {
      // plain terminal keystroke
    }
    this.onInput?.(payload);
    let pendingEcho = "";
    const flushEcho = () => {
      if (!pendingEcho) return;
      const chunk = pendingEcho;
      pendingEcho = "";
      this.onmessage?.({ data: chunk });
    };
    for (let i = 0; i < payload.length; i += 1) {
      const ch = payload[i]!;
      if (ch === "\r" || ch === "\n") {
        if (ch === "\r" && payload[i + 1] === "\n") i += 1;
        flushEcho();
        const out = this.runCommand(this.lineBuffer);
        this.lineBuffer = "";
        if (out === "\x1b[2J\x1b[H") {
          this.onmessage?.({ data: `${out}$ ` });
        } else {
          this.onmessage?.({ data: `${out}\r\n$ ` });
        }
      } else if (ch === "\x03") {
        flushEcho();
        this.lineBuffer = "";
        this.onmessage?.({ data: "^C\r\n$ " });
      } else if (ch === "\x7f" || ch === "\b") {
        flushEcho();
        if (this.lineBuffer.length > 0) {
          this.lineBuffer = this.lineBuffer.slice(0, -1);
          this.onmessage?.({ data: "\b \b" });
        }
      } else {
        this.lineBuffer += ch;
        pendingEcho += ch;
      }
    }
    flushEcho();
  }

  close(): void {
    if (this.releaseHold) {
      this.releaseHold();
      this.releaseHold = null;
    }
    if (this.readyState === CLOSED) return;
    this.readyState = CLOSED;
    queueMicrotask(() => this.onclose?.({}));
  }
}

/**
 * Non-crashing socket returned when a view opens a WebSocket URL that the
 * preview transport does not yet mock. Matches `Transport.openSocket`'s
 * contract by closing asynchronously with code `4404` while surfacing a
 * structured diagnostic in `PreviewBar` instead of white-screening the page.
 */
class UnsupportedMockSocket implements SocketLike {
  readyState = CONNECTING;
  binaryType = "blob";
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;

  constructor(private readonly reason: string) {
    queueMicrotask(() => {
      if (this.readyState === CLOSED) return;
      this.readyState = CLOSED;
      this.onclose?.({ code: 4404, reason: this.reason, wasClean: false });
    });
  }

  send(_data: string): void {
    // Socket never opens; ignore late frames.
  }

  close(): void {
    if (this.readyState === CLOSED) return;
    this.readyState = CLOSED;
    queueMicrotask(() => this.onclose?.({ code: 1000, reason: "closed", wasClean: true }));
  }
}

export interface MockServerOptions {
  /** Machine key used for the generated `MachineDriver` (defaults to `"local"`). */
  machineKey?: MachineKey;
  /** Display name for the mock machine (defaults to `state.settings.hostname`). */
  machineName?: string;
  /** Simulated reply latency in ms when posting a message (`0` disables async reply). */
  replyDelayMs?: number;
  /**
   * How long `setConnectionMode("reconnecting")` holds `/api/events` sockets
   * disconnected before resuming (`3000` ms by default; pass `Infinity` to stay
   * disconnected until manually switched back).
   */
  reconnectHoldMs?: number;
  /**
   * Whether this viewer carries account management rights, matching
   * `HubShell`'s `account.isAdmin !== false` and local `registry.ts`
   * (`canManage: true`). Defaults to `state.cloudStatus.canManage` (`true`)
   * and stays independent of online/offline state.
   */
  canManage?: boolean;
}

export interface MockServerHandle {
  readonly state: MockServerState;
  readonly router: TypedRouter<paths>;
  readonly transport: MockTransport;
  readonly driver: MachineDriver;
  pushSessionsDelta(upserts: SessionSummary[], removed?: string[]): void;
  pushSessionDelta(source: string, id: string, fromIndex: number): void;
  pushSessionState(source: string, id: string): void;
  pushSessionDraft(source: string, id: string, blocks: readonly SessionDraftBlock[]): void;
  pushSessionProgress(source: string, id: string, stage: "copy" | "read", done?: number, total?: number): void;
  pushSettings(info: ServerInfo): void;
  triggerStreamingReply(source: string, id: string, prompt?: string): boolean;
  triggerPermissionPrompt(source: string, id: string, kind?: "claude" | "acp"): SessionPermission | null;
  triggerQuestionPrompt(source: string, id: string): SessionQuestion | null;
  triggerQueuedMessage(source: string, id: string, text?: string): boolean;
  triggerQuotaRotation(source: string, id: string): boolean;
  setConnectionMode(mode: MockConnectionMode): void;
  getConnectionMode(): MockConnectionMode;
  injectNextWriteError(preset: WriteErrorPreset | null, onConsumed?: () => void): void;
  setErrorInterceptor(interceptor: RequestInterceptor | null): void;
  diagnostics(): readonly MockDiagnostic[];
  onDiagnostics(listener: (items: readonly MockDiagnostic[]) => void): () => void;
  clearDiagnostics(): void;
  dispose(): void;
}

export function createMockServer(
  state: MockServerState = createDefaultMockState(),
  options: MockServerOptions = {},
): MockServerHandle {
  const sockets = new Set<MockMuxSocket>();
  const termSockets = new Set<MockTerminalSocket>();
  let holdTerminalFirstFrame = false;
  const heldTerminalFirstFrames = new Set<() => void>();
  const terminalFirstFrameControl = {
    hold: () => {
      holdTerminalFirstFrame = true;
    },
    release: () => {
      holdTerminalFirstFrame = false;
      const pending = [...heldTerminalFirstFrames];
      heldTerminalFirstFrames.clear();
      for (const emit of pending) emit();
    },
    waitingCount: () => heldTerminalFirstFrames.size,
  };
  (
    globalThis as { __previewTerminalFirstFrame?: typeof terminalFirstFrameControl }
  ).__previewTerminalFirstFrame = terminalFirstFrameControl;
  let holdTerminalCreate = false;
  const heldTerminalCreates = new Set<() => void>();
  const terminalReceivedInputs: string[] = [];
  const terminalCreateControl = {
    hold: () => {
      holdTerminalCreate = true;
    },
    release: () => {
      holdTerminalCreate = false;
      const pending = [...heldTerminalCreates];
      heldTerminalCreates.clear();
      for (const resolve of pending) resolve();
    },
    waitingCount: () => heldTerminalCreates.size,
    receivedInput: () => terminalReceivedInputs.join(""),
    clearReceivedInput: () => {
      terminalReceivedInputs.length = 0;
    },
    dropConnections: () => {
      for (const ts of [...termSockets]) ts.close();
      termSockets.clear();
    },
  };
  (
    globalThis as { __previewTerminalCreate?: typeof terminalCreateControl }
  ).__previewTerminalCreate = terminalCreateControl;
  const timers = new Set<ReturnType<typeof setTimeout>>();
  const replyDelayMs = options.replyDelayMs ?? 320;
  const reconnectHoldMs = options.reconnectHoldMs ?? DEFAULT_RECONNECT_HOLD_MS;
  let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  let reconnectHoldActive = state.connectionMode === "reconnecting";
  const diag = createDiagnosticLog(1);
  const recordDiagnostic = diag.record;
  let seq = 1;
  let disposed = false;

  const router = createTypedRouter<paths>({
    onNotFound: ({ method, pathname }) => {
      const detail = `${method} ${pathname}`;
      recordDiagnostic(
        "unhandled-route",
        detail,
        `MockTransport has no mock route registered for ${detail} (returned 404 mock_not_found)`,
      );
    },
  });

  const schedule = (fn: () => void, ms: number) => {
    const timer = setTimeout(() => {
      timers.delete(timer);
      if (!disposed) fn();
    }, ms);
    timers.add(timer);
  };

  const pushSessionsDelta = (upserts: SessionSummary[], removed: string[] = []) => {
    for (const ws of sockets) ws.pushSessionsDelta(upserts, removed);
  };
  const pushSessionDelta = (source: string, id: string, fromIndex: number) => {
    for (const ws of sockets) ws.pushSessionDelta(source, id, fromIndex);
  };
  const pushSessionState = (source: string, id: string) => {
    for (const ws of sockets) ws.pushSessionState(source, id);
  };
  const pushSessionDraft = (source: string, id: string, blocks: readonly SessionDraftBlock[]) => {
    for (const ws of sockets) ws.pushSessionDraft(source, id, blocks);
  };
  const pushSessionProgress = (source: string, id: string, stage: "copy" | "read", done?: number, total?: number) => {
    for (const ws of sockets) ws.pushSessionProgress(source, id, stage, done, total);
  };
  const pushSettings = (info: ServerInfo) => {
    for (const ws of sockets) ws.pushSettings(info);
  };

  function resolveSession(source: string, id: string): SessionRecord | undefined {
    return state.sessions.get(sessionRecordKey(source, id));
  }

  function scheduleMockReply(record: SessionRecord, userPrompt: string): void {
    if (replyDelayMs <= 0) return;
    const { source, id } = record.summary;
    schedule(() => {
      pushSessionDraft(source, id, [{ index: 0, kind: "thinking", thinkingTokens: 140 }]);
    }, Math.max(20, Math.round(replyDelayMs * 0.25)));

    schedule(() => {
      pushSessionDraft(source, id, []);
      const fromIndex = record.items.length;
      const nowIso = new Date().toISOString();
      const snippet = userPrompt.length > 90 ? `${userPrompt.slice(0, 90)}…` : userPrompt;
      const replyItem: TranscriptItem = createTranscriptItem({
        role: "assistant",
        kind: "text",
        text: `Preview mock reply for: "${snippet}"\n\nNo backend server was contacted — this response came from the in-memory \`MockTransport\`.`,
        timestamp: nowIso,
      });
      record.items = [...record.items, replyItem];
      record.sigSeq += 1;
      record.summary = {
        ...record.summary,
        activity: "idle",
        status: "idle",
        resident: createResident({ phase: "idle" }),
        updatedAt: nowIso,
      };
      pushSessionDelta(source, id, fromIndex);
      pushSessionState(source, id);
      pushSessionsDelta([record.summary]);
    }, replyDelayMs);
  }

  // --- Auth, settings & preferences ---

  router.on("get", "/api/auth/status", () => state.authStatus);

  router.on("get", "/api/settings", () => state.settings);

  router.on("get", "/api/prefs", () => state.prefs);

  router.on("put", "/api/prefs", ({ body }) => {
    state.prefs = { ...state.prefs, ...body };
    return state.prefs;
  });

  router.on("get", "/api/composer-prefs", () => state.composerPrefs);

  router.on("put", "/api/composer-prefs/{source}", ({ params, body }) => {
    state.composerPrefs = {
      ...state.composerPrefs,
      defaults: { ...state.composerPrefs.defaults, [params.source]: body },
    };
    return state.composerPrefs;
  });

  router.on("get", "/api/composer-prefs/{source}/{id}", ({ params }) => {
    const key = sessionRecordKey(params.source, params.id);
    return state.composerPrefs.sessions[key] ?? {};
  });

  router.on("put", "/api/composer-prefs/{source}/{id}", ({ params, body }) => {
    const key = sessionRecordKey(params.source, params.id);
    state.composerPrefs = {
      ...state.composerPrefs,
      sessions: { ...state.composerPrefs.sessions, [key]: body },
    };
    return state.composerPrefs;
  });

  // The session's entry alone, as on a device: no default changes with it.
  router.on("put", "/api/composer-prefs/{source}/{id}/session-only", ({ params, body }) => {
    const key = sessionRecordKey(params.source, params.id);
    state.composerPrefs = {
      ...state.composerPrefs,
      sessions: { ...state.composerPrefs.sessions, [key]: { ...state.composerPrefs.sessions[key], ...body } },
    };
    return state.composerPrefs;
  });

  router.on("get", "/api/models", ({ query }) => {
    const source = query.source ?? "claude";
    return state.modelsBySource[source] ?? state.modelsBySource.claude!;
  });

  // --- Sessions ---

  router.on("get", "/api/sessions", ({ query }) => {
    const scope = query.scope ?? "owned";
    const sourceFilter = query.source;
    const needle = (query.q ?? "").toLowerCase();
    const limitRaw = query.limit;
    const limit = limitRaw ? Math.max(1, Math.min(1000, Number.parseInt(limitRaw, 10) || 200)) : 200;
    const rows = [...state.sessions.values()]
      .map((r) => summaryForMode(r, state.connectionMode))
      .filter((row) => {
        if (sourceFilter && row.source !== sourceFilter) return false;
        if (scope !== "all" && row.scope !== scope) return false;
        if (needle && !row.title.toLowerCase().includes(needle) && !(row.cwd ?? "").toLowerCase().includes(needle)) {
          return false;
        }
        return true;
      });
    return { sessions: rows.slice(0, limit), total: rows.length };
  });

  router.on("get", "/api/sessions/recent-cwds", () => ({ cwds: state.recentCwds }));

  router.on("get", "/api/sessions/gone-cwds", () => ({ cwds: state.goneCwds }));

  router.on("post", "/api/sessions/new", ({ body }) => {
    const nowIso = new Date().toISOString();
    const id = `sess-preview-${seq++}`;
    const title = body.text.trim().split("\n")[0]?.slice(0, 72) || "New preview session";
    const summary = createSessionSummary({
      id,
      source: body.source,
      acpAgent: body.acpAgent ?? null,
      accountId: body.accountId ?? null,
      title,
      cwd: body.cwd,
      repoKey: body.cwd,
      createdAt: nowIso,
      updatedAt: nowIso,
      activity: replyDelayMs > 0 ? "working" : "idle",
      status: replyDelayMs > 0 ? "running" : "idle",
      resident: createResident({
        phase: replyDelayMs > 0 ? "working" : "idle",
        turnStartedAt: replyDelayMs > 0 ? nowIso : null,
      }),
    });
    const firstItem = createTranscriptItem({
      role: "user",
      kind: "text",
      text: body.text,
      timestamp: nowIso,
    });
    const boundAccount = body.accountId
      ? state.accounts.accounts.find((a) => a.id === body.accountId)
      : undefined;
    const record = createSessionRecord(summary, [firstItem], {
      cliChoice: {
        model: body.model ?? null,
        effort: body.effort ?? null,
        permission: body.permission ?? "auto",
        at: nowIso,
      },
      account: boundAccount ? { id: boundAccount.id, label: boundAccount.label } : null,
    });
    state.sessions.set(sessionRecordKey(body.source, id), record);
    if (body.cwd && !state.recentCwds.includes(body.cwd)) {
      state.recentCwds = [body.cwd, ...state.recentCwds];
    }
    pushSessionsDelta([summary]);
    scheduleMockReply(record, body.text);
    return { id };
  });

  router.on("get", "/api/sessions/{source}/{id}", ({ params, query, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(404, { error: "session_not_found" });
    const sig = sessionSig(record);
    const fromCopy = record.fromCopy === true || state.connectionMode === "offline-copy";
    const fields = stateFieldsForFrame(record, fromCopy);
    if (query.after !== undefined && query.sig === sig) {
      const at = Number.parseInt(query.after, 10) || 0;
      return {
        ...fields,
        sig,
        items: [],
        startIndex: at,
        endIndex: at,
        totalItems: record.items.length,
        hasMoreBefore: at > 0,
        omittedItems: 0,
        itemsChanged: false,
        reset: false,
      };
    }
    const page = sessionPage(record, record.items.length, PAGE_SIZE);
    return {
      ...fields,
      sig,
      items: page.items,
      startIndex: page.startIndex,
      endIndex: page.endIndex,
      totalItems: page.totalItems,
      hasMoreBefore: page.hasMoreBefore,
      omittedItems: page.omittedItems,
      itemsChanged: true,
      reset: true,
    };
  });

  router.on("get", "/api/sessions/{source}/{id}/history", ({ params, query, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(404, { error: "session_not_found" });
    const before = Number.parseInt(query.before ?? String(record.items.length), 10);
    if (!Number.isInteger(before) || before < 0) {
      return reply(404, { error: "invalid_before" });
    }
    const fromParam = query.from;
    const size =
      fromParam !== undefined && /^\d+$/.test(fromParam)
        ? Math.max(PAGE_SIZE, Math.min(MAX_HISTORY_ITEMS, before - Number.parseInt(fromParam, 10)))
        : PAGE_SIZE;
    const page = sessionPage(record, before, size);
    return {
      sig: sessionSig(record),
      items: page.items,
      startIndex: page.startIndex,
      endIndex: page.endIndex,
      totalItems: page.totalItems,
      hasMoreBefore: page.hasMoreBefore,
      startFp: page.startFp,
    };
  });

  router.on("get", "/api/sessions/{source}/{id}/search", ({ params, query, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(404, { error: "session_not_found" });
    const q = (query.q ?? "").trim();
    const limitRaw = query.limit;
    const limit = limitRaw ? Math.max(1, Math.min(1000, Number.parseInt(limitRaw, 10) || 200)) : 200;
    const needle = q.toLowerCase();
    const matches: components["schemas"]["SearchMatch"][] = [];
    if (needle) {
      record.items.forEach((item, index) => {
        const hay = `${item.text}\n${item.detail ?? ""}`;
        const pos = hay.toLowerCase().indexOf(needle);
        if (pos >= 0) {
          const start = Math.max(0, pos - 24);
          const end = Math.min(hay.length, pos + needle.length + 40);
          matches.push({
            index,
            field: pos < item.text.length ? "text" : "detail",
            role: item.role,
            kind: item.kind,
            snippet: hay.slice(start, end),
            ranges: [[pos - start, pos - start + needle.length]],
            timestamp: item.timestamp,
          });
        }
      });
    }
    const truncated = matches.length > limit;
    return { matches: matches.slice(0, limit), query: q, total: matches.length, truncated };
  });

  // The machine's answer over the record's items (`input-index.ts` ports `inputs.rs`).
  router.on("get", "/api/sessions/{source}/{id}/inputs", ({ params, query, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(404, { error: "session not found" });
    const origin = query.origin;
    if (origin !== undefined && origin !== "person" && origin !== "peer") return reply(400, { error: "origin must be person or peer" });
    const number = (raw: string | undefined) => (raw !== undefined && /^\d+$/.test(raw) ? Number(raw) : null);
    return answerInputs(record.items, 0, sessionSig(record), record.items.length, {
      origin: origin ?? null,
      before: number(query.before),
      limit: number(query.limit),
    });
  });

  router.on("get", "/api/sessions/{source}/{id}/first-unread", ({ params, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(404, { error: "session_not_found" });
    if (!record.summary.unread || record.summary.unreadCount <= 0) {
      return { index: null, count: 0 };
    }
    const index = Math.max(0, record.items.length - record.summary.unreadCount);
    return { index, count: record.summary.unreadCount };
  });

  router.on("post", "/api/sessions/{source}/{id}/seen", ({ params }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return { accepted: false, previousReadAt: null };
    const previous = record.summary.updatedAt;
    if (record.summary.unread || record.summary.unreadCount > 0) {
      record.summary = { ...record.summary, unread: false, unreadCount: 0 };
      pushSessionsDelta([record.summary]);
      pushSessionState(params.source, params.id);
    }
    return { accepted: true, previousReadAt: previous };
  });

  router.on("post", "/api/sessions/{source}/{id}/message", ({ params, body, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(404, { error: "session_not_found" });
    if (!record.canSend) {
      const reason = record.fromCopy
        ? translateOfflineKey(record.sendBlockReason ?? OFFLINE_COPY_SEND_BLOCK_REASON)
        : (record.sendBlockReason ?? "cannot_send");
      return reply(409, { error: reason });
    }
    const nowIso = new Date().toISOString();
    const fromIndex = record.items.length;
    record.items = [
      ...record.items,
      createTranscriptItem({
        role: "user",
        kind: "text",
        text: body.text,
        timestamp: nowIso,
      }),
    ];
    record.sigSeq += 1;
    record.summary = {
      ...record.summary,
      activity: replyDelayMs > 0 ? "working" : "idle",
      status: replyDelayMs > 0 ? "running" : "idle",
      resident: createResident({
        phase: replyDelayMs > 0 ? "working" : "idle",
        turnStartedAt: replyDelayMs > 0 ? nowIso : null,
      }),
      updatedAt: nowIso,
    };
    pushSessionDelta(params.source, params.id, fromIndex);
    pushSessionState(params.source, params.id);
    pushSessionsDelta([record.summary]);
    scheduleMockReply(record, body.text);
    return { accepted: true, queued: false };
  });

  router.on("post", "/api/sessions/{source}/{id}/interrupt", ({ params, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(409, { error: "session_not_found" });
    const nowIso = new Date().toISOString();
    record.summary = {
      ...record.summary,
      activity: "idle",
      status: "idle",
      resident: createResident({ phase: "idle" }),
      updatedAt: nowIso,
    };
    pushSessionDraft(params.source, params.id, []);
    pushSessionState(params.source, params.id);
    pushSessionsDelta([record.summary]);
    return { accepted: true };
  });

  router.on("put", "/api/sessions/{source}/{id}/title", ({ params, body, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(404, { error: "session_not_found" });
    record.summary = { ...record.summary, title: body.title, updatedAt: new Date().toISOString() };
    pushSessionsDelta([record.summary]);
    pushSessionState(params.source, params.id);
    return { title: record.summary.title };
  });

  router.on("put", "/api/sessions/{source}/{id}/pin", ({ params, body, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(404, { error: "session_not_found" });
    record.summary = { ...record.summary, pinned: body.pinned };
    pushSessionsDelta([record.summary]);
    pushSessionState(params.source, params.id);
    return { pinned: body.pinned };
  });

  router.on("post", "/api/sessions/{source}/{id}/archive", ({ params, reply }) => {
    const key = sessionRecordKey(params.source, params.id);
    if (!state.sessions.has(key)) return reply(404, { error: "session_not_found" });
    state.sessions.delete(key);
    pushSessionsDelta([], [key]);
    return { accepted: true };
  });

  router.on("get", "/api/sessions/{source}/{id}/checklist", ({ params, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(404, { error: "session_not_found" });
    return record.checklist;
  });

  router.on("get", "/api/sessions/{source}/{id}/peek", ({ params, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(404, { error: "session_not_found" });
    return record.peek;
  });

  router.on("get", "/api/sessions/{source}/{id}/receipts", ({ params, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(400, { error: "session_not_found" });
    return { receipts: record.receipts, unknown: [] };
  });

  router.on("post", "/api/sessions/{source}/{id}/questions/{requestId}/answer", ({ params, body, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(404, { error: "session_not_found" });
    const q = record.questions.find((entry) => entry.requestId === params.requestId);
    if (!q) return reply(404, { error: "question_not_found" });
    const nowIso = new Date().toISOString();
    let normalizedAnswers: Record<string, string> | null = null;
    if (body.answers) {
      normalizedAnswers = {};
      for (const [k, v] of Object.entries(body.answers)) {
        normalizedAnswers[k] = Array.isArray(v) ? v.join(", ") : v;
      }
    }
    const updated: components["schemas"]["SessionQuestion"] = {
      ...q,
      state: "answered",
      answeredAt: nowIso,
      answeredBy: state.authStatus.user ?? "alex",
      answers: normalizedAnswers,
      response: body.response ?? null,
    };
    record.questions = record.questions.map((entry) => (entry.requestId === params.requestId ? updated : entry));
    recomputeAsking(record, nowIso);
    pushSessionState(params.source, params.id);
    pushSessionsDelta([record.summary]);
    return { delivered: "turn" as const, question: updated };
  });

  router.on("post", "/api/sessions/{source}/{id}/questions/{requestId}/dismiss", ({ params, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(404, { error: "session_not_found" });
    const q = record.questions.find((entry) => entry.requestId === params.requestId);
    if (!q) return reply(404, { error: "question_not_found" });
    const nowIso = new Date().toISOString();
    const updated: components["schemas"]["SessionQuestion"] = {
      ...q,
      state: "dismissed",
      answeredAt: nowIso,
      answeredBy: state.authStatus.user ?? "alex",
    };
    record.questions = record.questions.map((entry) => (entry.requestId === params.requestId ? updated : entry));
    recomputeAsking(record, nowIso);
    pushSessionState(params.source, params.id);
    pushSessionsDelta([record.summary]);
    return { delivered: "none" as const, question: updated };
  });

  function recomputeAsking(record: SessionRecord, nowIso: string) {
    const stillAsking =
      record.questions.some((entry) => entry.state === "pending") ||
      record.permissions.some((entry) => entry.state === "pending");
    const phase = record.summary.resident?.phase ?? "idle";
    record.summary = {
      ...record.summary,
      asking: stillAsking,
      status: stillAsking ? "waiting" : phase === "working" ? "running" : "idle",
      attentionAt: stillAsking ? (record.summary.attentionAt ?? nowIso) : null,
      resident: createResident({ ...record.summary.resident, asking: stillAsking }),
      updatedAt: nowIso,
    };
  };

  router.on("post", "/api/sessions/{source}/{id}/permissions/{requestId}", ({ params, body, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(404, { error: "session_not_found" });
    const perm = record.permissions.find((entry) => entry.requestId === params.requestId);
    if (!perm) return reply(404, { error: "permission_not_found" });
    const nowIso = new Date().toISOString();
    const cancelled = body.cancel === true;
    const updated: components["schemas"]["SessionPermission"] = {
      ...perm,
      state: cancelled ? "cancelled" : "resolved",
      answeredAt: nowIso,
      answeredBy: state.authStatus.user ?? "alex",
      selectedOptionId: cancelled ? null : (body.optionId ?? perm.options[0]?.id ?? null),
    };
    record.permissions = record.permissions.map((entry) =>
      entry.requestId === params.requestId ? updated : entry,
    );
    recomputeAsking(record, nowIso);
    pushSessionState(params.source, params.id);
    pushSessionsDelta([record.summary]);
    return { permission: updated };
  });

  router.on("get", "/api/sessions/{source}/{id}/permissions", ({ params }) => {
    const record = resolveSession(params.source, params.id);
    return { permissions: record?.permissions ?? [] };
  });

  router.on("get", "/api/sessions/{source}/{id}/questions", ({ params }) => {
    const record = resolveSession(params.source, params.id);
    return { questions: record?.questions ?? [] };
  });

  router.on("delete", "/api/sessions/{source}/{id}/queue/{qid}", ({ params, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(404, { error: "session_not_found" });
    const current = record.summary.resident?.queuedMessages ?? [];
    if (!current.some((q) => q.id === params.qid)) {
      return reply(404, { error: "queued_message_not_found" });
    }
    const nextQueue = current.filter((q) => q.id !== params.qid);
    record.summary = {
      ...record.summary,
      resident: createResident({
        ...record.summary.resident,
        queued: nextQueue.length,
        queuedMessages: nextQueue,
      }),
      updatedAt: new Date().toISOString(),
    };
    pushSessionState(params.source, params.id);
    pushSessionsDelta([record.summary]);
    return { accepted: true };
  });

  router.on("post", "/api/sessions/{source}/{id}/queue/{qid}/steer", ({ params, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(404, { error: "session_not_found" });
    const current = record.summary.resident?.queuedMessages ?? [];
    const target = current.find((q) => q.id === params.qid);
    if (!target) return reply(404, { error: "queued_message_not_found" });
    const nextQueue = current.map((q) => (q.id === params.qid ? { ...q, steered: true } : q));
    record.summary = {
      ...record.summary,
      resident: createResident({
        ...record.summary.resident,
        queued: nextQueue.length,
        queuedMessages: nextQueue,
      }),
      updatedAt: new Date().toISOString(),
    };
    pushSessionState(params.source, params.id);
    pushSessionsDelta([record.summary]);
    return { accepted: true };
  });

  router.on("post", "/api/sessions/{source}/{id}/tasks/{taskId}/stop", ({ params }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return { accepted: false };
    const tasks = (record.summary.resident?.tasks ?? []).filter((t) => t.id !== params.taskId);
    const nowIso = new Date().toISOString();
    const fromIndex = record.items.length;
    record.items = [
      ...record.items,
      createTranscriptItem({
        role: "system",
        kind: "text",
        background: true,
        taskId: params.taskId,
        taskStatus: "stopped",
        text: `Background task ${params.taskId} stopped`,
        timestamp: nowIso,
      }),
    ];
    record.sigSeq += 1;
    record.summary = {
      ...record.summary,
      resident: createResident({
        ...record.summary.resident,
        background: tasks.length,
        tasks,
      }),
      updatedAt: nowIso,
    };
    pushSessionDelta(params.source, params.id, fromIndex);
    pushSessionState(params.source, params.id);
    pushSessionsDelta([record.summary]);
    return { accepted: true };
  });

  router.on("get", "/api/sessions/{source}/{id}/agents", ({ params, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(404, { error: "session_not_found" });
    return { agents: record.agentMeta ?? [] };
  });

  router.on("get", "/api/sessions/{source}/{id}/agents/{agentId}", ({ params, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(404, { error: "session_not_found" });
    const transcript = record.agentTranscripts?.[params.agentId];
    if (!transcript) return reply(404, { error: "agent_not_found" });
    return transcript;
  });

  router.on("post", "/api/sessions/{source}/{id}/agents/{agentId}/seen", ({ params }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return { accepted: false, previousReadAt: null };
    const nowIso = new Date().toISOString();
    if (record.summary.children) {
      record.summary = {
        ...record.summary,
        children: record.summary.children.map((child) =>
          child.id === params.agentId ? { ...child, unread: false } : child,
        ),
      };
      pushSessionsDelta([record.summary]);
    }
    return { accepted: true, previousReadAt: nowIso };
  });

  router.on("post", "/api/sessions/{source}/{id}/continue", ({ params, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(404, { error: "session_not_found" });
    const nowIso = new Date().toISOString();
    const newId = `sess-continued-${seq++}`;
    const copySummary = createSessionSummary({
      ...record.summary,
      id: newId,
      title: `${record.summary.title} (continued)`,
      createdAt: nowIso,
      updatedAt: nowIso,
    });
    const copyRecord = createSessionRecord(copySummary, [...record.items], {
      cliChoice: record.cliChoice,
      account: record.account,
    });
    state.sessions.set(sessionRecordKey(copySummary.source, newId), copyRecord);
    pushSessionsDelta([copySummary]);
    return { id: newId, source: copySummary.source };
  });

  router.on("put", "/api/sessions/{source}/{id}/account", ({ params, body, reply }) => {
    const record = resolveSession(params.source, params.id);
    if (!record) return reply(404, { error: "session_not_found" });
    const nextId = body.accountId ?? null;
    const found = nextId ? state.accounts.accounts.find((a) => a.id === nextId) : undefined;
    record.account = found ? { id: found.id, label: found.label } : null;
    record.summary = { ...record.summary, accountId: nextId, updatedAt: new Date().toISOString() };
    pushSessionState(params.source, params.id);
    pushSessionsDelta([record.summary]);
    return { accountId: nextId };
  });

  // --- Accounts, quota & ACP ---

  const parseEnvKeys = (block: string): string[] =>
    block
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter((line) => line && !line.startsWith("#") && line.includes("="))
      .map((line) => line.slice(0, line.indexOf("=")).trim())
      .filter(Boolean);

  router.on("get", "/api/accounts", () => state.accounts);

  router.on("post", "/api/accounts", ({ body, reply }) => {
    const nowIso = new Date().toISOString();
    const provider = body.provider ?? "claude";
    if (body.kind === "local") {
      const existingLocal = state.accounts.accounts.find(
        (a) => (a.provider ?? "claude") === provider && a.kind === "local",
      );
      if (existingLocal) {
        return reply(409, {
          error: "duplicate_account",
          existingLabel: existingLocal.label,
        });
      }
    }
    const id = `acct-${provider}-preview-${seq++}`;
    const envKeys = body.kind === "env" && body.env ? parseEnvKeys(body.env) : undefined;
    if (body.kind === "env" && body.env) {
      state.accountEnvBlocks.set(id, body.env);
    }
    const defaultRotation = provider !== "codex" && body.kind !== "env";
    const created: components["schemas"]["Account"] = {
      id,
      label: body.label.trim() || (body.kind === "local" ? "Local login" : "Preview Account"),
      provider,
      kind: body.kind,
      ...(envKeys ? { envKeys } : {}),
      rotation: body.rotation ?? defaultRotation,
      usageEnabled: body.kind === "local",
      rest: [],
      createdAt: nowIso,
      updatedAt: nowIso,
    };
    state.accounts = {
      ...state.accounts,
      accounts: [...state.accounts.accounts, created],
    };
    return reply(201, created);
  });

  router.on("get", "/api/accounts/start", ({ query }) => {
    const provider = query.provider === "codex" ? "codex" : query.provider === "agy" ? "agy" : "claude";
    return startAccountFor(state.accounts, provider, query.model ?? null);
  });

  router.on("put", "/api/accounts/default", ({ body }) => {
    const provider = body.provider ?? "claude";
    const localRow = state.accounts.accounts.find((a) => (a.provider ?? "claude") === provider && a.kind === "local");
    const nextDefault = body.automatic === true ? null : (body.accountId ?? localRow?.id ?? null);
    const local = state.accounts.local;
    const localIsDefault = Boolean(localRow && nextDefault === localRow.id);
    if (provider === "codex") {
      state.accounts = {
        ...state.accounts,
        defaultCodexAccountId: nextDefault,
        ...(local
          ? {
              local: {
                ...local,
                codex: { ...local.codex, isDefault: localIsDefault },
              },
            }
          : {}),
      };
    } else if (provider === "agy") {
      state.accounts = {
        ...state.accounts,
        defaultAgyAccountId: nextDefault,
        ...(local
          ? {
              local: {
                ...local,
                agy: { ...(local.agy ?? { state: "unknown", rest: [] }), isDefault: localIsDefault },
              },
            }
          : {}),
      };
    } else {
      state.accounts = {
        ...state.accounts,
        defaultAccountId: nextDefault,
        ...(local
          ? {
              local: {
                ...local,
                claude: { ...local.claude, isDefault: localIsDefault },
              },
            }
          : {}),
      };
    }
    return state.accounts;
  });

  router.on("post", "/api/accounts/{id}/agy-login", ({ params, reply }) => {
    if (!state.accounts.accounts.some((a) => a.id === params.id)) {
      return reply(404, { error: "account_not_found" });
    }
    return { terminalId: `term-agy-login-${params.id}` };
  });

  router.on("post", "/api/accounts/{id}/agy-verify", ({ params, reply }) => {
    const existing = state.accounts.accounts.find((a) => a.id === params.id);
    if (!existing) {
      return reply(404, { error: "account_not_found" });
    }
    state.accounts = {
      ...state.accounts,
      accounts: state.accounts.accounts.map((a) => (a.id === params.id ? { ...a, usageEnabled: true } : a)),
    };
    return { loggedIn: true };
  });

  router.on("get", "/api/accounts/limit-events", () => state.accountLimitEvents);

  router.on("get", "/api/accounts/{id}/limit-events", ({ params, reply }) => {
    if (!state.accounts.accounts.some((a) => a.id === params.id)) {
      return reply(404, { error: "account_not_found" });
    }
    return {
      events: state.accountLimitEvents.events.filter((ev) => ev.accountId === params.id),
    };
  });

  router.on("get", "/api/accounts/{id}/env", ({ params, reply }) => {
    const existing = state.accounts.accounts.find((a) => a.id === params.id);
    if (!existing) return reply(404, { error: "account_not_found" });
    const env =
      state.accountEnvBlocks.get(params.id) ??
      (existing.envKeys ?? []).map((key) => `${key}=preview-value`).join("\n");
    return { env };
  });

  router.on("delete", "/api/accounts/{id}/rest", ({ params, query, reply }) => {
    const existing = state.accounts.accounts.find((a) => a.id === params.id);
    if (!existing) return reply(404, { error: "account_not_found" });
    const scope = query.scope;
    const nextRest = scope ? existing.rest.filter((r) => r.scope !== scope) : [];
    state.accounts = {
      ...state.accounts,
      accounts: state.accounts.accounts.map((a) => (a.id === params.id ? { ...a, rest: nextRest } : a)),
    };
    return state.accounts;
  });

  router.on("patch", "/api/accounts/{id}", ({ params, body, reply }) => {
    const existing = state.accounts.accounts.find((a) => a.id === params.id);
    if (!existing) return reply(404, { error: "account_not_found" });
    let nextEnvKeys = existing.envKeys;
    if (body.env !== undefined) {
      state.accountEnvBlocks.set(params.id, body.env);
      nextEnvKeys = parseEnvKeys(body.env);
    }
    const updated: components["schemas"]["Account"] = {
      ...existing,
      ...(body.label !== undefined ? { label: body.label } : {}),
      ...(body.rotation !== undefined ? { rotation: body.rotation } : {}),
      ...(nextEnvKeys !== undefined ? { envKeys: nextEnvKeys } : {}),
      ...(body.autoCompactWindow === null
        ? { autoCompactWindow: undefined }
        : body.autoCompactWindow !== undefined
          ? { autoCompactWindow: body.autoCompactWindow }
          : {}),
      updatedAt: new Date().toISOString(),
    };
    state.accounts = {
      ...state.accounts,
      accounts: state.accounts.accounts.map((a) => (a.id === params.id ? updated : a)),
    };
    return updated;
  });

  router.on("delete", "/api/accounts/{id}", ({ params, reply }) => {
    if (!state.accounts.accounts.some((a) => a.id === params.id)) {
      return reply(404, { error: "account_not_found" });
    }
    state.accountEnvBlocks.delete(params.id);
    state.accounts = {
      ...state.accounts,
      accounts: state.accounts.accounts.filter((a) => a.id !== params.id),
      defaultAccountId: state.accounts.defaultAccountId === params.id ? null : state.accounts.defaultAccountId,
      defaultCodexAccountId:
        state.accounts.defaultCodexAccountId === params.id ? null : state.accounts.defaultCodexAccountId,
      defaultAgyAccountId:
        state.accounts.defaultAgyAccountId === params.id ? null : state.accounts.defaultAgyAccountId,
    };
    return { accepted: true };
  });

  router.on("get", "/api/stats/quota", () => state.quota);

  router.on("get", "/api/stats/usage", ({ query }) => {
    const rawDays = query.days ? Number.parseInt(query.days, 10) : 30;
    const days = Number.isFinite(rawDays) && rawDays > 0 ? Math.min(MAX_USAGE_STATS_DAYS, rawDays) : 30;
    if (state.usageStatsByDays[days]) {
      return state.usageStatsByDays[days]!;
    }
    return createUsageStatsForDays(createClock(), days);
  });

  router.on("get", "/api/acp/agents", () => state.acpAgents);

  router.on("put", "/api/acp/agents/{id}", ({ params, body }) => {
    const existing = state.acpAgents.agents.find((a) => a.id === params.id);
    const preset = state.acpAgents.presets.find((p) => p.id === params.id);
    const envNames =
      body.env === ""
        ? []
        : body.env !== undefined
          ? parseEnvKeys(body.env)
          : (existing?.envNames ?? []);
    const updated: components["schemas"]["AcpAgentInfo"] = {
      id: params.id,
      name: body.name !== undefined ? body.name || preset?.name || params.id : (existing?.name ?? preset?.name ?? params.id),
      command: body.command ?? existing?.command ?? preset?.command ?? params.id,
      args: body.args ?? existing?.args ?? preset?.args ?? [],
      envNames,
      ...(existing?.note ? { note: existing.note } : preset?.note ? { note: preset.note } : {}),
      ...(existing?.lastCheck ? { lastCheck: existing.lastCheck } : {}),
    };
    const exists = state.acpAgents.agents.some((a) => a.id === params.id);
    state.acpAgents = {
      ...state.acpAgents,
      agents: exists
        ? state.acpAgents.agents.map((a) => (a.id === params.id ? updated : a))
        : [...state.acpAgents.agents, updated],
    };
    return updated;
  });

  router.on("delete", "/api/acp/agents/{id}", ({ params, reply }) => {
    if (!state.acpAgents.agents.some((a) => a.id === params.id)) {
      return reply(404, { error: "acp_agent_not_found" });
    }
    state.acpCheckDetails.delete(params.id);
    state.acpAgents = {
      ...state.acpAgents,
      agents: state.acpAgents.agents.filter((a) => a.id !== params.id),
    };
    return { accepted: true };
  });

  router.on("get", "/api/acp/agents/{id}/check", ({ params, reply }) => {
    const agent = state.acpAgents.agents.find((a) => a.id === params.id);
    if (!agent) return reply(404, { error: "acp_agent_not_found" });
    const detail = state.acpCheckDetails.get(params.id) ?? agent.lastCheck;
    if (!detail) return reply(404, { error: "no_check_recorded" });
    return detail;
  });

  router.on("post", "/api/acp/agents/{id}/check", ({ params, reply }) => {
    const agent = state.acpAgents.agents.find((a) => a.id === params.id);
    if (!agent) return reply(404, { error: "acp_agent_not_found" });
    const check: components["schemas"]["AcpCheck"] = {
      state: "ready",
      checkedAt: new Date().toISOString(),
      resolvedPath: `/usr/local/bin/${agent.command}`,
      protocolVersion: 1,
      agentInfo: { name: agent.command, title: agent.name, version: "1.4.0" },
      capabilities: {
        audio: false,
        embeddedContext: true,
        image: true,
        loadSession: true,
        mcpHttp: true,
        mcpSse: false,
      },
    };
    state.acpCheckDetails.set(params.id, check);
    state.acpAgents = {
      ...state.acpAgents,
      agents: state.acpAgents.agents.map((a) => (a.id === params.id ? { ...a, lastCheck: check } : a)),
    };
    return check;
  });

  registerVoiceRoutes(router, state);

  router.on("get", "/api/mcp-servers", () => ({
    servers: state.mcpServers.servers.map((server) =>
      server.lastCheck
        ? {
            ...server,
            lastCheck: {
              checkedAt: server.lastCheck.checkedAt,
              state: server.lastCheck.state,
              ...(server.lastCheck.protocolVersion ? { protocolVersion: server.lastCheck.protocolVersion } : {}),
              ...(server.lastCheck.serverName ? { serverName: server.lastCheck.serverName } : {}),
              ...(server.lastCheck.serverVersion ? { serverVersion: server.lastCheck.serverVersion } : {}),
              ...(server.lastCheck.toolCount != null ? { toolCount: server.lastCheck.toolCount } : {}),
              ...(server.lastCheck.toolNames ? { toolNames: server.lastCheck.toolNames } : {}),
            },
          }
        : server,
    ),
  }));

  router.on("put", "/api/mcp-servers/{id}", ({ params, body, reply }) => {
    const existing = state.mcpServers.servers.find((s) => s.id === params.id);
    const transport = body.transport ?? existing?.transport;
    if (!transport) return reply(400, { error: "invalid_mcp_server" });
    const now = new Date().toISOString();
    const headerNames =
      body.headers !== undefined ? body.headers.map((h) => h.name) : (existing?.headerNames ?? []);
    const envNames =
      body.env === ""
        ? []
        : body.env !== undefined
          ? parseEnvKeys(body.env)
          : (existing?.envNames ?? []);
    const timeoutSecs =
      body.timeoutSecs === null
        ? undefined
        : body.timeoutSecs !== undefined
          ? body.timeoutSecs
          : existing?.timeoutSecs;
    const updated: components["schemas"]["McpServerInfo"] = {
      id: params.id,
      name: body.name !== undefined ? body.name || params.id : (existing?.name ?? params.id),
      enabled: body.enabled ?? existing?.enabled ?? true,
      transport,
      agents: body.agents ?? existing?.agents ?? [],
      headerNames,
      envNames,
      ...(transport === "http" ? { url: body.url ?? existing?.url ?? "" } : {}),
      ...(transport === "stdio"
        ? {
            command: body.command ?? existing?.command ?? "",
            args: body.args ?? existing?.args ?? [],
            argsCount: (body.args ?? existing?.args ?? []).length,
          }
        : {}),
      ...(timeoutSecs !== undefined ? { timeoutSecs } : {}),
      ...(existing?.lastCheck ? { lastCheck: existing.lastCheck } : {}),
      createdAt: existing?.createdAt ?? now,
      updatedAt: now,
    };
    const exists = state.mcpServers.servers.some((s) => s.id === params.id);
    state.mcpServers = {
      servers: (exists
        ? state.mcpServers.servers.map((s) => (s.id === params.id ? updated : s))
        : [...state.mcpServers.servers, updated]
      ).sort((a, b) => a.id.localeCompare(b.id)),
    };
    return updated;
  });

  router.on("delete", "/api/mcp-servers/{id}", ({ params, reply }) => {
    if (!state.mcpServers.servers.some((s) => s.id === params.id)) {
      return reply(404, { error: "mcp_server_not_found" });
    }
    state.mcpCheckDetails.delete(params.id);
    state.mcpServers = {
      servers: state.mcpServers.servers.filter((s) => s.id !== params.id),
    };
    return { accepted: true };
  });

  router.on("get", "/api/mcp-servers/{id}/check", ({ params, reply }) => {
    const server = state.mcpServers.servers.find((s) => s.id === params.id);
    if (!server) return reply(404, { error: "mcp_server_not_found" });
    const detail = state.mcpCheckDetails.get(params.id) ?? server.lastCheck;
    if (!detail) return reply(404, { error: "no_check_recorded" });
    return detail;
  });

  router.on("post", "/api/mcp-servers/{id}/check", async ({ params, reply }) => {
    const delay = state.mcpCheckDelay;
    if (delay?.id === params.id) await new Promise<void>((resolve) => schedule(resolve, delay.ms));
    const server = state.mcpServers.servers.find((s) => s.id === params.id);
    if (!server) return reply(404, { error: "mcp_server_not_found" });
    const check: components["schemas"]["McpServerCheck"] = {
      state: "ready",
      checkedAt: new Date().toISOString(),
      protocolVersion: "2025-03-26",
      serverName: server.name,
      serverVersion: "1.0.0",
      toolCount: 3,
      toolNames: ["search", "read_item", "list_items"],
    };
    state.mcpCheckDetails.set(params.id, check);
    state.mcpServers = {
      servers: state.mcpServers.servers.map((s) => (s.id === params.id ? { ...s, lastCheck: check } : s)),
    };
    return check;
  });

  router.on("get", "/api/mcp-servers/import/candidates", () => {
    const existingIds = new Set(state.mcpServers.servers.map((s) => s.id));
    return {
      sources: state.mcpImportCandidates.sources,
      candidates: state.mcpImportCandidates.candidates.map((candidate) => ({
        ...candidate,
        alreadyExists: candidate.alreadyExists || existingIds.has(candidate.suggestedId),
      })),
    };
  });

  router.on("post", "/api/mcp-servers/import/run", ({ body, reply }) => {
    if (!body.items.length || body.items.length > 32) {
      return reply(400, { error: "invalid_import_batch" });
    }
    const seenIds = new Set<string>();
    const results: components["schemas"]["McpImportItemResult"][] = [];
    const runCheck = body.runCheck ?? true;
    const now = new Date().toISOString();

    for (const item of body.items) {
      const candidate = state.mcpImportCandidates.candidates.find(
        (c) => c.source === item.source && c.rawName === item.rawName,
      );
      const targetId = (item.id ?? candidate?.suggestedId ?? item.rawName).trim();
      if (!targetId || seenIds.has(targetId)) {
        return reply(400, { error: "duplicate_target_id" });
      }
      seenIds.add(targetId);

      if (!candidate) {
        results.push({
          source: item.source,
          rawName: item.rawName,
          id: targetId,
          status: "failed",
          reason: "not_found",
        });
        continue;
      }
      if (candidate.unsupportedReason || !candidate.transport) {
        results.push({
          source: item.source,
          rawName: item.rawName,
          id: targetId,
          status: "failed",
          reason: candidate.unsupportedReason ?? "invalid_config",
        });
        continue;
      }
      const existing = state.mcpServers.servers.find((s) => s.id === targetId);
      if (existing && !item.overwrite) {
        results.push({
          source: item.source,
          rawName: item.rawName,
          id: targetId,
          status: "skipped",
          reason: "already_exists",
        });
        continue;
      }
      const enabled = item.enabled ?? candidate.suggestedEnabled;
      const check: components["schemas"]["McpServerCheck"] | undefined =
        runCheck && enabled
          ? {
              state: "ready",
              checkedAt: now,
              protocolVersion: "2025-03-26",
              serverName: item.name ?? candidate.rawName,
              serverVersion: "1.0.0",
              toolCount: 3,
              toolNames: ["search_items", "read_entry", "list_entries"],
            }
          : undefined;
      const saved: components["schemas"]["McpServerInfo"] = {
        id: targetId,
        name: item.name ?? candidate.rawName,
        enabled,
        transport: candidate.transport,
        agents: item.agents ?? [],
        headerNames: candidate.headerNames,
        envNames: candidate.envNames,
        ...(candidate.transport === "http" ? { url: candidate.url ?? "" } : {}),
        ...(candidate.transport === "stdio"
          ? {
              command: candidate.command ?? "",
              argsCount: candidate.argsCount ?? 0,
            }
          : {}),
        ...(check ? { lastCheck: check } : {}),
        createdAt: existing?.createdAt ?? now,
        updatedAt: now,
      };
      if (check) state.mcpCheckDetails.set(targetId, check);
      state.mcpServers = {
        servers: (existing
          ? state.mcpServers.servers.map((s) => (s.id === targetId ? saved : s))
          : [...state.mcpServers.servers, saved]
        ).sort((a, b) => a.id.localeCompare(b.id)),
      };
      results.push({
        source: item.source,
        rawName: item.rawName,
        id: targetId,
        status: "imported",
        server: saved,
        ...(check ? { check } : {}),
      });
    }
    return { results };
  });

  // --- Auth sessions, cloud, plugins, auxiliary tabs & setup ---

  router.on("get", "/api/auth/sessions", () => state.authSessions);

  router.on("delete", "/api/auth/sessions/{id}", ({ params, reply }) => {
    if (!state.authSessions.sessions.some((s) => s.id === params.id)) {
      return reply(404, { error: "auth_session_not_found" });
    }
    state.authSessions = {
      sessions: state.authSessions.sessions.filter((s) => s.id !== params.id),
    };
    return { accepted: true };
  });

  router.on("get", "/api/cloud", () => state.cloudStatus);

  router.on("post", "/api/cloud/aggregator", ({ body }) => {
    state.cloudStatus = {
      ...state.cloudStatus,
      aggregator: {
        ...state.cloudStatus.aggregator,
        enabled: body.enabled,
        state: body.enabled ? "running" : "off",
      },
    };
    return state.cloudStatus;
  });

  router.on("put", "/api/cloud/access", ({ body, reply }) => {
    if (!state.cloudStatus.accounts.some((a) => a.user === body.user)) {
      return reply(404, { error: "user_not_found" });
    }
    state.cloudStatus = {
      ...state.cloudStatus,
      accounts: state.cloudStatus.accounts.map((a) =>
        a.user === body.user ? { ...a, remote: body.remote } : a,
      ),
      remoteAccess: state.cloudStatus.remoteAccess.map((r) =>
        r.user === body.user ? { ...r, remote: body.remote } : r,
      ),
    };
    return state.cloudStatus;
  });

  router.on("get", "/api/plugins", () => state.plugins);

  router.on("put", "/api/plugins/{id}/enabled", ({ params, body, reply }) => {
    const existing = state.plugins.plugins.find((p) => p.id === params.id);
    if (!existing) return reply(404, { error: "plugin_not_found" });
    const updated = { ...existing, enabled: body.enabled, switchedOn: body.enabled };
    state.plugins = {
      plugins: state.plugins.plugins.map((p) => (p.id === params.id ? updated : p)),
    };
    state.serverInfo = { ...state.serverInfo, plugins: state.plugins.plugins };
    pushSettings(state.serverInfo);
    return updated;
  });

  router.on("put", "/api/plugins/{id}/cloud", ({ params, body, reply }) => {
    const existing = state.plugins.plugins.find((p) => p.id === params.id);
    if (!existing) return reply(404, { error: "plugin_not_found" });
    const updated = { ...existing, cloud: body.cloud };
    state.plugins = {
      plugins: state.plugins.plugins.map((p) => (p.id === params.id ? updated : p)),
    };
    state.serverInfo = { ...state.serverInfo, plugins: state.plugins.plugins };
    pushSettings(state.serverInfo);
    return updated;
  });

  router.on("get", "/api/apps", () => state.apps);

  router.on("get", "/api/screens", () => state.screens);

  router.on("post", "/api/screens", ({ body }) => {
    const nowIso = new Date().toISOString();
    const screen: components["schemas"]["Screen"] = {
      id: `scr-preview-${seq++}`,
      title: body?.title ?? "Workspace",
      revision: 1,
      createdAt: nowIso,
      updatedAt: nowIso,
    };
    state.screens = {
      listRevision: state.screens.listRevision + 1,
      screens: [...state.screens.screens, screen],
    };
    return screen;
  });

  router.on("patch", "/api/screens/{id}", ({ params, body, reply }) => {
    const existing = state.screens.screens.find((s) => s.id === params.id);
    if (!existing) return reply(404, { error: "screen_not_found" });
    if (body.baseRevision !== existing.revision) {
      return reply(409, { error: "screen_conflict", screen: existing });
    }
    const updated: components["schemas"]["Screen"] = {
      ...existing,
      ...(body.title !== undefined ? { title: body.title } : {}),
      ...(body.emoji !== undefined ? { emoji: body.emoji || undefined } : {}),
      ...(body.layout !== undefined ? { layout: body.layout } : {}),
      revision: existing.revision + 1,
      updatedAt: new Date().toISOString(),
    };
    state.screens = {
      ...state.screens,
      screens: state.screens.screens.map((s) => (s.id === params.id ? updated : s)),
    };
    return updated;
  });

  router.on("delete", "/api/screens/{id}", ({ params, reply }) => {
    if (!state.screens.screens.some((s) => s.id === params.id)) {
      return reply(404, { error: "screen_not_found" });
    }
    state.screens = {
      listRevision: state.screens.listRevision + 1,
      screens: state.screens.screens.filter((s) => s.id !== params.id),
    };
    return { accepted: true };
  });

  router.on("put", "/api/screens/order", ({ body }) => {
    const byId = new Map(state.screens.screens.map((s) => [s.id, s]));
    const ordered: components["schemas"]["Screen"][] = [];
    for (const id of body.ids) {
      const hit = byId.get(id);
      if (hit) {
        ordered.push(hit);
        byId.delete(id);
      }
    }
    for (const rest of byId.values()) ordered.push(rest);
    state.screens = {
      listRevision: state.screens.listRevision + 1,
      screens: ordered,
    };
    return state.screens;
  });

  router.on("get", "/api/terminals", () => state.terminals);

  router.on("post", "/api/terminals", async ({ body }) => {
    if (holdTerminalCreate) {
      await new Promise<void>((resolve) => {
        heldTerminalCreates.add(resolve);
      });
    }
    const term: components["schemas"]["TerminalInfo"] = {
      id: `term-preview-${seq++}`,
      title: body?.title ?? "shell",
      cwd: body?.cwd ?? SYNTHETIC_PROJECTS.shopApi,
      createdAt: new Date().toISOString(),
    };
    state.terminals = { terminals: [...state.terminals.terminals, term] };
    return term;
  });

  router.on("patch", "/api/terminals/{id}", ({ params, body, reply }) => {
    const existing = state.terminals.terminals.find((t) => t.id === params.id);
    if (!existing) return reply(404, { error: "terminal_not_found" });
    const updated = { ...existing, title: body.title };
    state.terminals = {
      terminals: state.terminals.terminals.map((t) => (t.id === params.id ? updated : t)),
    };
    return updated;
  });

  router.on("delete", "/api/terminals/{id}", ({ params, reply }) => {
    if (!state.terminals.terminals.some((t) => t.id === params.id)) {
      return reply(404, { error: "terminal_not_found" });
    }
    state.terminals = {
      terminals: state.terminals.terminals.filter((t) => t.id !== params.id),
    };
    return { accepted: true };
  });

  router.on("get", "/api/chats", () => state.chats);

  const isPdfPath = (filePath: string): boolean => /\.pdf$/i.test(filePath);
  const hasPdfMagic = (body: string | ArrayBuffer): boolean => {
    if (typeof body === "string") return body.startsWith("%PDF-");
    const bytes = new Uint8Array(body);
    return (
      bytes.length >= 5 &&
      bytes[0] === 0x25 &&
      bytes[1] === 0x50 &&
      bytes[2] === 0x44 &&
      bytes[3] === 0x46 &&
      bytes[4] === 0x2d
    );
  };

  router.on("post", "/api/chats/new", ({ body, reply }) => {
    if (body.backend === "claude" && body.files?.length) {
      const utf8 = new TextDecoder("utf-8", { fatal: true });
      for (const filePath of body.files) {
        const blob = state.blobs.get(filePath);
        const name = filePath.split("/").pop() ?? filePath;
        const isImg = blob
          ? blob.contentType.startsWith("image/")
          : /\.(?:png|jpe?g|gif|webp|svg|avif)$/i.test(name);
        if (isImg) continue;
        if (isPdfPath(filePath)) {
          if (blob && !hasPdfMagic(blob.body)) {
            return reply(400, { error: `${name} is not a valid PDF document` });
          }
          continue;
        }
        if (blob) {
          if (typeof blob.body !== "string") {
            try {
              utf8.decode(blob.body);
            } catch {
              return reply(400, { error: `${name} is not a UTF-8 text file a claude chat can take` });
            }
          }
        } else if (name.endsWith(".bin")) {
          return reply(400, { error: `${name} is not a UTF-8 text file a claude chat can take` });
        }
      }
    }
    const nowIso = new Date().toISOString();
    const id = `chat-${body.backend}-preview-${seq++}`;
    if (body.backend === "api") {
      const model = body.model ?? state.chatProvider.model ?? "preview-balanced";
      const chat: components["schemas"]["ApiChat"] = {
        id,
        title: body.text?.trim().slice(0, 64) || "New instant chat",
        model,
        createdAt: nowIso,
        updatedAt: nowIso,
        messages: [],
      };
      state.apiChats.set(id, chat);
      state.chats = {
        chats: [
          { id, kind: "api", model, title: chat.title, updatedAt: nowIso },
          ...state.chats.chats,
        ],
      };
      return { id, kind: "api" as const };
    }
    const source = body.backend;
    const summary = createSessionSummary({
      id,
      source,
      title: body.text?.trim().slice(0, 64) || `New ${source} chat`,
      createdAt: nowIso,
      updatedAt: nowIso,
    });
    const items = body.text
      ? [createTranscriptItem({ role: "user", kind: "text", text: body.text, timestamp: nowIso })]
      : [];
    const record = createSessionRecord(summary, items);
    state.sessions.set(sessionRecordKey(source, id), record);
    state.chats = {
      chats: [
        { id, kind: source, model: body.model ?? null, title: summary.title, updatedAt: nowIso },
        ...state.chats.chats,
      ],
    };
    pushSessionsDelta([summary]);
    if (body.text) scheduleMockReply(record, body.text);
    return { id, kind: source };
  });

  router.on("get", "/api/api-chats/{id}", ({ params, reply }) => {
    const chat = state.apiChats.get(params.id);
    if (!chat) return reply(404, { error: "chat_not_found" });
    return chat;
  });

  router.on("delete", "/api/api-chats/{id}", ({ params, reply }) => {
    if (!state.apiChats.has(params.id)) return reply(404, { error: "chat_not_found" });
    state.apiChats.delete(params.id);
    state.chats = { chats: state.chats.chats.filter((c) => c.id !== params.id) };
    return { accepted: true };
  });

  router.on("get", "/api/chat-provider", () => state.chatProvider);

  router.on("put", "/api/chat-provider", ({ body }) => {
    state.chatProvider = {
      baseUrl: body.baseUrl !== undefined ? body.baseUrl : state.chatProvider.baseUrl,
      model: body.model !== undefined ? body.model : state.chatProvider.model,
      hasKey: body.apiKey !== undefined ? body.apiKey.length > 0 : state.chatProvider.hasKey,
    };
    return state.chatProvider;
  });

  router.on("get", "/api/chat-provider/models", () => state.chatModels);

  registerScheduleRoutes(router, state, (prefix) => `${prefix}-${seq++}`);

  router.on("get", "/api/notify/config", () => state.notifyConfig);

  router.on("put", "/api/notify/config", ({ body }) => {
    const endpointChanged = body.endpoint !== undefined;
    const hasEndpoint = endpointChanged ? body.endpoint!.length > 0 : state.notifyConfig.hasEndpoint;
    state.notifyConfig = {
      baseUrl: body.baseUrl ?? state.notifyConfig.baseUrl,
      enabled: body.enabled ?? state.notifyConfig.enabled,
      hasEndpoint,
      endpointMask: endpointChanged
        ? hasEndpoint
          ? `${body.baseUrl ?? state.notifyConfig.baseUrl}/•••••mock`
          : ""
        : state.notifyConfig.endpointMask,
    };
    return state.notifyConfig;
  });

  router.on("post", "/api/notify/test", () => ({ accepted: true }));

  router.on("get", "/api/fs/list", ({ query, reply }) => {
    const raw = query.path;
    const requested = !raw || raw === "~" ? state.settings.homeDir : raw;
    const found = state.fs.dirs[requested];
    if (!found) return reply(400, { error: "not_found" });
    return found;
  });

  router.on("get", "/api/fs/read", ({ query, reply }) => {
    const requested = query.path || "";
    const found = state.fs.files[requested];
    if (!found) return reply(400, { error: "not_found" });
    return found;
  });

  router.on("post", "/api/fs/upload", async ({ query, request, reply }) => {
    const dir = query.dir || state.settings.homeDir;
    const targetDir = state.fs.dirs[dir];
    if (!targetDir) return reply(400, { error: "dir_not_found" });
    const ct = (request.headers.get("content-type") ?? "").toLowerCase();
    let name = `upload-${seq++}.txt`;
    let contentType = ct || "application/octet-stream";
    let bytes: ArrayBuffer;
    if (ct.includes("multipart/form-data")) {
      const form = await request.formData();
      const field = form.get("file");
      if (field instanceof Blob) {
        if ("name" in field && typeof field.name === "string" && field.name.trim()) {
          name = field.name.trim();
        }
        contentType = field.type || "application/octet-stream";
        bytes = await field.arrayBuffer();
      } else {
        bytes = new ArrayBuffer(0);
      }
    } else {
      bytes = await request.arrayBuffer();
    }
    const fullPath = `${dir.replace(/\/$/, "")}/${name}`;
    const nowIso = new Date().toISOString();
    state.blobs.set(fullPath, { contentType, body: bytes });
    if (!targetDir.entries.some((e) => e.name === name)) {
      targetDir.entries = [
        ...targetDir.entries,
        { name, kind: "file", sizeBytes: bytes.byteLength, mtime: nowIso },
      ];
    }
    if (contentType.startsWith("text/") || /\.(?:md|ts|tsx|js|json|txt)$/i.test(name)) {
      state.fs.files[fullPath] = {
        path: fullPath,
        binary: false,
        content: new TextDecoder().decode(bytes),
        sizeBytes: bytes.byteLength,
        mtime: nowIso,
        truncated: false,
      };
    }
    return { path: fullPath, sizeBytes: bytes.byteLength };
  });

  router.on("get", "/api/setup/progress", () => state.setupProgress);

  router.on("put", "/api/setup/progress", ({ body }) => {
    state.setupProgress = body;
    return state.setupProgress;
  });

  router.on("get", "/api/setup/tools", () => state.toolsReport);

  router.on("post", "/api/setup/tools/rescan", () => state.toolsReport);

  router.on("get", "/api/setup/projects/recent", () => state.recentFolders);

  router.on("get", "/api/setup/commands", () => state.setupCommands);

  // --- Attachment upload & binary download routes (OpenAPI-locked) ---

  router.on("post", "/api/uploads", async ({ request }) => {
    const ct = (request.headers.get("content-type") ?? "").toLowerCase();
    let name = `upload-${seq++}.bin`;
    let contentType = ct || "application/octet-stream";
    let bytes: ArrayBuffer;
    if (ct.includes("multipart/form-data")) {
      const form = await request.formData();
      const field = form.get("file");
      if (field instanceof Blob) {
        if ("name" in field && typeof field.name === "string" && field.name.trim()) {
          name = field.name.trim();
        }
        contentType = field.type || "application/octet-stream";
        bytes = await field.arrayBuffer();
      } else {
        bytes = new ArrayBuffer(0);
      }
    } else {
      bytes = await request.arrayBuffer();
    }
    const uploadPath = `${SYNTHETIC_HOST.homeDir}/.droppen/uploads/${name}`;
    state.blobs.set(uploadPath, { contentType, body: bytes });
    const isImage =
      contentType.startsWith("image/") || /\.(?:png|jpe?g|gif|webp|svg|avif)$/i.test(name);
    return {
      isImage,
      name,
      path: uploadPath,
      sizeBytes: bytes.byteLength,
    };
  });

  router.onRaw("get", "/api/fs/download", ({ query }) => {
    const requested = query.path ?? "";
    const inline = query.inline === "true" || query.inline === "1";
    const blob = state.blobs.get(requested);
    if (blob) {
      return new Response(blob.body, {
        status: 200,
        headers: {
          "content-type": blob.contentType,
          "content-disposition": inline ? "inline" : "attachment",
        },
      });
    }
    const file = state.fs.files[requested];
    if (file) {
      return new Response(file.content, {
        status: 200,
        headers: {
          "content-type": "text/plain; charset=utf-8",
          "content-disposition": inline ? "inline" : "attachment",
        },
      });
    }
    return new Response(JSON.stringify({ error: "not_found" }), {
      status: 404,
      headers: { "content-type": "application/json" },
    });
  });

  // --- Instant Chat SSE (`POST /api/api-chats/{id}/message`) ---
  // Note: this streaming SSE endpoint is intentionally not modeled in OpenAPI
  // `schema.d.ts` (see `web/src/features/chat/api-chat-view.tsx`), so we handle
  // it explicitly in `transport.fetch` with strongly typed `ApiChatStreamEvent`
  // frames (`delta` -> `done`), persisting both user + assistant messages before
  // closing the stream.
  const handleApiChatMessageSse = async (chatId: string, request: Request): Promise<Response> => {
    const chat = state.apiChats.get(chatId);
    if (!chat) {
      return new Response(JSON.stringify({ error: "chat_not_found" }), {
        status: 404,
        headers: { "content-type": "application/json" },
      });
    }
    let prompt = "";
    try {
      const parsed: unknown = await request.json();
      if (isObjectRecord(parsed) && typeof parsed.text === "string") {
        prompt = parsed.text;
      }
    } catch {
      return new Response(JSON.stringify({ error: "invalid_json" }), {
        status: 400,
        headers: { "content-type": "application/json" },
      });
    }
    const nowIso = new Date().toISOString();
    const snippet = prompt.length > 80 ? `${prompt.slice(0, 80)}…` : prompt;
    const chunks = [
      `Preview SSE reply for "${snippet}":\n\n`,
      "1. Streamed in-memory via `text/event-stream` (`data: {\"type\":\"delta\",...}`).\n",
      "2. Zero external API calls were made — both messages are persisted in mock state on stream close.",
    ];
    const fullReply = chunks.join("");
    const encoder = new TextEncoder();
    const cadenceMs = replyDelayMs > 0 ? Math.min(45, Math.max(15, Math.round(replyDelayMs / 6))) : 0;

    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        const pushEvent = (evt: ApiChatStreamEvent) => {
          controller.enqueue(encoder.encode(`data: ${JSON.stringify(evt)}\n\n`));
        };
        const finalize = () => {
          const doneIso = new Date().toISOString();
          chat.messages = [
            ...chat.messages,
            { role: "user", content: prompt, at: nowIso },
            { role: "assistant", content: fullReply, at: doneIso },
          ];
          chat.updatedAt = doneIso;
          if (chat.title === "New instant chat" && prompt.trim()) {
            chat.title = prompt.trim().slice(0, 64);
          }
          state.chats = {
            chats: state.chats.chats.map((c) =>
              c.id === chatId ? { ...c, title: chat.title, updatedAt: doneIso } : c,
            ),
          };
          pushEvent({ type: "done", content: fullReply });
          controller.close();
        };

        if (cadenceMs === 0) {
          for (const chunk of chunks) pushEvent({ type: "delta", text: chunk });
          finalize();
          return;
        }

        let idx = 0;
        const step = () => {
          if (disposed) {
            try {
              controller.close();
            } catch {
              // already closed
            }
            return;
          }
          if (idx < chunks.length) {
            pushEvent({ type: "delta", text: chunks[idx]! });
            idx += 1;
            schedule(step, cadenceMs);
          } else {
            finalize();
          }
        };
        schedule(step, cadenceMs);
      },
    });

    return new Response(stream, {
      status: 200,
      headers: { "content-type": "text/event-stream; charset=utf-8" },
    });
  };

  // --- Reactive MachineInfo store + one-shot write-error & offline-copy gate ---

  const machineKey = options.machineKey ?? "local";
  const machineName = options.machineName ?? state.settings.hostname;
  const canManage = options.canManage ?? state.cloudStatus.canManage;

  const buildMachineInfo = (mode: MockConnectionMode): MachineInfo => {
    if (mode === "offline-copy") {
      return {
        key: machineKey,
        name: machineName,
        state: "offline",
        since: Date.now() - 120_000,
        copyAsOf: Date.now() - 180_000,
        canManage,
        live: "copy",
      };
    }
    if (mode === "reconnecting") {
      return {
        key: machineKey,
        name: machineName,
        state: "online",
        since: Date.now(),
        canManage,
        live: "connecting",
      };
    }
    return {
      key: machineKey,
      name: machineName,
      state: "online",
      since: 0,
      canManage,
      live: "live",
    };
  };

  const infoStore = createStore<MachineInfo>(buildMachineInfo(state.connectionMode), shallowEqual);
  const modeListeners = new Set<(mode: CloudMode) => void>();
  let currentCloudMode: CloudMode = state.connectionMode === "offline-copy" ? "offline" : "live";

  const syncCloudMode = (next: CloudMode): void => {
    if (next === currentCloudMode) return;
    currentCloudMode = next;
    for (const listener of [...modeListeners]) listener(next);
  };

  let oneShotError: { preset: WriteErrorPreset; onConsumed?: () => void } | null = null;
  let customInterceptor: RequestInterceptor | null = null;

  const isWriteMethod = (method: string) =>
    method === "POST" || method === "PUT" || method === "PATCH" || method === "DELETE";

  const presetErrorResponse = (preset: WriteErrorPreset): Response => {
    if (preset === "503-offline") {
      return machineOffline(translateOfflineKey(OFFLINE_UNAVAILABLE_HINT));
    }
    const map: Record<Exclude<WriteErrorPreset, "503-offline">, { status: number; error: string; message: string }> = {
      "403-limited": {
        status: 403,
        error: "limited_device",
        message: "Preview injected error: this device has limited access (403).",
      },
      "412-stale": {
        status: 412,
        error: "stale",
        message: "Preview injected error: stale revision precondition failed (412).",
      },
      "500-internal": {
        status: 500,
        error: "internal_error",
        message: "Preview injected error: synthetic internal server failure (500).",
      },
    };
    const spec = map[preset];
    return new Response(JSON.stringify({ error: spec.error, message: spec.message, hint: spec.message }), {
      status: spec.status,
      headers: { "content-type": "application/json" },
    });
  };

  const checkWriteGuards = async (request: Request, url: URL): Promise<Response | null> => {
    if (customInterceptor) {
      const custom = await customInterceptor(request, url);
      if (custom) return custom;
    }
    if (
      oneShotError &&
      isWriteMethod(request.method.toUpperCase()) &&
      !url.pathname.endsWith("/seen")
    ) {
      const hit = oneShotError;
      oneShotError = null;
      hit.onConsumed?.();
      return presetErrorResponse(hit.preset);
    }
    if (
      state.connectionMode === "offline-copy" &&
      isWriteMethod(request.method.toUpperCase()) &&
      !url.pathname.endsWith("/seen")
    ) {
      return machineOffline(translateOfflineKey(OFFLINE_UNAVAILABLE_HINT));
    }
    return null;
  };

  // --- Live interactive triggers (called from PreviewBar & unit tests) ---

  const triggerStreamingReply = (
    source: string,
    id: string,
    prompt = "Explain how retry jitter bounds behave under burst load",
  ): boolean => {
    const record = resolveSession(source, id);
    if (!record) return false;
    const nowIso = new Date().toISOString();
    const userIdx = record.items.length;
    record.items = [
      ...record.items,
      createTranscriptItem({ role: "user", kind: "text", text: prompt, timestamp: nowIso }),
    ];
    record.sigSeq += 1;
    record.summary = {
      ...record.summary,
      activity: "working",
      status: "running",
      resident: createResident({ ...record.summary.resident, phase: "working", turnStartedAt: nowIso }),
      updatedAt: nowIso,
    };
    pushSessionDelta(source, id, userIdx);
    pushSessionState(source, id);
    pushSessionsDelta([record.summary]);

    const stepMs = replyDelayMs > 0 ? Math.max(40, Math.round(replyDelayMs * 0.45)) : 0;
    const toolId = `tu-live-stream-${seq++}`;

    const emitDraft = () => {
      pushSessionDraft(source, id, [{ index: 0, kind: "thinking", thinkingTokens: 164 }]);
    };
    const emitTool = () => {
      pushSessionDraft(source, id, [{ index: 0, kind: "thinking", thinkingTokens: 312 }]);
      const from = record.items.length;
      const t = new Date().toISOString();
      record.items = [
        ...record.items,
        createTranscriptItem({
          role: "assistant",
          kind: "tool_use",
          toolName: "Read",
          toolUseId: toolId,
          text: "src/retry.ts",
          detail: JSON.stringify({ file_path: `${SYNTHETIC_PROJECTS.shopApi}/src/retry.ts` }, null, 2),
          timestamp: t,
        }),
        createTranscriptItem({
          role: "user",
          kind: "tool_result",
          toolName: "Read",
          resultOf: toolId,
          text: "Read 11 lines from src/retry.ts",
          detail: "export function nextBackoffMs(attempt, policy, random = Math.random) { ... }",
          timestamp: t,
        }),
      ];
      record.sigSeq += 1;
      pushSessionDelta(source, id, from);
    };
    const emitFinal = () => {
      pushSessionDraft(source, id, []);
      const from = record.items.length;
      const t = new Date().toISOString();
      record.items = [
        ...record.items,
        createTranscriptItem({
          role: "assistant",
          kind: "text",
          text: "Live streamed reply complete: half-jitter spreads burst retries uniformly across `[50%, 100%]` of each capped backoff step.",
          timestamp: t,
        }),
      ];
      record.sigSeq += 1;
      record.summary = {
        ...record.summary,
        activity: "idle",
        status: "idle",
        resident: createResident({ ...record.summary.resident, phase: "idle", turnStartedAt: null }),
        updatedAt: t,
      };
      pushSessionDelta(source, id, from);
      pushSessionState(source, id);
      pushSessionsDelta([record.summary]);
    };

    if (stepMs === 0) {
      emitDraft();
      emitTool();
      emitFinal();
    } else {
      emitDraft();
      schedule(emitTool, stepMs);
      schedule(emitFinal, stepMs * 2);
    }
    return true;
  };

  const triggerPermissionPrompt = (
    source: string,
    id: string,
    kind: "claude" | "acp" = "claude",
  ): SessionPermission | null => {
    const record = resolveSession(source, id);
    if (!record) return null;
    const nowIso = new Date().toISOString();
    const requestId = `req-perm-live-${seq++}`;
    const perm: SessionPermission =
      kind === "acp"
        ? {
            requestId,
            state: "pending",
            title: "ACP tool requests workspace write",
            toolName: "acp:apply_patch",
            toolCallId: `tu-acp-perm-${seq}`,
            reason: "Triggered from preview bar (ACP permission card)",
            input: JSON.stringify({ file: "src/retry.ts", mode: "patch" }, null, 2),
            options: [
              { id: "allow_once", kind: "allow_once", name: "Allow once" },
              { id: "reject_once", kind: "reject_once", name: "Reject" },
            ],
            selectedOptionId: null,
            createdAt: nowIso,
            answeredAt: null,
            answeredBy: null,
          }
        : {
            requestId,
            state: "pending",
            title: "Run synthetic integration command",
            toolName: "Bash",
            toolCallId: `tu-claude-perm-${seq}`,
            reason: "Triggered from preview bar (Claude permission card)",
            input: JSON.stringify({ command: "pnpm --filter shop-api test:smoke" }, null, 2),
            options: [
              { id: "allow_once", kind: "allow_once", name: "Allow once" },
              { id: "allow_always", kind: "allow_always", name: "Always allow" },
              { id: "reject_once", kind: "reject_once", name: "Deny" },
            ],
            selectedOptionId: null,
            createdAt: nowIso,
            answeredAt: null,
            answeredBy: null,
          };
    record.permissions = [...record.permissions, perm];
    recomputeAsking(record, nowIso);
    pushSessionState(source, id);
    pushSessionsDelta([record.summary]);
    return perm;
  };

  const triggerQuestionPrompt = (source: string, id: string): SessionQuestion | null => {
    const record = resolveSession(source, id);
    if (!record) return null;
    const nowIso = new Date().toISOString();
    const requestId = `req-q-live-${seq++}`;
    const toolUseId = `tu-q-live-${seq}`;
    const question: SessionQuestion = {
      requestId,
      toolUseId,
      state: "pending",
      createdAt: nowIso,
      answeredAt: null,
      answeredBy: null,
      answers: null,
      response: null,
      questions: [
        {
          header: "Preview action",
          question: "Which follow-up check should run next?",
          multiSelect: false,
          options: [
            { label: "Run contract tests", description: "Verify OpenAPI + WS consumers" },
            { label: "Capture screenshots", description: "Desktop 1440 + mobile 390" },
          ],
        },
      ],
    };
    const fromIndex = record.items.length;
    record.items = [
      ...record.items,
      createTranscriptItem({
        role: "assistant",
        kind: "tool_use",
        toolName: "AskUserQuestion",
        toolUseId,
        text: "Which follow-up check should run next?",
        question: question.questions,
        timestamp: nowIso,
      }),
    ];
    record.sigSeq += 1;
    record.questions = [...record.questions, question];
    recomputeAsking(record, nowIso);
    pushSessionDelta(source, id, fromIndex);
    pushSessionState(source, id);
    pushSessionsDelta([record.summary]);
    return question;
  };

  const triggerQueuedMessage = (
    source: string,
    id: string,
    text = "Queued follow-up from preview bar — verify steer and cancel",
  ): boolean => {
    const record = resolveSession(source, id);
    if (!record) return false;
    const nowIso = new Date().toISOString();
    const existing = record.summary.resident?.queuedMessages ?? [];
    const nextQueue = [...existing, { id: `q-live-${seq++}`, text, steered: false }];
    record.summary = {
      ...record.summary,
      activity: "working",
      status: "running",
      resident: createResident({
        ...record.summary.resident,
        phase: "working",
        queued: nextQueue.length,
        queuedMessages: nextQueue,
        turnStartedAt: record.summary.resident?.turnStartedAt ?? nowIso,
      }),
      updatedAt: nowIso,
    };
    pushSessionState(source, id);
    pushSessionsDelta([record.summary]);
    return true;
  };

  const triggerQuotaRotation = (source: string, id: string): boolean => {
    const record = resolveSession(source, id);
    if (!record) return false;
    const nowIso = new Date().toISOString();
    const nextUntil = createClock().hoursFromNow(2);
    const fromAccount =
      state.accounts.accounts.find((a) => a.id === record.account?.id) ??
      state.accounts.accounts.find((a) => a.id === "acct-claude-work") ??
      { id: "acct-claude-work", label: "Work Pro" };
    const toAccount =
      state.accounts.accounts.find((a) => a.id === "acct-claude-team") ??
      state.accounts.accounts.find((a) => a.provider === "claude" && a.id !== fromAccount.id) ??
      state.accounts.accounts.find((a) => a.provider === "claude") ??
      { id: "acct-claude-team", label: "Team Gateway" };
    record.rotation = {
      at: nowIso,
      class: "session",
      from: { id: fromAccount.id, label: fromAccount.label },
      to: { id: toAccount.id, label: toAccount.label },
      outcome: "switched",
      trigger: "limit",
      scope: "all",
      untilAt: nextUntil,
      interruptedTasks: 0,
      usedPercent: 100,
    };
    record.account = { id: toAccount.id, label: toAccount.label };
    record.summary = { ...record.summary, accountId: toAccount.id, updatedAt: nowIso };
    state.accountLimitEvents = {
      events: [
        {
          id: 200 + seq++,
          accountId: fromAccount.id,
          source,
          model: record.cliChoice?.model ?? null,
          class: "session",
          scope: "all",
          sessionId: id,
          observedAt: nowIso,
          untilAt: nextUntil,
          raw: "Triggered preview quota rotation: 5h window reached 100%",
        },
        ...state.accountLimitEvents.events,
      ],
    };
    pushSessionState(source, id);
    pushSessionsDelta([record.summary]);
    return true;
  };

  const clearReconnectTimer = (): void => {
    if (reconnectTimer !== null) {
      clearTimeout(reconnectTimer);
      timers.delete(reconnectTimer);
      reconnectTimer = null;
    }
  };

  const releaseHeldSockets = (): void => {
    reconnectHoldActive = false;
    for (const ws of sockets) ws.releaseOpen();
  };

  const setConnectionMode = (mode: MockConnectionMode): void => {
    clearReconnectTimer();
    state.connectionMode = mode;
    infoStore.set(buildMachineInfo(mode));
    syncCloudMode(mode === "offline-copy" ? "offline" : "live");
    if (mode === "reconnecting") {
      reconnectHoldActive = reconnectHoldMs > 0;
      for (const ws of [...sockets]) ws.closeForReconnect();
      if (Number.isFinite(reconnectHoldMs) && reconnectHoldMs > 0) {
        const timer = setTimeout(() => {
          timers.delete(timer);
          if (reconnectTimer === timer) reconnectTimer = null;
          if (disposed || state.connectionMode !== "reconnecting") return;
          state.connectionMode = "online";
          infoStore.set(buildMachineInfo("online"));
          releaseHeldSockets();
        }, reconnectHoldMs);
        timers.add(timer);
        reconnectTimer = timer;
      }
      return;
    }
    releaseHeldSockets();
    const offlineCopy = mode === "offline-copy";
    pushSettings({
      ...state.serverInfo,
      ...(offlineCopy ? { fromCopy: true } : {}),
    });
    pushSessionsDelta([...state.sessions.values()].map((r) => summaryForMode(r, mode)));
    for (const record of state.sessions.values()) {
      pushSessionState(record.summary.source, record.summary.id);
    }
  };

  const transport: MockTransport = {
    tunneled: true,
    get current(): CloudMode {
      return currentCloudMode;
    },
    onMode(fn: (mode: CloudMode) => void): () => void {
      modeListeners.add(fn);
      return () => modeListeners.delete(fn);
    },
    fetch: async (request) => {
      const url = new URL(request.url, "http://preview.invalid");
      const guarded = await checkWriteGuards(request, url);
      if (guarded) return guarded;
      const sseMatch =
        request.method.toUpperCase() === "POST"
          ? /^\/api\/api-chats\/([^/]+)\/message$/.exec(url.pathname)
          : null;
      if (sseMatch) {
        return handleApiChatMessageSse(decodeURIComponent(sseMatch[1]!), request);
      }
      return router.handle(request);
    },
    socketUrl: async (path) => path,
    openSocket: (url) => {
      const pathname = new URL(url, "http://preview.invalid").pathname;
      if (pathname === "/api/events") {
        const ws = new MockMuxSocket(
          state,
          (closed) => sockets.delete(closed),
          reconnectHoldActive,
          (raw) => {
            const snippet = raw.length > 80 ? `${raw.slice(0, 77)}...` : raw;
            recordDiagnostic(
              "unknown-frame",
              snippet,
              `MockMuxSocket ignored unrecognized client frame: ${snippet}`,
            );
          },
        );
        sockets.add(ws);
        if (state.versionDriftTo && state.connectionMode === "online") {
          const driftVersion = state.versionDriftTo;
          schedule(() => {
            if (ws.readyState === OPEN) {
              ws.pushSettings({ ...state.serverInfo, serverVersion: driftVersion });
            }
          }, 250);
        }
        return ws;
      }
      const termMatch = /^\/api\/terminals\/([^/]+)\/ws$/.exec(pathname);
      if (termMatch) {
        const termId = decodeURIComponent(termMatch[1]!);
        const found = state.terminals.terminals.find((t) => t.id === termId);
        const term = new MockTerminalSocket(
          found?.cwd ?? SYNTHETIC_PROJECTS.shopApi,
          found?.title ?? "preview-shell",
          Boolean(found),
          (emit) => {
            if (!holdTerminalFirstFrame) return null;
            heldTerminalFirstFrames.add(emit);
            return () => void heldTerminalFirstFrames.delete(emit);
          },
          (input) => {
            terminalReceivedInputs.push(input);
          },
          state.terminalReplays?.[termId],
        );
        termSockets.add(term);
        return term;
      }
      if (pathname === "/api/agg/ws" && state.gateway) return new MockGatewaySocket(state.gateway);
      const message = `MockTransport does not mock socket "${pathname}" (closed with 4404)`;
      recordDiagnostic("unsupported-socket", pathname, message);
      return new UnsupportedMockSocket(message);
    },
  };

  const handleLanguageChanged = (): void => {
    if (disposed) return;
    for (const record of state.sessions.values()) {
      if (state.connectionMode === "offline-copy" || record.fromCopy === true) {
        pushSessionState(record.summary.source, record.summary.id);
      }
    }
  };
  i18next.on("languageChanged", handleLanguageChanged);

  const dispose = () => {
    if (disposed) return;
    disposed = true;
    i18next.off("languageChanged", handleLanguageChanged);
    clearReconnectTimer();
    modeListeners.clear();
    for (const timer of timers) clearTimeout(timer);
    timers.clear();
    for (const ws of [...sockets]) ws.close();
    sockets.clear();
    for (const ts of [...termSockets]) ts.close();
    termSockets.clear();
    heldTerminalFirstFrames.clear();
    const g = globalThis as {
      __previewTerminalFirstFrame?: typeof terminalFirstFrameControl;
      __previewTerminalCreate?: typeof terminalCreateControl;
    };
    if (g.__previewTerminalFirstFrame === terminalFirstFrameControl) {
      delete g.__previewTerminalFirstFrame;
    }
    heldTerminalCreates.clear();
    if (g.__previewTerminalCreate === terminalCreateControl) {
      delete g.__previewTerminalCreate;
    }
  };

  const driver: MachineDriver = {
    info: infoStore,
    ensureLive: () => undefined,
    dispose,
  };

  return {
    state,
    router,
    transport,
    driver,
    pushSessionsDelta,
    pushSessionDelta,
    pushSessionState,
    pushSessionDraft,
    pushSessionProgress,
    pushSettings,
    triggerStreamingReply,
    triggerPermissionPrompt,
    triggerQuestionPrompt,
    triggerQueuedMessage,
    triggerQuotaRotation,
    setConnectionMode,
    getConnectionMode: () => state.connectionMode,
    injectNextWriteError: (preset, onConsumed) => {
      oneShotError = preset ? { preset, onConsumed } : null;
    },
    setErrorInterceptor: (fn) => {
      customInterceptor = fn;
    },
    diagnostics: diag.list,
    onDiagnostics: diag.subscribe,
    clearDiagnostics: diag.clear,
    dispose,
  };
}
