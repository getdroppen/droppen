/**
 * The product tour's scenarios: the Mac app signed in to an account with two
 * more computers, and the same account on my.droppen.app, in a desktop browser
 * and on a phone. The pictures on the homepage, in the READMEs and in the social
 * card are these (`scripts/product-shots.mjs`).
 */
import type { components } from "@/api/schema";
import type { PaneNode } from "@/app/pane-tree";
import type { CloudHostSpec, CloudScenarioPreset } from "../datasets/cloud-rich";
import { type Clock, createClock } from "../datasets/common";
import type { SessionRecord } from "../datasets/sessions";
import { createAccounts, createComposerPrefs, createQuota } from "../datasets/settings";
import { createLinkedCloudStatus } from "../datasets/settings-rich";
import { createVoiceProviders } from "../voice";
import type { MockGatewayDevice } from "../mock-gateway";
import { createDefaultMockState, sessionRecordKey, type MockServerState } from "../mock-transport";
import { CLAUDE_MODEL, CODEX_MODEL, say, TOUR_CODE, TOUR_EMAIL, TOUR_HOME, TOUR_MACBOOK, TOUR_MINI, TOUR_SERVER, TOUR_VERSION } from "./content";
import { macbookSessions, miniSessions, serverSessions, TOUR_DEPLOY, TOUR_WORK } from "./sessions";
import { TOUR_DEV_SERVER, tourTerminals } from "./terminals";

type ModelInfo = components["schemas"]["ModelInfo"];

export const TOUR_SCREEN = "tour-screen";
const MINUTE = 60_000;
const HOUR = 60 * MINUTE;

const CLAUDE_EFFORTS = ["low", "medium", "high", "xhigh", "max"];

/** As the CLI answers: the alias is the id, the model it means now the label. */
const claudeModel = (id: string, label: string): ModelInfo => ({ id, label, efforts: CLAUDE_EFFORTS, defaultEffort: "medium" });

/** Both CLIs run on the computer's own logins, no account is stored: what is left of each, just read. */
function createTourQuota(clock: Clock): MockServerState["quota"] {
  const quota = createQuota(clock);
  const local = (provider: "claude" | "codex") => ({
    id: `local-${provider}`,
    label: "local",
    provider,
    kind: "local" as const,
    usageEnabled: true,
    source: "session" as const,
    updatedAt: clock.minutesAgo(1),
    windows: quota[provider]!.windows,
  });
  return { ...quota, accounts: [local("claude"), local("codex")] };
}

function tourComputer(state: MockServerState, clock: Clock, sessions: SessionRecord[]): MockServerState {
  state.settings = {
    ...state.settings,
    hostname: TOUR_MACBOOK.hostname,
    homeDir: TOUR_HOME,
    claudeDir: `${TOUR_HOME}/.claude`,
    codexDir: `${TOUR_HOME}/.codex`,
    serverVersion: TOUR_VERSION,
  };
  const { hostname, homeDir, claudeDir, codexDir, serverVersion } = state.settings;
  state.serverInfo = { ...state.serverInfo, hostname, homeDir, claudeDir, codexDir, serverVersion };
  state.authStatus = { ...state.authStatus, user: "dev", desktopApp: true };
  state.modelsBySource = {
    ...state.modelsBySource,
    claude: { source: "cache", models: [claudeModel("opus", CLAUDE_MODEL)] },
    codex: { source: "cache", models: [{ id: CODEX_MODEL, label: "GPT-6.3-Astra", efforts: ["low", "medium", "high", "xhigh"], defaultEffort: "medium" }] },
  };
  state.composerPrefs = createComposerPrefs({
    defaults: {
      claude: { model: "opus", effort: "medium", permission: "acceptEdits" },
      codex: { model: CODEX_MODEL, effort: "medium", permission: "auto" },
    },
  });
  state.accounts = { ...createAccounts(clock), accounts: [], defaultAccountId: null, defaultCodexAccountId: null, defaultAgyAccountId: null };
  state.quota = createTourQuota(clock);
  state.voiceProviders = createVoiceProviders(clock);
  // One list, newest first, as a new install has it.
  state.prefs = { ...state.prefs, sessionGrouping: "flat" };
  state.sessions.clear();
  for (const record of sessions) state.sessions.set(sessionRecordKey(record.summary.source, record.summary.id), record);
  return state;
}

