/**
 * In-memory `Transport`, `MachineDriver`, and strongly typed `/api/events?v=2`
 * mux socket backed by OpenAPI-verified REST handlers.
 */
import type { components, paths } from "@/api/schema";
import type {
  GlobalFeedClientFrame,
  GlobalFeedServerFrame,
  GlobalFeedSubRequest,
  ServerInfo,
} from "@/app/global-feed";
import {
  MAX_HISTORY_ITEMS,
  RESUME_OVERLAP,
  type SessionDraftBlock,
  type SessionStateFields,
} from "@/features/sessions/session-feed-state";
import type { MachineKey } from "@/lib/machines/key";
import type { MachineDriver } from "@/lib/machines/registry";
import type { MachineInfo } from "@/lib/machines/runtime";
import { constantStore } from "@/lib/machines/store";
import type { SocketLike, Transport } from "@/lib/transport/types";
import { createClock, SYNTHETIC_HOST, SYNTHETIC_PROJECTS, type Clock } from "./datasets/common";
import {
  createCoreSessions,
  createResident,
  createSessionRecord,
  createSessionSummary,
  createTranscriptItem,
  type SessionRecord,
  type SessionSummary,
  type TranscriptItem,
} from "./datasets/sessions";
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
  createScheduledTasks,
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
import { createTypedRouter, type RequestInterceptor, type TypedRouter } from "./typed-router";

const CONNECTING = 0;
const OPEN = 1;
const CLOSED = 3;
const PAGE_SIZE = 200;
const MIN_LIMIT = 20;

export interface MockBlobEntry {
  readonly contentType: string;
  readonly body: string | ArrayBuffer;
}

export interface MockServerState {
  authStatus: components["schemas"]["AuthStatus"];
  settings: components["schemas"]["Settings"];
  serverInfo: ServerInfo;
  prefs: components["schemas"]["Prefs"];
  composerPrefs: components["schemas"]["ComposerPrefs"];
  modelsBySource: Record<string, components["schemas"]["ModelList"]>;
  accounts: components["schemas"]["AccountList"];
  quota: components["schemas"]["Quota"];
  accountLimitEvents: components["schemas"]["AccountLimitEventList"];
  acpAgents: components["schemas"]["AcpAgentList"];
  cloudStatus: components["schemas"]["CloudStatus"];
  plugins: components["schemas"]["PluginList"];
  scheduledTasks: components["schemas"]["ScheduledTaskList"];
  notifyConfig: components["schemas"]["NotifyConfigInfo"];
  usageStats: components["schemas"]["UsageStats"];
  fs: SyntheticFs;
  terminals: components["schemas"]["TerminalList"];
  chats: components["schemas"]["ChatList"];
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
  const blobs = new Map<string, MockBlobEntry>([
    [
      `${SYNTHETIC_HOST.homeDir}/.droppen/uploads/preview-sample.svg`,
      { contentType: "image/svg+xml", body: previewSvg },
    ],
  ]);

  return {
    authStatus: createAuthStatus(),
    settings,
    serverInfo: createServerInfo(settings),
    prefs: createPrefs(),
    composerPrefs: createComposerPrefs(),
    modelsBySource: createModelsBySource(),
    accounts: createAccounts(clock),
    quota: createQuota(clock),
    accountLimitEvents: createAccountLimitEvents(),
    acpAgents: createAcpAgents(clock),
    cloudStatus: createCloudStatus(),
    plugins: createPlugins(),
    scheduledTasks: createScheduledTasks(),
    notifyConfig: createNotifyConfig(),
    usageStats: createUsageStats(clock),
    fs: createSyntheticFs(clock),
    terminals: createTerminals(clock),
    chats: createChats(),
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
  };
}

function sessionSig(record: SessionRecord): string {
  return `preview:${record.summary.source}:${record.summary.id}:${record.sigSeq}`;
}