/** The account's computers, the one the Mac app runs on first. */
function tourHosts(clock: Clock): readonly CloudHostSpec[] {
  const mac = { name: "macos", distro: null, version: "26.2", arch: "aarch64" } as const;
  const online = { agentVersion: TOUR_VERSION, presence: "online", readsV3: true, rotates: true, relaysSupported: true } as const;
  return [
    {
      ...online,
      id: TOUR_MACBOOK.id,
      displayName: TOUR_MACBOOK.name,
      hostname: TOUR_MACBOOK.hostname,
      os: mac,
      relay: { id: "fra-1", rttMs: 18 },
      lastSeenAgoMs: 15_000,
      copyAsOfAgoMs: 20_000,
      copyBytes: 18_400_000,
      main: true,
      sessions: macbookSessions(clock),
    },
    {
      ...online,
      id: TOUR_SERVER.id,
      displayName: TOUR_SERVER.name,
      hostname: TOUR_SERVER.hostname,
      os: { name: "linux", distro: "Ubuntu", version: "24.04", arch: "x86_64" },
      relay: { id: "fra-1", rttMs: 24 },
      lastSeenAgoMs: 20_000,
      copyAsOfAgoMs: 20_000,
      copyBytes: 9_600_000,
      sessions: serverSessions(clock),
    },
    {
      ...online,
      id: TOUR_MINI.id,
      displayName: TOUR_MINI.name,
      hostname: TOUR_MINI.hostname,
      os: mac,
      presence: "offline",
      lastSeenAgoMs: 26 * HOUR,
      copyAsOfAgoMs: 26 * HOUR,
      copyBytes: 4_100_000,
      sessions: miniSessions(clock),
    },
  ];
}

/** The other computers, as the Mac app's gateway shows them. */
function tourGateway(clock: Clock): MockGatewayDevice[] {
  return tourHosts(clock)
    .slice(1)
    .map((host) => {
      const asOf = clock.now - (host.copyAsOfAgoMs ?? 0);
      return {
        device: {
          id: host.id,
          name: host.displayName,
          state: host.presence,
          sinceMs: clock.now - host.lastSeenAgoMs,
          copyAsOfMs: asOf,
          os: host.os.name,
          agentVersion: host.agentVersion,
        },
        status: { asOf, settings: { hostname: host.hostname, homeDir: TOUR_HOME }, accounts: null, quota: null, cli: null, mkEpoch: 0, displayName: host.displayName, os: host.os, agentVersion: host.agentVersion },
        sessions: host.sessions,
      };
    });
}

/** Claude Code on the left; Codex over the dev server's terminal on the right. */
function tourLayout(): PaneNode {
  return {
    type: "split",
    id: "tour-split",
    direction: "row",
    ratio: 0.5,
    children: [
      { type: "leaf", id: "tour-pane-claude", content: { kind: "session", source: "claude", id: TOUR_WORK } },
      {
        type: "split",
        id: "tour-split-side",
        direction: "column",
        ratio: 0.62,
        children: [
          { type: "leaf", id: "tour-pane-codex", content: { kind: "session", source: "codex", id: TOUR_DEPLOY } },
          { type: "leaf", id: "tour-pane-terminal", content: { kind: "terminal", id: TOUR_DEV_SERVER } },
        ],
      },
    ],
  };
}

export function createTourAppState(clock: Clock = createClock()): MockServerState {
  const state = tourComputer(createDefaultMockState(clock), clock, macbookSessions(clock));
  const { terminals, replays } = tourTerminals(clock);
  state.terminals = { terminals };
  state.terminalReplays = replays;
  state.recentCwds = [`${TOUR_CODE}/shop-api`, `${TOUR_CODE}/web`, `${TOUR_CODE}/infra`];
  state.screens = {
    listRevision: 1,
    screens: [{ id: TOUR_SCREEN, title: say("Checkout", "结算页"), emoji: "🧾", layout: tourLayout(), revision: 1, createdAt: clock.minutesAgo(90), updatedAt: clock.minutesAgo(12) }],
  };
  const linked = createLinkedCloudStatus(clock);
  state.cloudStatus = { ...linked, owner: "dev", aggregator: { ...linked.aggregator, state: "on" } };
  state.gateway = tourGateway(clock);
  return state;
}

/** my.droppen.app: `viewer` is the browser that is looking, and the account's other one is listed. */
function tourPreset(viewer: "browser" | "phone"): CloudScenarioPreset {
  const browser = { id: "d-k8tq3w9z2n5r7v8m", uaLabel: "Mac · Chrome" };
  const phone = { id: "d-p9w2m8x3t7q8n4z9", uaLabel: "iPhone · Safari" };
  const [here, other] = viewer === "browser" ? [browser, phone] : [phone, browser];
  return {
    view: "shell",
    hubOnline: true,
    account: "a-tour",
    email: TOUR_EMAIL,
    emailVerified: true,
    planId: "free",
    thisDeviceId: here.id,
    thisDeviceUa: here.uaLabel,
    hosts: tourHosts(createClock()),
    browsers: [{ ...other, admin: true, lastSeenAgoMs: 12 * MINUTE }],
    hasPassword: true,
    passkeys: [],
    mainLiveConnectMs: 0,
    mainLivePath: true,
    createMainState: () => tourComputer(createDefaultMockState(), createClock(), []),
  };
}

export const createTourDevicesPreset = () => tourPreset("browser");
export const createTourPhonePreset = () => tourPreset("phone");

/** A phone that signed in and waits to be let in to the account. */
export const createTourPairPreset = (): CloudScenarioPreset => ({ ...tourPreset("phone"), view: "pairing", pairingStartMode: "qr", pairingError: "none", browsers: [] });