function prefixFingerprint(record: SessionRecord, endIndex: number): string {
  const cut = Math.max(0, endIndex - RESUME_OVERLAP);
  return `fp:${record.sigSeq}:${cut}`;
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
  private highestSub = 0;

  constructor(
    private readonly state: MockServerState,
    private readonly onClosed: (socket: MockMuxSocket) => void,
  ) {
    queueMicrotask(() => this.open());
  }

  private open(): void {
    if (this.readyState !== CONNECTING) return;
    this.readyState = OPEN;
    this.onopen?.({});
    this.emit({ type: "hello", features: ["sub", "ping"], compress: null });
    this.emit({ ...this.state.serverInfo, type: "settings" });
    this.emit({
      type: "sessions:snapshot",
      sessions: [...this.state.sessions.values()].map((r) => r.summary),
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
    for (const ch of this.channels.values()) {
      if (ch.source !== source || ch.id !== id) continue;
      this.emit({
        sub: ch.sub,
        type: "state",
        ...stateFieldsOf(record),
      });
    }
  }

  pushSessionDraft(source: string, id: string, blocks: readonly SessionDraftBlock[]): void {
    for (const ch of this.channels.values()) {
      if (ch.source !== source || ch.id !== id) continue;
      this.emit({
        sub: ch.sub,
        type: "draft",
        blocks,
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
    if (!frame) return;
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
      const total = record.items.length;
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
          ...stateFieldsOf(record),
        });
        return;
      }
      const page = sessionPage(record, total, limit);
      this.emit({
        sub: req.sub,
        type: "snapshot",
        sig: sessionSig(record),
        ...stateFieldsOf(record),
        ...page,
      });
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

  close(): void {
    if (this.readyState === CLOSED) return;
    this.readyState = CLOSED;
    this.channels.clear();
    this.onClosed(this);
    queueMicrotask(() => this.onclose?.({}));
  }
}

/** Lightweight terminal socket for `/api/terminals/{id}/ws` preview playback. */
export class MockTerminalSocket implements SocketLike {
  readyState = CONNECTING;
  binaryType = "blob";
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;

  constructor(private readonly cwd: string) {
    queueMicrotask(() => {
      if (this.readyState !== CONNECTING) return;
      this.readyState = OPEN;
      this.onopen?.({});
      this.onmessage?.({
        data: `preview-shell (${SYNTHETIC_HOST.hostname}) ${this.cwd}\r\n$ `,
      });
    });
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
    if (payload === "\r" || payload === "\n") {
      this.onmessage?.({ data: "\r\n$ " });
    } else {
      this.onmessage?.({ data: payload });
    }
  }

  close(): void {
    if (this.readyState === CLOSED) return;
    this.readyState = CLOSED;
    queueMicrotask(() => this.onclose?.({}));
  }
}

export interface MockServerOptions {
  /** Machine key used for the generated `MachineDriver` (defaults to `"local"`). */
  machineKey?: MachineKey;
  /** Display name for the mock machine (defaults to `state.settings.hostname`). */
  machineName?: string;
  /** Simulated reply latency in ms when posting a message (`0` disables async reply). */
  replyDelayMs?: number;
}

export interface MockServerHandle {
  readonly state: MockServerState;
  readonly router: TypedRouter<paths>;
  readonly transport: Transport;
  readonly driver: MachineDriver;
  pushSessionsDelta(upserts: SessionSummary[], removed?: string[]): void;
  pushSessionDelta(source: string, id: string, fromIndex: number): void;
  pushSessionState(source: string, id: string): void;
  pushSessionDraft(source: string, id: string, blocks: readonly SessionDraftBlock[]): void;
  pushSettings(info: ServerInfo): void;
  setErrorInterceptor(interceptor: RequestInterceptor | null): void;
  dispose(): void;
}

export function createMockServer(
  state: MockServerState = createDefaultMockState(),
  options: MockServerOptions = {},
): MockServerHandle {
  const router = createTypedRouter<paths>();
  const sockets = new Set<MockMuxSocket>();
  const termSockets = new Set<MockTerminalSocket>();
  const timers = new Set<ReturnType<typeof setTimeout>>();
  const replyDelayMs = options.replyDelayMs ?? 320;
  let seq = 1;
  let disposed = false;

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
      .map((r) => r.summary)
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
    if (query.after !== undefined && query.sig === sig) {
      const at = Number.parseInt(query.after, 10) || 0;
      return {
        ...stateFieldsOf(record),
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
      ...stateFieldsOf(record),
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
      return reply(409, { error: record.sendBlockReason ?? "cannot_send" });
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
    const stillAsking = record.questions.some((entry) => entry.state === "pending");
    record.summary = {
      ...record.summary,
      asking: stillAsking,
      status: stillAsking ? "waiting" : "idle",
      attentionAt: stillAsking ? record.summary.attentionAt : null,
      resident: createResident({ ...record.summary.resident, asking: stillAsking }),
      updatedAt: nowIso,
    };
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
    const stillAsking = record.questions.some((entry) => entry.state === "pending");
    record.summary = {
      ...record.summary,
      asking: stillAsking,
      status: stillAsking ? "waiting" : "idle",
      attentionAt: stillAsking ? record.summary.attentionAt : null,
      resident: createResident({ ...record.summary.resident, asking: stillAsking }),
      updatedAt: nowIso,
    };
    pushSessionState(params.source, params.id);
    pushSessionsDelta([record.summary]);
    return { delivered: "none" as const, question: updated };
  });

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
    pushSessionState(params.source, params.id);
    pushSessionsDelta([record.summary]);
    return { permission: updated };
  });

  // --- Accounts, quota & ACP ---

  router.on("get", "/api/accounts", () => state.accounts);

  router.on("get", "/api/accounts/start", ({ query }) => {
    const provider = query.provider === "codex" ? "codex" : "claude";
    const accountId =
      provider === "codex" ? state.accounts.defaultCodexAccountId : state.accounts.defaultAccountId;
    return {
      accountId,
      model: null,
      placed: false,
      reason: accountId ? ("default" as const) : ("local" as const),
    };
  });

  router.on("put", "/api/accounts/default", ({ body }) => {
    const provider = body.provider ?? "claude";
    if (provider === "codex") {
      state.accounts = { ...state.accounts, defaultCodexAccountId: body.accountId ?? null };
    } else {
      state.accounts = { ...state.accounts, defaultAccountId: body.accountId ?? null };
    }
    return state.accounts;
  });

  router.on("get", "/api/accounts/limit-events", () => state.accountLimitEvents);

  router.on("patch", "/api/accounts/{id}", ({ params, body, reply }) => {
    const existing = state.accounts.accounts.find((a) => a.id === params.id);
    if (!existing) return reply(404, { error: "account_not_found" });
    const updated: components["schemas"]["Account"] = {
      ...existing,
      ...(body.label !== undefined ? { label: body.label } : {}),
      ...(body.rotation !== undefined ? { rotation: body.rotation } : {}),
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
    state.accounts = {
      ...state.accounts,
      accounts: state.accounts.accounts.filter((a) => a.id !== params.id),
      defaultAccountId: state.accounts.defaultAccountId === params.id ? null : state.accounts.defaultAccountId,
      defaultCodexAccountId:
        state.accounts.defaultCodexAccountId === params.id ? null : state.accounts.defaultCodexAccountId,
    };
    return { accepted: true };
  });

  router.on("get", "/api/stats/quota", () => state.quota);

  router.on("get", "/api/stats/usage", () => state.usageStats);

  router.on("get", "/api/acp/agents", () => state.acpAgents);

  // --- Cloud, plugins, auxiliary tabs & setup ---

  router.on("get", "/api/cloud", () => state.cloudStatus);

  router.on("get", "/api/plugins", () => state.plugins);

  router.on("put", "/api/plugins/{id}/enabled", ({ params, body, reply }) => {
    const existing = state.plugins.plugins.find((p) => p.id === params.id);
    if (!existing) return reply(404, { error: "plugin_not_found" });
    const updated = { ...existing, enabled: body.enabled, switchedOn: body.enabled };
    state.plugins = {
      plugins: state.plugins.plugins.map((p) => (p.id === params.id ? updated : p)),
    };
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

  router.on("get", "/api/terminals", () => state.terminals);

  router.on("post", "/api/terminals", ({ body }) => {
    const term: components["schemas"]["TerminalInfo"] = {
      id: `term-preview-${seq++}`,
      title: body?.title ?? "shell",
      cwd: body?.cwd ?? SYNTHETIC_PROJECTS.shopApi,
      createdAt: new Date().toISOString(),
    };
    state.terminals = { terminals: [...state.terminals.terminals, term] };
    return term;
  });

  router.on("get", "/api/chats", () => state.chats);

  router.on("get", "/api/chat-provider", () => state.chatProvider);

  router.on("get", "/api/chat-provider/models", () => state.chatModels);

  router.on("get", "/api/scheduled-tasks", () => state.scheduledTasks);

  router.on("get", "/api/notify/config", () => state.notifyConfig);

  router.on("get", "/api/fs/list", ({ query, reply }) => {
    const requested = query.path || state.settings.homeDir;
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

  router.on("get", "/api/setup/progress", () => state.setupProgress);

  router.on("put", "/api/setup/progress", ({ body }) => {
    state.setupProgress = body;
    return state.setupProgress;
  });

  router.on("get", "/api/setup/tools", () => state.toolsReport);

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

  const transport: Transport = {
    tunneled: true,
    fetch: (request) => router.handle(request),
    socketUrl: async (path) => path,
    openSocket: (url) => {
      const pathname = new URL(url, "http://preview.invalid").pathname;
      if (pathname === "/api/events") {
        const ws = new MockMuxSocket(state, (closed) => sockets.delete(closed));
        sockets.add(ws);
        return ws;
      }
      if (pathname.startsWith("/api/terminals/")) {
        const term = new MockTerminalSocket(SYNTHETIC_PROJECTS.shopApi);
        termSockets.add(term);
        return term;
      }
      throw new Error(`MockTransport: unsupported socket URL "${url}"`);
    },
  };

  const machineKey = options.machineKey ?? "local";
  const machineInfo: MachineInfo = {
    key: machineKey,
    name: options.machineName ?? state.settings.hostname,
    state: "online",
    since: 0,
    canManage: true,
    live: "live",
  };

  const dispose = () => {
    if (disposed) return;
    disposed = true;
    for (const timer of timers) clearTimeout(timer);
    timers.clear();
    for (const ws of [...sockets]) ws.close();
    sockets.clear();
    for (const ts of [...termSockets]) ts.close();
    termSockets.clear();
  };

  const driver: MachineDriver = {
    info: constantStore(machineInfo),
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
    pushSettings,
    setErrorInterceptor: (fn) => router.setInterceptor(fn),
    dispose,
  };
}
