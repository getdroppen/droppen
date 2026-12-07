/*
 * `scripts/ui-audit` renders this: real components in their real composition,
 * with no API, router or machine context. It is a fixture, not a page; keep it
 * in step with `features/settings/`, `features/cloud/` and `components/ui/`.
 *
 * `?fixture=settings` (default), `?fixture=devices`, `?fixture=agents`
 * (`&view=cards|details|empty`), `?fixture=landing`,
 * `?fixture=new-chat` (`&state=claude|api|
 * signed-out|list`, the instant-chat home in the real chat layout),
 * `?fixture=diagrams` (a transcript of the diagram types messages draw),
 * `?fixture=hostile` (the reviewer's worst-case fences beside one normal
 * diagram), `?fixture=images` (the pictures messages draw; `&cloud=1` as a
 * page a hub serves), `?fixture=cloud-bar` (the cloud bar in each state of
 * its connection; `&states=catch-up`, the offline copy catching up from the
 * hub), `?fixture=connection-log` (the connection log open over 「这台设备」's
 * rows; `&view=setting`, the rows alone), `?fixture=session-opening` (a session opening with nothing to show
 * yet, in each stage of its wait), `?fixture=no-copy` (the foot of a session
 * with no copy on this device yet, read-only) or `?fixture=session-from-copy`
 * (the real session view on droppen.app, drawn from the device's copy of the
 * session while the machine is asked for it; `&state=live`, once it has
 * answered; `&state=offline`, the page on the copy while the machine is
 * away), `?fixture=session-list` (the sidebar grouped by directory, a loud old
 * project beside quiet recent ones), `?fixture=desktop-app` (Settings → Desktop app, on each system and in
 * each Start at Login state: `desktop-app.tsx`), `?fixture=welcome` (the
 * desktop app's first-run guide and its server's setup page, on each system
 * the app runs on: `welcome.tsx`) or `?fixture=updates` (the desktop app's
 * update page where it cannot update itself, `&place=`: `updates.tsx`),
 * `?fixture=acp-permission` (an ACP session's composer and its permission
 * modes, `&permission=` the session's pick, `&source=claude` a Claude Code
 * session's effort and permission pickers instead: `acp-permission.tsx`),
 * `?fixture=cross-session` (messages from other sessions and Droppen's
 * receipts, flat and in bubbles, each sender with its card:
 * `cross-session.tsx`), `?fixture=accounts` (Settings › Agents & accounts,
 * the Claude Code tab, each account's auto-compact window: `accounts.tsx`),
 * plus `?theme=dark`. `?fixture=session-audit` is a synthetic transcript for
 * display audits (wide table and code, a failed step, statuses, a question,
 * compaction, an interruption, a cross-session title) with `&phase=after` and
 * `&state=working` for a folded run that grows.
 * `web/src/index.css` excludes this directory from Tailwind's scan
 * (`@source not`), so nothing here can change the production stylesheet. That
 * also means every class below must already occur in `web/src`; the layout
 * strings are imported from the page that owns them.
 */
import "@/index.css";
import "react-isokit/styles.css";
import { createRoot } from "react-dom/client";
import type { components } from "@/api/schema";
import { ChatHome } from "@/features/chat/chat-home";
import { ChatLayout } from "@/features/chat/chat-layout";
import { constantStore } from "@/lib/machines/store";
import { offlineTransport, type OfflineOptions, type OfflineSource } from "@/lib/transport/offline";
import { SwitchingTransport } from "@/lib/transport/switching";
import i18next from "i18next";
import { requestImage } from "@/components/image-lightbox";
import { DiagramRendering, Markdown } from "@/components/markdown";
import { MermaidBlock } from "@/components/mermaid-block";
import { Button } from "@/components/ui/button";
import { CheckboxField } from "@/components/ui/checkbox-field";
import { Input } from "@/components/ui/input";
import { SelectField } from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { Tabs, TabsList, TabsTab } from "@/components/ui/tabs";
import { Dialog, DialogContent } from "@/components/ui/dialog";
import { BAR_STRIP, BarCatchUp, BarCatchUpLine, type BarLabel, ConnectionLabel, MachineSwitcher, OfflineNotice, PathIndicator, RefusalNotice, SignOutButton } from "@/features/cloud/cloud-bar";
import type { CatchUpSource } from "@/features/cloud/context";
import type { HubShell } from "@/features/cloud/hub-shell";
import { BarMachineName } from "@/features/cloud/machine-name";
import { AccountButton, DevicesButton } from "@/features/cloud/my-devices";
import { DeviceDot } from "@/features/machines/device-picker";
import type { ChannelRefusal, ConnectStep } from "@/lib/hub/machine";
import { NO_PROGRESS, type StreamProgress } from "@/lib/hub/streams";
import { setCurrentShell } from "@/lib/machines/registry";
import type { AppShell, MachineInfo } from "@/lib/machines/runtime";
import { DeviceRow, type DeviceRowView } from "@/features/cloud/device-row";
import LandingPage from "@/features/landing/landing";
import { SectionHead } from "@/features/cloud/ui";
import type { FeedOpening } from "@/features/sessions/session-feed-pool";
import { SessionOpening } from "@/features/sessions/session-opening";
import { SessionDetail } from "@/features/sessions/session-detail";
import type { FeedCopy } from "@/lib/hub/streams";
import { ComposerBox } from "@/features/sessions/composer-box";
import { useTranslation } from "react-i18next";
import { useState } from "react";
import { ConnectionLog, maskId } from "@/lib/connection-log";
import { ConnectionLogButton, ConnectionLogDialog } from "@/features/cloud/connection-log";
import { ConnectionLogSetting, DirectConnectionSetting } from "@/features/cloud/this-device";
import { AcpDetailsBody, AcpTabView } from "@/features/settings/agents/acp-tab";
import { AgentsPageHeader, ProviderSection } from "@/features/settings/agents/agents-section";
import { acpStatus, acpSignal, combineSignals, NO_SIGNAL } from "@/features/settings/agents/agents-tabs";
import { SettingRow, SettingsSection } from "@/features/settings/layout";
import { applyLanguage, loadLanguageBundle, type LanguagePref } from "@/i18n";
import { createClock } from "../fixtures/datasets/common";
import {
  createSessionRecord,
  createSessionSummary,
  createTranscriptItem,
  type SessionRecord,
  type SessionSummary,
  type TranscriptItem,
} from "../fixtures/datasets/sessions";
import { createAccount, createQuotaWindow } from "../fixtures/datasets/settings";
import { sessionPrefixFingerprint, sessionRecordKey } from "../fixtures/mock-transport";
import { clearLocalStorageSafely, createAuditAcpData, mountMockMachine, NO_ATTACHMENTS, noop, renderAuditApp } from "./harness";
import { mountAcpPermission } from "./acp-permission";
import { mountDesktopApp } from "./desktop-app";
import { mountQuota } from "./quota";
import { mountAccounts } from "./accounts";
import { mountSessionList } from "./session-list";
import { mountSearchLazyFold } from "./search-lazy-fold";
import { mountCrossSession } from "./cross-session";
import { mountToolUse } from "./tool-use";
import { mountUpdates } from "./updates";
import { mountWelcome } from "./welcome";

const query = new URLSearchParams(location.search);
document.documentElement.classList.toggle("dark", query.get("theme") === "dark");
const fixture = query.get("fixture") ?? "settings";

function Row({ id, label, hint, children }: { id: string; label: string; hint: string; children: React.ReactNode }) {
  return (
    <SettingRow data-audit-row={id} className="mt-3" label={label} hint={hint}>
      <div data-audit-control className="w-full">
        {children}
      </div>
    </SettingRow>
  );
}

const models = [
  { value: "claude", label: "Claude" },
  { value: "claude-opus", label: "Claude Opus 5.5" },
  { value: "claude-sonnet", label: "Claude Sonnet 5.5" },
  { value: "claude-haiku", label: "Claude Haiku 5.5" },
  { value: "codex", label: "Codex" },
  { value: "deepseek", label: "DeepSeek v4.1 Flash" },
];
const efforts = [
  { value: "low", label: "Low" },
  { value: "medium", label: "Medium" },
  { value: "high", label: "High" },
  { value: "xhigh", label: "Extra high" },
];

function SettingsFixture() {
  return (
    <div className="@container/settings mx-auto max-w-3xl p-4">
      <header className="mb-3 flex h-8 items-center border-b border-border px-4 text-[13px] font-semibold">Settings</header>
      <SettingsSection title="Preferences">
        <Row id="grouping" label="Session list grouping" hint="Group sessions by project directory">
          <Tabs value="flat" onValueChange={() => undefined}>
            <TabsList className="w-full">
              <TabsTab value="flat">Flat</TabsTab>
              <TabsTab value="directory">Directory</TabsTab>
            </TabsList>
          </Tabs>
        </Row>
        <Row id="language" label="Language" hint="Auto follows the browser language">
          <SelectField
            value="en"
            options={[
              { value: "auto", label: "Auto" },
              { value: "en", label: "EN" },
              { value: "zh-CN", label: "简体" },
              { value: "zh-TW", label: "繁體" },
              { value: "ja", label: "日本語" },
            ]}
            onValueChange={() => undefined}
          />
        </Row>
        <Row id="model" label="Model" hint="Which model the agent uses">
          <SelectField value="claude-opus" options={models} onValueChange={() => undefined} />
        </Row>
        <Row id="effort" label="Effort" hint="How long the agent may think">
          <SelectField value="high" options={efforts} onValueChange={() => undefined} />
        </Row>
        <Row id="empty" label="Account" hint="No account is connected yet">
          <SelectField value="" options={[]} onValueChange={() => undefined} />
        </Row>
        <Row id="name" label="Display name" hint="Shown to the other devices">
          <Input defaultValue="kilerd's Mac mini" />
        </Row>
        <Row id="switch" label="Push notifications" hint="Ping this device when a turn finishes">
          <Switch on label="Push notifications" labelHidden onChange={() => undefined} />
        </Row>
        <Row id="checkbox" label="Remove the device" hint="It loses access at once">
          <CheckboxField defaultChecked label="also rotate the content keys" />
        </Row>
        <Row id="actions" label="Connection" hint="Check the link to the hub">
          <div className="flex gap-1.5">
            <Button variant="secondary">Test</Button>
            <Button variant="primary">Save</Button>
          </div>
        </Row>
        <Row id="archived-retention" label="Delete archived data after" hint="Archived sessions and their transcripts · checked hourly">
          <SelectField
            value="never"
            options={[
              { value: "never", label: "Never" },
              { value: "1d", label: "1 day" },
              { value: "3d", label: "3 days" },
              { value: "5d", label: "5 days" },
              { value: "7d", label: "7 days" },
              { value: "30d", label: "30 days" },
            ]}
            onValueChange={() => undefined}
          />
        </Row>
        <Row id="idle-agent-exit" label="Idle agent exit" hint="Stop idle agent processes after a turn · resumes on next message">
          <SelectField
            value="60"
            options={[
              { value: "0", label: "Keep running" },
              { value: "30", label: "30 seconds" },
              { value: "60", label: "60 seconds" },
              { value: "300", label: "5 minutes" },
              { value: "900", label: "15 minutes" },
              { value: "1800", label: "30 minutes" },
            ]}
            onValueChange={() => undefined}
          />
        </Row>
        <Row id="keep-pinned-warm" label="Keep pinned sessions warm" hint="Skip automatic idle exit for pinned sessions">
          <Switch on={false} label="Disabled" onChange={() => undefined} className="font-sans-text text-xs font-medium" />
        </Row>
      </SettingsSection>
    </div>
  );
}

const device = (over: Partial<DeviceRowView>): DeviceRowView => ({
  id: "d-1",
  fingerprint: "ABCD-EFGH-IJKL-MNOP",
  name: null,
  self: false,
  kind: "browserOrPhone",
  status: "active",
  host: false,
  stoppedHost: false,
  presence: null,
  path: null,
  copyAsOf: null,
  lastSeenMs: null,
  limited: null,
  accept: null,
  ...over,
});
// Two cards carry two badges each: this device and a host, and a host that is the main device.
const devicesFixture: DeviceRowView[] = [
  device({ id: "m-1", name: "kilerd's Mac mini", self: true, kind: "computer", host: true, presence: "online", path: { relay: "sin-1", rttMs: 32 } }),
  device({ id: "m-2", name: "MacBook Pro", kind: "computer", host: true, main: true, presence: "online", path: { relay: "sin-2", rttMs: 74 } }),
  device({ id: "m-3", name: "macbook-air", kind: "computer", host: true, presence: "offline", copyAsOf: Date.now() - 3_600_000 }),
  device({ id: "d-1", name: "iPhone · Safari", presence: "online" }),
  device({ id: "d-2", status: "pending" }),
];

function DevicesFixture() {
  return (
    <div data-fixture-root="" className="@container/devices mx-auto max-w-[1200px] p-4">
      <div className="px-4">
        <SectionHead index="03" title="Devices">
          <span className="font-mono text-xs text-faint tabular-nums">{devicesFixture.length}</span>
        </SectionHead>
      </div>
      <ul
        data-testid="device-list"
        className="mt-4 grid grid-cols-1 gap-2.5 px-4 @min-[44rem]/devices:grid-cols-[repeat(auto-fill,minmax(20rem,1fr))] @min-[44rem]/devices:gap-3"
      >
        {devicesFixture.map((view) => (
          <DeviceRow key={view.id} view={view} viewerAdmin upgraded writable onOpen={noop} onRemove={noop} onHost={noop} onControl={noop} onRename={noop} onTerminal={noop} onResend={noop} onOpenSession={noop} onReEnroll={noop} onDismissReEnroll={noop} onWarnAgain={noop} onRenew={noop} onRenewCode={noop} onEndPause={noop} onRenewRetry={noop} onAddComputer={noop}>
            {view.id === "m-1" ? <div className="border-t border-border px-4 py-3 text-xs text-muted">The renewal panel lives here; it makes this card taller than its neighbours.</div> : null}
          </DeviceRow>
        ))}
      </ul>
    </div>
  );
}

const auditClock = createClock();
const { failedCheck, agents: agentsFixture, presets: presetsFixture } = createAuditAcpData(auditClock, "/home/demo", true);
const acpActions = { onOpen: noop, onCheck: noop, onEdit: noop, onRemove: noop };

/** Settings › Agents & accounts unified page frame: page header + ACP grid, details, empty state, and Instant chat header. */
function AgentsFixture() {
  const view = query.get("view") ?? "cards";
  const agents = view === "empty" ? [] : agentsFixture;
  const acpSig = acpSignal(agents);
  const totalSignal = combineSignals({ warn: 2, danger: 1 }, acpSig);
  const acpCount = agents.length > 0 ? `${agents.length} agents` : "no ACP agents yet";
  return (
    <div
      data-fixture-root=""
      className="@container/settings mx-auto w-full md:border-x md:border-border"
      style={{ maxWidth: 1000 }}
    >
      <AgentsPageHeader countText="8 accounts" signal={totalSignal} onAdd={noop} />
      <ProviderSection provider="acp" countText={acpCount} signal={acpSig}>
        <AcpTabView agents={agents} presets={presetsFixture} statusOf={(agent) => acpStatus(agent.lastCheck)} actions={acpActions} onAdd={noop} embedded />
      </ProviderSection>
      <ProviderSection provider="chat" countText="API provider" signal={NO_SIGNAL} className="border-b-0" />
      {view === "details" && (
        <Dialog open>
          <DialogContent title="Lab agent" className="w-[min(32rem,calc(100vw-2rem))]">
            <AcpDetailsBody
              agent={agentsFixture[1]!}
              status={acpStatus(failedCheck)}
              sessions={2}
              models={null}
              confirming={false}
              busy={false}
              error={null}
              errorWithheld={false}
              onCheck={noop}
              onEdit={noop}
              onAskRemove={noop}
              onConfirmRemove={noop}
              onCancelRemove={noop}
            />
          </DialogContent>
        </Dialog>
      )}
    </div>
  );
}

/**
 * A transcript of the diagram types the message renderer must draw, plus one
 * fence that cannot be drawn. The blocks are the real `<Markdown>` component
 * under the same `DiagramRendering` provider a session view supplies, so the
 * fixture exercises the engine, the picture and the code fallback.
 */
const DIAGRAMS: ReadonlyArray<readonly [name: string, source: string]> = [
  [
    "flowchart (subgraph and labels)",
    `flowchart TD
  A[Client] --> B{Access token?}
  B -->|yes| C[Hub]
  B -->|no| D[Login]
  subgraph Cloud [Cloud]
    C --> E[(Database)]
  end`,
  ],
  [
    "sequence",
    `sequenceDiagram
  participant C as Client
  participant H as Hub
  C->>H: GET /v1/sessions
  H-->>C: 200 JSON`,
  ],
  [
    "class",
    `classDiagram
  class Agent {
    +run(task) string
  }
  class Session {
    +id string
  }
  Agent --> Session : owns`,
  ],
  [
    "state",
    `stateDiagram-v2
  [*] --> Idle
  Idle --> Working: start
  Working --> Idle: done`,
  ],
  [
    "er",
    `erDiagram
  AGENT ||--o{ SESSION : runs
  AGENT {
    string id
    string name
  }
  SESSION {
    string id
    string title
  }`,
  ],
  [
    "gantt",
    `gantt
  title Release
  dateFormat YYYY-MM-DD
  section Build
  Compile :a1, 2026-01-01, 3d
  Test :a2, after a1, 2d`,
  ],
  [
    "pie",
    `pie title Messages
  "Claude" : 60
  "Codex" : 30
  "Other" : 10`,
  ],
  [
    "mindmap",
    `mindmap
  root((Droppen))
    Sessions
      Transcript
    Devices
      Remote`,
  ],
  [
    "timeline",
    `timeline
  title Releases
  2025 : v0.1
  2026 : v0.2 : v0.3`,
  ],
  [
    "gitGraph",
    `gitGraph
  commit id: "init"
  branch feat
  checkout feat
  commit id: "diagram"
  checkout main
  merge feat`,
  ],
  ["invalid fence (the code block)", "flowchart TD\n  A--"],
];

function DiagramsFixture() {
  return (
    <div data-fixture-root="" className="@container/settings mx-auto max-w-3xl p-4">
      <header className="mb-3 flex h-8 items-center border-b border-border text-[13px] font-semibold">Transcript</header>
      <DiagramRendering.Provider value>
        {DIAGRAMS.map(([name, source]) => (
          <section key={name} data-audit-row={name} className="border-b border-border py-3">
            <div className="mb-1 font-mono text-2xs text-muted">{name}</div>
            <Markdown text={"```mermaid\n" + source + "\n```"} />
          </section>
        ))}
      </DiagramRendering.Provider>
    </div>
  );
}

/**
 * The pictures a transcript message draws, through the real `<Markdown>`: one
 * from the web the reader has not asked for (its card, which this page never
 * fetches), the same kind once asked for (a picture this server serves, asked
 * for before the first paint), one inside a link, and a src nothing can draw
 * (the failure card the first one is drawn like).
 */
const LOADED_IMAGE = `${location.origin}/og.png`;
const IMAGES: ReadonlyArray<readonly [name: string, text: string]> = [
  ["web image, not asked for", "The quarterly chart: ![quarterly chart](https://images.example.com/chart.png?q=report)"],
  ["web image, after load image", `The cover: ![Droppen cover](${LOADED_IMAGE})`],
  ["web image inside a link", "[![build](https://img.shields.io/badge/build-passing-111111)](https://github.com/getdroppen/droppen) is green."],
  ["src nothing can draw", "See ![architecture](docs/arch.png) in the repository."],
];

function ImagesFixture() {
  return (
    <div data-fixture-root="" className="@container/settings mx-auto max-w-3xl p-4">
      <header className="mb-3 flex h-8 items-center border-b border-border text-[13px] font-semibold">Transcript</header>
      {IMAGES.map(([name, text]) => (
        <section key={name} data-audit-row={name} className="border-b border-border py-3">
          <div className="mb-1 font-mono text-2xs text-muted">{name}</div>
          <Markdown text={text} />
        </section>
      ))}
    </div>
  );
}

/**
 * The fences from the security review's reproduction (`/tmp/pele-eval/rv/`),
 * plus one normal diagram. They are rendered through the real `MermaidBlock`
 * (the transcript's diagram block) rather than through Markdown, so a
 * long-task measurement sees the diagram engine's own work and not the
 * markdown parser's. The normal diagram is first in the queue.
 */
const HOSTILE: ReadonlyArray<readonly [name: string, source: string]> = (() => {
  const range = (n: number, make: (i: number) => string, sep = "\n") => Array.from({ length: n }, (_, i) => make(i)).join(sep);
  const tasks = (n: number) => range(n, (i) => `T${i} :2024-01-01, 1d`);
  return [
    ["normal diagram (renders)", "flowchart TD\n  A[Start] --> B[End]"],
    ["gantt dateFormat [x20000, 150 tasks", "gantt\ndateFormat " + "[".repeat(20000) + "YYYY-MM-DD\nsection S\n" + tasks(150)],
    [
      "venn union of 3231 sets",
      "venn-beta\n" + range(3231, (i) => `set S${i}`) + "\nunion " + range(3231, (i) => `S${i}`, ",") + '["all"]',
    ],
    ["pie accDescr 48k spaces", 'pie\naccDescr {\nx' + " ".repeat(48000) + 'y\n}\n"a": 1'],
    ["over the 50k source cap", "flowchart TD\n%%x\n" + "\n".repeat(400000) + "A-->B"],
    // Five cached adversarial fences from the round-2 review: 32,000 spaces
    // + x + 17,900 spaces, under both caps. The theme toggle must not re-scan
    // them (one linear pass at mount; the cache is consulted first after).
    ...Array.from({ length: 5 }, (_, i) => [
      `whitespace guard ${i + 1}`,
      `pie\n"a${i}": 1\n%%` + " ".repeat(32_000) + "x" + " ".repeat(17_900) + "\n",
    ] as const),
  ];
})();

function HostileFixture() {
  return (
    <div data-fixture-root="" className="@container/settings mx-auto max-w-3xl p-4">
      <header className="mb-3 flex h-8 items-center border-b border-border text-[13px] font-semibold">Transcript</header>
      {HOSTILE.map(([name, source]) => (
        <section key={name} data-audit-row={name} className="border-b border-border py-3">
          <div className="mb-1 font-mono text-2xs text-muted">{name}</div>
          <MermaidBlock
            code={source}
            // The block receives the full source; the harness shows only a
            // bounded stand-in for the code, or the page would lay out tens
            // of thousands of preformatted lines while the measurement runs.
            fallback={
              <pre className="my-1.5 overflow-x-auto border border-border bg-raised px-2.5 py-2">
                <code className="block font-mono text-2xs leading-[18px]">
                  {source.length > 2_000 ? `source of ${source.length} chars (not laid out in this harness)` : source}
                </code>
              </pre>
            }
          />
        </section>
      ))}
    </div>
  );
}

/**
 * The cloud bar (`features/cloud/cloud-bar.tsx`) in each state of the page's
 * way to the device, one strip per state as the app draws it: the real dot,
 * name, device switcher (`MachineSwitcher`, drawn as for an account with two
 * devices, under a router of its own), connection words (`ConnectionLabel`),
 * path indicator and buttons on the bar's own strip (`BAR_STRIP`), with the
 * offline copy's notice, or the refusal's, under it where the app shows one.
 * Each state is drawn at its widest: both countdowns have two digits (12 s
 * and 16 s from the load), and a relay step names the longest relay city as
 * well as Tokyo, since at 390 px every one of them must show whole beside a
 * short device name and the switcher.
 */
const loadedAt = Date.now();
const COPY_AS_OF = Date.UTC(2026, 10, 8, 9, 30);
const TOKYO = { id: "nrt-1", city: "tokyo", region: "nrt", origin: "wss://nrt-1.relay.example", state: "up", load: 0.1 };
const BAR_MACHINES: readonly MachineInfo[] = [
  { key: "studio-mac", name: "studio-mac", state: "online", since: 0, canManage: true, live: "copy" },
  { key: "macbook-air", name: "macbook-air", state: "online", since: 0, canManage: true, live: "copy" },
];
const barMachines = constantStore(BAR_MACHINES);
/** What the switcher reads of droppen.app's shell: the account's devices, and the account (its hints). */
const BAR_SHELL = {
  kind: "hub" as const,
  home: "studio-mac",
  account: { account: "fixture-account", isAdmin: true },
  machines: () => barMachines,
  runtime: () => {
    throw new Error("the cloud-bar fixture opens no device");
  },
  machine: () => null,
  setMain: noop,
};
const CLOUD_BAR_STATES: ReadonlyArray<
  readonly [name: string, view: { label: BarLabel; step?: ConnectStep; retryAt?: number; notice?: boolean; refusal?: ChannelRefusal; slowMs?: number }]
> = [
  ["hub", { label: "hub" }],
  ["hub-retry", { label: "hubRetry", retryAt: loadedAt + 12_000, notice: true }],
  ["presence", { label: "connecting", step: { kind: "presence" } }],
  ["relay", { label: "connecting", step: { kind: "relay", city: "tokyo" } }],
  ["relay-long", { label: "connecting", step: { kind: "relay", city: "san-francisco" } }],
  ["handshake", { label: "connecting", step: { kind: "handshake" } }],
  ["connecting", { label: "connecting" }],
  ["device-retry", { label: "deviceRetry", retryAt: loadedAt + 16_000, notice: true }],
  ["offline", { label: "offline", notice: true }],
  ["refused", { label: "refused", refusal: { kind: "notAccepted", by: "hub", why: null } }],
  ["unconfirmed", { label: "unconfirmed", refusal: { kind: "unconfirmed" } }],
  ["unsaved", { label: "unsaved", refusal: { kind: "unsaved" } }],
  ["live", { label: "e2e" }],
  // A hub probe out two probe intervals while data keeps coming: slow, at its widest ("≥10 s").
  ["live-slow", { label: "e2e", slowMs: 10_001 }],
];

/**
 * `&states=catch-up`: the offline copy catching up from the hub, drawn as the
 * states above are (the switcher, the same shell and router): in the notice
 * under the strip (the device is offline, or keeps failing, so the notice is
 * up) and, with no notice (the device is being connected to, or no copy is on
 * this device yet), in the strip after the connection's words or on a line of
 * its own under it: the session list alone, sessions 3/7, and sessions 3/7
 * with a big checkpoint download 42 % of the way (17 of 40 pages, running for
 * 5 s) — the longest. With the longest relay city, and beside a two-digit
 * retry countdown, which must stay whole.
 */
const counts = (index: number, status: number, session: number) => ({ index, status, session });
const CATCH_UP_INDEX: StreamProgress = { ...NO_PROGRESS, catchingUp: counts(1, 0, 0), synced: counts(0, 1, 0) };
const CATCH_UP_SESSIONS: StreamProgress = { ...NO_PROGRESS, catchingUp: counts(0, 0, 4), synced: counts(1, 1, 3) };
const CATCH_UP_PAGES: StreamProgress = { ...CATCH_UP_SESSIONS, pages: { done: 17, total: 40 }, downloadingSince: loadedAt - 5_000, episode: { done: 17, total: 40 } };
const still = (progress: StreamProgress): CatchUpSource => ({ progress, onProgress: () => noop });
type CatchUpView = { label: BarLabel; dot: "online" | "offline"; step?: ConnectStep; retryAt?: number; notice: boolean; catchUp: StreamProgress };
const CATCH_UP_STATES: ReadonlyArray<readonly [name: string, view: CatchUpView]> = [
  ["catch-up-index", { label: "offline", dot: "offline", notice: true, catchUp: CATCH_UP_INDEX }],
  ["catch-up-sessions", { label: "offline", dot: "offline", notice: true, catchUp: CATCH_UP_SESSIONS }],
  ["catch-up-pages", { label: "offline", dot: "offline", notice: true, catchUp: CATCH_UP_PAGES }],
  ["catch-up-bar-index", { label: "connecting", dot: "online", step: { kind: "handshake" }, notice: false, catchUp: CATCH_UP_INDEX }],
  ["catch-up-bar-sessions", { label: "connecting", dot: "online", step: { kind: "presence" }, notice: false, catchUp: CATCH_UP_SESSIONS }],
  ["catch-up-bar-pages", { label: "connecting", dot: "online", step: { kind: "relay", city: "san-francisco" }, notice: false, catchUp: CATCH_UP_PAGES }],
  ["catch-up-retry", { label: "deviceRetry", dot: "online", retryAt: loadedAt + 16_000, notice: false, catchUp: CATCH_UP_PAGES }],
];

function CatchUpFixture() {
  return (
    <div data-fixture-root="" className="flex flex-col gap-4 py-4">
      {CATCH_UP_STATES.map(([name, view]) => (
        <section key={name} data-audit-row={name}>
          <div className="mb-1 px-3 font-mono text-2xs text-muted">{name}</div>
          <div data-catch-up-shot="">
            <div data-cloud-bar="" className={BAR_STRIP}>
              <DeviceDot state={view.dot} />
              <BarMachineName machine="studio-mac" mirror={null} />
              <MachineSwitcher shell={BAR_SHELL as unknown as HubShell} current="studio-mac" />
              <ConnectionLabel label={view.label} step={view.step} retryAt={view.retryAt} link={{ wake: noop }} controller={{ poke: noop }} />
              {!view.notice && <BarCatchUp source={still(view.catchUp)} />}
              <span className="flex-1" />
              <ConnectionLogButton />
              <DevicesButton />
              <AccountButton />
              <SignOutButton onClick={noop} />
            </div>
            {!view.notice && <BarCatchUpLine source={still(view.catchUp)} />}
            {view.notice && <OfflineNotice freshestMs={COPY_AS_OF} catchUp={still(view.catchUp)} />}
          </div>
        </section>
      ))}
    </div>
  );
}

function CloudBarFixture() {
  if (query.get("states") === "catch-up") return <CatchUpFixture />;
  return (
    <div data-fixture-root="" className="flex flex-col gap-4 py-4">
      {CLOUD_BAR_STATES.map(([name, view]) => (
        <section key={name} data-audit-row={name}>
          <div className="mb-1 px-3 font-mono text-2xs text-muted">{name}</div>
          <div data-cloud-bar="" className={BAR_STRIP}>
            <DeviceDot state={view.label === "offline" ? "offline" : "online"} />
            <BarMachineName machine="studio-mac" mirror={null} />
            <MachineSwitcher shell={BAR_SHELL as unknown as HubShell} current="studio-mac" />
            <ConnectionLabel label={view.label} step={view.step} retryAt={view.retryAt} link={{ wake: noop }} controller={{ poke: noop }} />
            {view.label === "e2e" && (
              <PathIndicator
                paths={{
                  direct: false,
                  relayRttMs: 38.4,
                  directRttMs: null,
                  relayProbeAgeMs: view.slowMs ?? null,
                  relayQuietMs: view.slowMs !== undefined ? 400 : null,
                  ups: 0,
                  downs: 0,
                  resent: 0,
                  duplicates: 0,
                }}
                route={{ kind: "relay", relay: TOKYO, mode: "auto" }}
                onChangeRelay={noop}
                onConnectionLog={noop}
              />
            )}
            <span className="flex-1" />
            <ConnectionLogButton />
            <DevicesButton />
            <AccountButton />
            <SignOutButton onClick={noop} />
          </div>
          {view.notice && <OfflineNotice freshestMs={COPY_AS_OF} />}
          {view.refusal && <RefusalNotice refusal={view.refusal} limited={view.refusal.kind === "notAccepted"} others={["macbook-air"]} onDevices={noop} />}
        </section>
      ))}
    </div>
  );
}

/**
 * The connection log (`features/cloud/connection-log.tsx`), open over
 * 「这台设备」's rows (`this-device.tsx`) as on 「我的设备」: a weak network's
 * few minutes, with the page before a reload first — a channel through a
 * relay, a probe that went unanswered, the relay path given up, the hub's
 * socket dropped, the way back — on a fixed clock, so every run draws the
 * same lines. `&view=setting`: the rows alone, the dialog closed.
 */
const LOG_AT = Date.UTC(2026, 10, 24, 9, 30, 0);
function incidentLog(): ConnectionLog {
  const clock = { t: 0, wall: LOG_AT - 4 * 60_000 };
  const storage = new Map<string, string>();
  const keep = { getItem: (k: string) => storage.get(k) ?? null, setItem: (k: string, v: string) => void storage.set(k, v), removeItem: (k: string) => void storage.delete(k) };
  const step = (ms: number) => {
    clock.t += ms;
    clock.wall += ms;
  };
  const device = maskId("studio-mac");
  // The page before a reload: a reconnect loop.
  const before = new ConnectionLog({ now: () => clock.t, wall: () => clock.wall });
  before.emit("hub.close", { code: 1006, reason: "", by: "socket", clean: false, openMs: 182_004, heardMs: 4_210, attempt: 3 });
  step(250);
  before.emit("hub.retry", { waitMs: 250, backoffMs: 500, attempt: 3 });
  before.persist(keep);
  // The reload: a minute later, and a new page's clock.
  step(60_000);
  clock.t = 0;
  const log = new ConnectionLog({ now: () => clock.t, wall: () => clock.wall });
  log.restore(keep);
  log.emit("page.start", { build: "index-DV4Z0_d1", visibility: "visible", online: true, type: "3g", downlinkMbps: 1.1, rttMs: 350 });
  step(180);
  log.emit("hub.open", { attempt: 1, ms: 180 });
  log.emit("relay.measure", { rtts: "nrt-1=38 sfo-1=161 fra-1=-" });
  step(40);
  log.emit("relay.choose", { device, pass: "first", relay: "nrt-1", mode: "auto", score: 50, deviceOn: "nrt-1", candidates: "nrt-1=38/12(on) sfo-1=161/140 fra-1=-/-" });
  step(412);
  log.emit("channel.open", { device, on: "ch:nrt-1/3", via: "relay:nrt-1", mode: "auto", handshakeMs: 412, attempt: 1, sinceLastCloseMs: 61_200 });
  step(1000);
  log.emit("req.start", { device, kind: "rpc", method: "GET", route: "/api/sessions/{source}/{id}/history?before=1200&fp&from=800" });
  step(1000);
  log.emit("sample", { lagMs: 3, "hub.tx": 120, "hub.rx": 96, "hub.buf": 0, "ch:nrt-1/3.rx": 131_072, "ch:nrt-1/3.inflight": 524_288, "ch:nrt-1/3.queued": 0, "ch:nrt-1/3.probes": 1, "ch:nrt-1/3.relayProbeAgeMs": 1_000, "ch:nrt-1/3.relayQuietMs": 12, "ch:nrt-1/3.relayRttMs": 38 });
  step(4001);
  // Slow, not dead: the probe's answer waits behind the data, which keeps coming.
  log.emit("probe.late", { on: "ch:nrt-1/3", path: "relay", nonce: 2, ageMs: 5_001, quietMs: 12, unsent: false });
  step(5000);
  log.emit("path.slow", { device, on: "ch:nrt-1/3", rule: "relayPathGone", decision: "kept", limitMs: 10_000, relayProbeAgeMs: 10_001, relayQuietMs: 40, relayRttMs: 38 });
  step(4000);
  // Then the link dies: nothing more comes over it.
  log.emit("probe.late", { on: "ch:nrt-1/3", path: "relay", nonce: 4, ageMs: 5_002, quietMs: 5_004, unsent: false });
  step(5000);
  log.emit("timeout", { device, timer: "RELAY_SILENT_MS", rule: "relayPathGone", decision: "gone", limitMs: 10_000, relayProbeAgeMs: 10_002, relayQuietMs: 10_004, elapsedMs: 10_004, on: "ch:nrt-1/3", lastRxAgoMs: 10_004, inflight: 524_288, queued: 0 });
  log.emit("channel.close", { device, on: "ch:nrt-1/3", via: "relay:nrt-1", code: 4000, reason: "the relay path stopped answering", by: "local", rule: "relay_silent", relayProbeAgeMs: 10_002, relayQuietMs: 10_004, decision: "gone", uptimeMs: 20_413, rxBytes: 4_194_304 });
  log.emit("req", { device, kind: "rpc", method: "GET", route: "/api/sessions/{source}/{id}/history?before=1200&fp&from=800", status: 200, ms: 10_002, ttfbMs: 640, rx: 1_310_720, tx: 0, stage: "body", error: "tunnel: the pipe closed before the answer ended (4000)" });
  step(2000);
  log.emit("channel.retry", { device, waitMs: 2000, attempt: 1, status: "idle" });
  step(1500);
  log.emit("mode.switch", { device, to: "copy", downForMs: 3_000 });
  log.emit("bar", { device, label: "deviceRetry", retryInMs: 500, notice: true, cover: false });
  step(600);
  log.emit("channel.open", { device, on: "ch:nrt-1/4", via: "relay:nrt-1", mode: "auto", handshakeMs: 655, attempt: 1, sinceLastCloseMs: 4_100 });
  log.emit("reconnect.replay", { feedResume: "delta", held: true, resumeBytes: 2_310, ms: 702, retry: 0 });
  return log;
}

function ConnectionLogFixture({ dialog }: { dialog: boolean }) {
  const [log] = useState(incidentLog);
  return (
    <div data-fixture-root="" className="mx-auto max-w-[1200px] py-4">
      <section data-audit-row="this-device" className="flex flex-col gap-1">
        <DirectConnectionSetting allowed onChange={noop} />
        <ConnectionLogSetting onOpen={noop} />
      </section>
      <ConnectionLogDialog
        open={dialog}
        onOpenChange={noop}
        log={log}
        connection={() => ({ hub: "open", device: maskId("studio-mac"), channel: "open", via: "relay:nrt-1", relayRttMs: 38 })}
      />
    </div>
  );
}

async function mountConnectionLog(): Promise<void> {
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  createRoot(document.getElementById("root")!).render(<ConnectionLogFixture dialog={query.get("view") !== "setting"} />);
}

/** The cloud bar's states, under a router (the switcher navigates) and with the shell it reads in the registry's slot. */
async function mountCloudBar(): Promise<void> {
  setCurrentShell(BAR_SHELL as unknown as AppShell);
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  const router = await import("@tanstack/react-router");
  const rootRoute = router.createRootRoute({ component: CloudBarFixture });
  const routes = router.createRouter({ routeTree: rootRoute, history: router.createMemoryHistory({ initialEntries: ["/"] }) });
  await routes.load();
  createRoot(document.getElementById("root")!).render(<router.RouterProvider router={routes} />);
}

/**
 * A session being opened with nothing to show yet
 * (`features/sessions/session-opening.tsx`), in each stage of its wait, as the
 * session view draws it in place of the transcript: connecting, waiting for
 * the server's answer, the offline copy downloading from the hub (with its
 * pages and bar, drawn wide at 128/256, and before a download runs) and
 * retrying after `closed`. The line is said once the wait has gone on for
 * `OPENING_DELAY_MS`, so the audit waits for it.
 */
const SESSION_OPENING_STATES: ReadonlyArray<readonly [name: string, opening: FeedOpening]> = [
  ["connecting", { stage: "connecting" }],
  ["loading", { stage: "loading" }],
  ["copy-pages", { stage: "copy", done: 128, total: 256 }],
  ["copy", { stage: "copy" }],
  ["retrying", { stage: "retrying" }],
];

function SessionOpeningFixture() {
  return (
    <div data-fixture-root="" className="flex flex-col gap-4 py-4">
      {SESSION_OPENING_STATES.map(([name, opening]) => (
        <section key={name} data-audit-row={name}>
          <div className="mb-1 px-3 font-mono text-2xs text-muted">{name}</div>
          <div data-session-view="" className="flex h-28 border-y border-border">
            {/* The session view's own pending branch (`session-detail.tsx`). */}
            <div className="flex min-h-0 min-w-0 flex-1 flex-col">
              <SessionOpening opening={opening} live="live" />
            </div>
          </div>
        </section>
      ))}
    </div>
  );
}

const NEW_CHAT_ACCOUNT = "11111111-1111-4111-8111-111111111111";
const AUDIT_CLAUDE_MODELS: components["schemas"]["ModelList"] = {
  models: [
    { id: "fable", label: null, efforts: ["low", "medium", "high"], defaultEffort: "medium" },
    { id: "sonnet", label: null, efforts: ["low", "medium", "high"], defaultEffort: "medium" },
  ],
  source: "cache",
};
const FLAT_EN_PREFS = { composerSend: "enter", sessionGrouping: "flat", transcriptStyle: "flat", fontSize: "default", language: "en" } as const;

const newChatChats: components["schemas"]["ChatSummary"][] = [
  { kind: "claude", id: "chat-1", title: "Release notes for 0.6", model: "claude-sonnet-5", updatedAt: auditClock.minutesAgo(12) },
  { kind: "codex", id: "chat-2", title: "Why the relay drops idle sockets", model: "gpt-5.5", updatedAt: auditClock.minutesAgo(95) },
  { kind: "api", id: "chat-3", title: "Draft the changelog", model: "openai/gpt-5.5", updatedAt: auditClock.minutesAgo(60 * 26) },
];

/**
 * The instant-chat home, in the real chat layout: the list beside it on a
 * desktop, the form alone on a phone (`/chat/new`), backed by the shared
 * `web/fixtures/` mock server.
 */
async function mountNewChat(): Promise<void> {
  const signedOut = query.get("state") === "signed-out";
  const authRest = {
    scope: "all",
    class: "auth" as const,
    untilAt: null,
    reason: "the fixture's login expired",
    observedAt: "2026-10-19T05:11:15Z",
    sessionId: null,
    source: "claude:result",
  };
  mountMockMachine(
    (state) => {
      state.accounts = {
        accounts: signedOut ? [] : [createAccount({ id: NEW_CHAT_ACCOUNT, label: "work" })],
        defaultAccountId: signedOut ? null : NEW_CHAT_ACCOUNT,
        defaultCodexAccountId: null,
        local: {
          claude: { state: signedOut ? "signed_out" : "unknown", rest: signedOut ? [authRest] : [], isDefault: false },
          codex: { state: "unknown", rest: [], isDefault: false },
        },
      };
      state.modelsBySource = { ...state.modelsBySource, claude: AUDIT_CLAUDE_MODELS };
      state.composerPrefs = { defaults: {}, sessions: {} };
      state.prefs = { ...state.prefs, ...FLAT_EN_PREFS };
      state.quota = { accounts: [], claude: null, codex: null };
      // Deliberately unconfigured: the api backend's warning is one of the states.
      state.chatProvider = { baseUrl: "", hasKey: false, model: "" };
      state.chats = { chats: newChatChats };
    },
    { holdSockets: true },
  );
  clearLocalStorageSafely();
  await applyLanguage("en");

  const router = await import("@tanstack/react-router");
  const rootRoute = router.createRootRoute({ component: () => <router.Outlet /> });
  const chatRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "chat", component: ChatLayout });
  const homeRoute = router.createRoute({ getParentRoute: () => chatRoute, path: "/", component: ChatHome });
  const newRoute = router.createRoute({ getParentRoute: () => chatRoute, path: "new", component: ChatHome });
  const detail = (path: string) => router.createRoute({ getParentRoute: () => chatRoute, path, component: () => null });
  const settingsRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "settings", component: () => null });
  // Below md the list is the page at /chat, and the form has its own address.
  const wide = window.matchMedia("(min-width: 768px)").matches;
  const routes = router.createRouter({
    routeTree: rootRoute.addChildren([
      chatRoute.addChildren([homeRoute, newRoute, detail("claude/$id"), detail("codex/$id"), detail("api/$id")]),
      settingsRoute,
    ]),
    history: router.createMemoryHistory({ initialEntries: [wide ? "/chat" : "/chat/new"] }),
  });
  await routes.load();

  renderAuditApp(
    <div className="flex h-full min-h-0 min-w-0 flex-1 flex-col md:flex-row">
      <router.RouterProvider router={routes} />
    </div>,
    { globalFeed: true },
  );
}

/**
 * The foot of a session with no copy on this device yet, as the session
 * composer draws it (`features/sessions/composer.tsx`, without its chips):
 * read-only, its placeholder the reason the offline copy gives
 * (`features/cloud/hub-shell.ts`, `offlineMessages`) — the device offline,
 * only when the hub says so, or else only the copy missing (the page still
 * connecting to the device).
 */
function NoCopyFixture() {
  const { t } = useTranslation();
  const states: [string, string][] = [
    ["offline", t("the device is offline, and there is no copy of this session here yet")],
    ["no-copy", t("there is no copy of this session on this device yet")],
  ];
  return (
    <div data-fixture-root="" className="flex flex-col gap-4 py-4">
      {states.map(([name, reason]) => (
        <section key={name} data-audit-row={name}>
          <div className="mb-1 px-3 font-mono text-2xs text-muted">{name}</div>
          <div className="pb-safe shrink-0 border-t border-border bg-panel">
            <div className="px-3 pt-0 pb-3 max-md:px-2 max-md:pb-2">
              <ComposerBox attachments={NO_ATTACHMENTS} text="" onText={noop} disabled placeholder={reason} onSubmit={noop} send={{ disabled: true, label: t("send"), busy: false }} />
            </div>
          </div>
        </section>
      ))}
    </div>
  );
}

/** The no-copy fixture, in `&lang=`, over the shared mock machine. */
async function mountNoCopy(): Promise<void> {
  mountMockMachine(
    (state) => {
      state.prefs = { ...state.prefs, ...FLAT_EN_PREFS };
    },
    { holdSockets: true },
  );
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  renderAuditApp(<NoCopyFixture />);
}

/**
 * droppen.app on the machine itself (`live`) opening a session its feed pool
 * does not hold, with a copy of it on this device: the real session view,
 * backed by the shared `web/fixtures/` mock server + `MockMuxSocket` (or
 * `SwitchingTransport` + `offlineTransport` for `&state=offline`).
 */
const COPY_MACHINE = "studio-mac";
const copyMode = query.get("state") === "offline" ? "offline" : "live";
const COPY_SESSION = "7c1e2a90-5b3d-4f6e-9a21-0d8c4b7e3f15";
const copyItem = (
  n: number,
  role: TranscriptItem["role"],
  kind: TranscriptItem["kind"],
  text: string,
  more: Partial<TranscriptItem> = {},
): TranscriptItem =>
  createTranscriptItem({
    role,
    kind,
    text,
    timestamp: new Date(Date.UTC(2026, 10, 8, 9, 12 + n)).toISOString(),
    ...more,
  });
const COPY_ITEMS: TranscriptItem[] = [
  copyItem(0, "user", "text", "The relay drops idle sockets after a minute. Find where that timeout is set, and make it follow the heartbeat instead."),
  copyItem(1, "assistant", "tool_use", "idle_timeout", { toolName: "Grep", toolUseId: "t-1", detail: "rg -n idle_timeout crates/droppen-relay", model: "claude-sonnet-5" }),
  copyItem(2, "user", "tool_result", "3 matches", { resultOf: "t-1", detail: "crates/droppen-relay/src/conn.rs:42:const IDLE_TIMEOUT: Duration = Duration::from_secs(60);\ncrates/droppen-relay/src/conn.rs:118:        if last.elapsed() > IDLE_TIMEOUT {\ncrates/droppen-relay/src/conn.rs:131:    idle_timeout: IDLE_TIMEOUT," }),
  copyItem(3, "assistant", "text", "It is a constant in `conn.rs`: a socket that has said nothing for 60 s is closed, whatever the heartbeat is set to. The heartbeat is every 30 s, so one lost ping is enough to drop a healthy connection.\n\nI will derive it from the heartbeat: three missed beats.", { model: "claude-sonnet-5" }),
  copyItem(4, "assistant", "tool_use", "crates/droppen-relay/src/conn.rs", { toolName: "Edit", toolUseId: "t-2", model: "claude-sonnet-5" }),
  copyItem(5, "user", "tool_result", "The file crates/droppen-relay/src/conn.rs has been updated.", { resultOf: "t-2" }),
  copyItem(6, "assistant", "text", "Done. `IDLE_TIMEOUT` is now `3 * HEARTBEAT`, so a socket is let go only after three beats go unanswered, and the test that pinned 60 s now pins the multiple.", { model: "claude-sonnet-5" }),
];
const COPY_ROW: SessionSummary = createSessionSummary({
  source: "claude",
  id: COPY_SESSION,
  title: "Make the relay's idle timeout follow the heartbeat",
  cwd: "/home/studio/droppen",
  filePath: "/home/studio/.claude/projects/droppen/7c1e2a90.jsonl",
  gitBranch: "main",
  repoKey: null,
  createdAt: "2026-11-08T09:12:00Z",
  updatedAt: "2026-11-08T09:19:00Z",
  sizeBytes: 48_213,
  resident: null,
  claudeRoot: "managed",
  // The name its CLI had when the copy was written: a process since gone,
  // which the header must not offer while it shows the copy.
  agentName: "droppen-gone",
});
/** The name other agents message the session by, as its running CLI registered it: the machine's state says it. */
const COPY_AGENT_NAME = "droppen-e1";
/** The account the session runs on, which only the machine's state names. */
const COPY_ACCOUNT = { id: "5d0c6f3e-8a41-4b7e-9f12-3c6e0a9b2d74", label: "work" };
/** A login's two quota windows, by what is left of each. */
const copyQuota = (fiveHours: number, week: number) => [
  createQuotaWindow("5h", 300, 100 - fiveHours, null),
  createQuotaWindow("weekly", 10_080, 100 - week, null),
];
const COPY_RECORD: SessionRecord = createSessionRecord(
  { ...COPY_ROW, agentName: COPY_AGENT_NAME },
  COPY_ITEMS,
  {
    cliChoice: { model: "sonnet", effort: "low", permission: "plan", at: "2026-11-08T09:18:00Z" },
    contextTokens: 84_000,
    contextWindow: 200_000,
    claudeRoot: "managed",
    account: COPY_ACCOUNT,
  },
);
const COPY_STATE: FeedCopy = {
  started: true,
  startIndex: 0,
  endIndex: COPY_ITEMS.length,
  items: COPY_ITEMS,
  fp: "fixture-fp",
  prefixFp: sessionPrefixFingerprint(COPY_RECORD.sigSeq, COPY_ITEMS.length),
};
const isCopied = (source: string, id: string) => source === "claude" && id === COPY_SESSION;
/** What the feed reads of the machine's offline copy (`MachineMirror`): the list's row and the session's copy. */
const SESSION_COPY = {
  row: (source: string, id: string) => (isCopied(source, id) ? COPY_ROW : undefined),
  sessionNow: (source: string, id: string) => (isCopied(source, id) ? { source, id, state: COPY_STATE, seq: 12, freshestMs: COPY_AS_OF } : null),
  whenLoaded: async () => undefined,
  sessionHeld: async (source: string, id: string) => SESSION_COPY.sessionNow(source, id),
};
const COPY_INFO: MachineInfo =
  copyMode === "offline"
    ? { key: COPY_MACHINE, name: COPY_MACHINE, state: "offline", since: 0, copyAsOf: COPY_AS_OF, canManage: true, live: "copy" }
    : { key: COPY_MACHINE, name: COPY_MACHINE, state: "online", since: 0, canManage: true, live: "live" };
/** droppen.app's shell as the feed reads it: the machine, its copy, and whether the page is on the machine itself or on the copy. */
const COPY_SHELL = {
  kind: "hub" as const,
  home: COPY_MACHINE,
  account: { account: "fixture-account", isAdmin: true },
  machines: () => constantStore<readonly MachineInfo[]>([COPY_INFO]),
  runtime: () => {
    throw new Error("the session-from-copy fixture has one device, opened by hand");
  },
  machine: (key: string | null | undefined) => (key === COPY_MACHINE ? { mirror: SESSION_COPY, transport: { current: copyMode } } : null),
  setMain: noop,
};
/**
 * What the machine last wrote to its status, as the copy keeps it: the
 * account the session runs on, the local login, and both their quotas. The
 * offline transport serves the accounts and the quota from it.
 */
const COPY_STATUS = {
  asOf: COPY_AS_OF,
  settings: null,
  accounts: {
    accounts: [{ ...COPY_ACCOUNT, kind: "oauth_token", provider: "claude", rotation: false }],
    defaultAccountId: null,
    local: { claude: { state: "signed_in", isDefault: true }, codex: { state: "unknown", isDefault: null } },
  },
  quota: {
    accounts: [{ ...COPY_ACCOUNT, kind: "oauth_token", usageEnabled: true, updatedAt: new Date(COPY_AS_OF).toISOString(), windows: copyQuota(37, 21) }],
    claude: { plan: "Max 5x", tier: null, updatedAt: new Date(COPY_AS_OF).toISOString(), windows: copyQuota(88, 64) },
    codex: null,
  },
  cli: { claude: "2.1.0", codex: null },
  mkEpoch: 0,
};
/** The machine's copy as the offline transport reads it (`MachineMirror` is one): the session's row, its copy and the status. */
const COPY_SOURCE: OfflineSource = {
  whenLoaded: async () => undefined,
  rows: () => [COPY_ROW as never],
  row: (source, id) => SESSION_COPY.row(source, id) as never,
  status: { state: COPY_STATUS },
  session: async (source, id) => SESSION_COPY.sessionNow(source, id),
  sessionNow: (source, id) => SESSION_COPY.sessionNow(source, id),
  sessionProgress: () => null,
  onSessionProgress: () => noop,
  touch: noop,
  onChange: () => noop,
};
/** What the copy says in the app, as `offlineMessages` (`features/cloud/hub-shell.ts`) has it while the hub says the device is offline. */
const OFFLINE_WORDS: OfflineOptions["messages"] = {
  get readOnly() {
    return i18next.t("the device is offline — this is a read-only copy");
  },
  get noCopy() {
    return i18next.t("the device is offline, and there is no copy of this session here yet");
  },
  get unavailable() {
    return i18next.t("the device is offline — this needs it to be online");
  },
};

/** Populate the shared mock machine state for `session-from-copy` and `session-audit`. */
function mountCopyMockMachine(
  machine: string,
  record: SessionRecord,
  options: { live: boolean; info: MachineInfo; offline?: boolean },
) {
  return mountMockMachine(
    (state, clock) => {
      const now = clock.isoOffset(0);
      state.sessions.clear();
      state.sessions.set(sessionRecordKey(record.summary.source, record.summary.id), record);
      state.prefs = { ...state.prefs, ...FLAT_EN_PREFS };
      state.composerPrefs = { defaults: {}, sessions: {} };
      state.modelsBySource = { ...state.modelsBySource, claude: AUDIT_CLAUDE_MODELS };
      state.accounts = {
        accounts: [createAccount({ ...COPY_ACCOUNT, usageEnabled: true, rotation: false })],
        defaultAccountId: null,
        defaultCodexAccountId: null,
      };
      state.quota = {
        accounts: [{ ...COPY_ACCOUNT, kind: "oauth_token", usageEnabled: true, updatedAt: now, windows: copyQuota(37, 21) }],
        claude: { plan: "Max 5x", tier: null, updatedAt: now, windows: copyQuota(88, 64) },
        codex: null,
      };
    },
    {
      machineKey: machine,
      machineName: machine,
      shell: "hub",
      holdSockets: !options.live,
      info: options.info,
      wrapTransport: options.offline
        ? (liveTransport) =>
            new SwitchingTransport(
              {
                live: liveTransport,
                offline: offlineTransport(COPY_SOURCE, {
                  user: "cloud:fixture-device",
                  messages: OFFLINE_WORDS,
                  machineOnline: () => false,
                }),
              },
              "offline",
            )
        : undefined,
    },
  );
}

/** Shared routed `SessionDetail` mount for `session-from-copy` and `session-audit`. */
async function renderRoutedSession(machine: string, sessionId: string, shell: unknown): Promise<void> {
  setCurrentShell(shell as AppShell);
  clearLocalStorageSafely();
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");

  const router = await import("@tanstack/react-router");
  const rootRoute = router.createRootRoute({ component: () => <router.Outlet /> });
  const detailRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "sessions/$source/$id", component: SessionDetail });
  const listRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "sessions", component: () => null });
  const routes = router.createRouter({
    routeTree: rootRoute.addChildren([detailRoute, listRoute]),
    history: router.createMemoryHistory({ initialEntries: [`/sessions/claude/${sessionId}`] }),
  });
  await routes.load();

  renderAuditApp(
    <div data-fixture-root="" data-session-view="" className="flex h-full min-h-0 min-w-0 flex-col">
      <router.RouterProvider router={routes} />
    </div>,
    { machine, globalFeed: true },
  );
}

async function mountSessionFromCopy(): Promise<void> {
  mountCopyMockMachine(COPY_MACHINE, COPY_RECORD, {
    live: query.get("state") === "live",
    info: COPY_INFO,
    offline: copyMode === "offline",
  });
  await renderRoutedSession(COPY_MACHINE, COPY_SESSION, COPY_SHELL);
}

/*
 * The display audit fixture (`?fixture=session-audit`): one synthetic session
 * carrying the shapes a transcript audit has to look at — a wide table, long
 * code and inline code, a failed step inside a folded group, completed /
 * background / exit-code statuses, a question and its answered receipt, a
 * compaction seam, an interruption, a system line filed as a user message and
 * a cross-session wrapper as the title. Nothing here is real session data.
 *
 * `&phase=after` appends steps to the trailing group, to show a folded run
 * growing while the view stays put; `&state=working` says a turn is in flight.
 * The page is scrolled to the top after mounting so the offer, the jump button
 * and the first rows are the subject.
 */
const auditPath = "/home/studio/projects/demo";
const AUDIT_MACHINE = "studio-mac";
const AUDIT_SESSION = "9f4c1d20-6a3b-4c7e-8d15-2b0a5e9f3c71";
const AUDIT_ENVELOPE = `<cross-session-message from="uds:/tmp/droppen-ff.sock" from-name="droppen-ff" from-mode="prompting">`;
/** What the server's `title_line` makes of that envelope: the sender's words. */
const AUDIT_TITLE = "The cursor argument is agreed in #318; keep the blocked row until it lands.";
const AUDIT_BASE: TranscriptItem[] = [
  copyItem(0, "user", "text", "[Droppen] This session switched from account a***@example.com to b***@example.com.\n\nThe weekly quota is used up; continue from the interruption."),
  copyItem(1, "assistant", "thinking", "The status table is the widest thing on this page: three columns of prose, every cell a sentence. Read it before the release notes so the rows line up with what shipped."),
  copyItem(2, "assistant", "text", "I will start from the release notes and then read the status table, without fetching it again."),
  copyItem(3, "assistant", "tool_use", "List the release notes", {
    toolName: "Bash",
    toolUseId: "a-1",
    detail: "gh release list --repo example/service --limit 20 --json tagName,publishedAt,isDraft",
  }),
  copyItem(4, "user", "tool_result", "v6.1.0 2026-11-24T09:10:00Z\nv6.0.3 2026-11-19T15:42:00Z\nv6.0.2 2026-11-12T08:03:00Z", { resultOf: "a-1" }),
  copyItem(5, "assistant", "thinking", "The table will say which DCs still run 6.0.0; those are the rows that matter. Everything else is release housekeeping."),
  copyItem(6, "assistant", "tool_use", "Open the status table", {
    toolName: "Bash",
    toolUseId: "a-2",
    detail: "curl -sS --fail-with-body https://status.example.com/api/rows?limit=50",
  }),
  copyItem(7, "user", "tool_result", "Exit code: 1", { resultOf: "a-2", isError: true, detail: "curl: (22) the requested URL returned error: 502" }),
  copyItem(8, "assistant", "text", "The endpoint answered 502, so I am reading the table from the previous answer instead of asking again."),
  copyItem(9, "user", "text", "Use the rows from the last answer. Do not re-fetch the table."),
  copyItem(10, "assistant", "text", "### 状态总览（发布、回滚、旁路）\n\n| Surface | What changed | State |\n| --- | --- | --- |\n| relay | the idle timeout follows the heartbeat; three missed beats instead of a fixed minute | merged into main, waiting for the release train |\n| control | the review state is recognised by its own name, and pausing a lane no longer drops the queue | in review; the reviewer asked for one more test |\n| dashboard | the status table is paged by the server, so a long history no longer loads every row | blocked on the API shape above |\n| ledger | the retry budget is derived from the RTT sample instead of a constant | merged; the nightly soak run is still green |"),
  copyItem(11, "assistant", "text", "Run the audit before the table is regenerated:\n\n```sh\n./scripts/audit --check --with-a-very-long-flag=status-table --another-long-flag=every-row --output=/tmp/audit-report.jsonl\nssh deploy@host.example.com 'cd /srv/demo && ./scripts/audit --dry-run --with-a-very-long-flag=status-table --json'\n```\n"),
  copyItem(12, "assistant", "text", "The same run inline: `./scripts/audit --check --with-a-very-long-flag=status-table --another-long-flag=every-row` is what CI calls."),
  copyItem(13, "assistant", "tool_use", "How should the review state be recognised?", {
    toolName: "AskUserQuestion",
    toolUseId: "a-3",
    question: [
      {
        header: "Review state",
        multiSelect: false,
        question: "How should the review state be recognised?",
        options: [
          { label: "By the state name, automatically", description: "The state's own name carries it; an unmapped name stays local." },
          { label: "Chosen by hand per team", description: "One more setting, and a team that never sets it maps nothing." },
        ],
      },
    ],
  }),
  copyItem(14, "user", "tool_result", "Your questions have been answered: \"How should the review state be recognised?\"=\"By the state name, automatically (recommended)\". You can now continue with these answers in mind.", { resultOf: "a-3" }),
  copyItem(15, "assistant", "text", "Confirmed: the state name carries it, and an unmapped name stays local.\n\n| Field | Value |\n| --- | --- |\n| review | open |\n| unmapped | local only |"),
  copyItem(15.5, "system", "compact", "", { meta: "auto · 42,000 → 17,000 tokens" }),
  copyItem(16, "system", "text", "Interrupted"),
  copyItem(17, "assistant", "thinking", "Resuming after the interruption. The remaining rows are the ledger and the release train, in that order."),
  copyItem(18, "assistant", "tool_use", "Read the release train config", {
    toolName: "Read",
    toolUseId: "a-4",
    detail: "config/release-train.toml",
  }),
  copyItem(19, "user", "tool_result", "1  [train]\n2  cadence = \"weekly\"\n3  freeze = [\"friday\"]\n4  lanes = [\"relay\", \"control\", \"dashboard\", \"ledger\"]\n5  soak = \"nightly\"", { resultOf: "a-4" }),
  copyItem(20, "assistant", "tool_use", "Format the generated report", {
    toolName: "Bash",
    toolUseId: "a-5",
    detail: "jq -r '.rows[] | [.surface, .state] | @tsv' /tmp/audit-report.jsonl",
  }),
  copyItem(21, "user", "tool_result", "relay\tmerged\ncontrol\tin review\ndashboard\tblocked\nledger\tmerged", { resultOf: "a-5" }),
  copyItem(22, "assistant", "tool_use", "Re-run the soak for the ledger", {
    toolName: "Bash",
    toolUseId: "a-6",
    background: true,
    detail: "scripts/soak --lane ledger --minutes 30",
  }),
  copyItem(23, "assistant", "thinking", "The ledger soak is in the background; the rest can carry on. Nothing else is waiting on it."),
  copyItem(24, "assistant", "tool_use", "Update the rollout notes", {
    toolName: "Edit",
    toolUseId: "a-7",
    detail: "docs/rollout.md",
  }),
  copyItem(25, "user", "tool_result", "The file docs/rollout.md has been updated.", { resultOf: "a-7" }),
  copyItem(26, "assistant", "text", "The table is the last thing that needs a decision. The blocked row cannot move until the API shape is agreed, and the two merged rows are already on the train — everything else on this page is either waiting for the release window or done."),
  copyItem(27, "user", "text", "Fine. Keep the blocked row visible and open the review when the API shape lands."),
  copyItem(28, "assistant", "text", "Understood. The blocked row stays at the top of the table and the review opens the moment the shape is agreed.\n\nThe release train already holds the two merged rows. The soak is still running in the background; its receipt will land below when it ends, and the last table will be regenerated from that receipt."),
  copyItem(28.5, "assistant", "thinking", "The table can wait for the soak; start the dashboard doc now."),
  copyItem(28.6, "assistant", "tool_use", "Open the dashboard doc", {
    toolName: "Read",
    toolUseId: "a-7b",
    detail: "docs/status.md",
  }),
  copyItem(28.7, "user", "tool_result", "1  # Status\n2\n3  The table is generated from the soak.", { resultOf: "a-7b" }),
  copyItem(29, "assistant", "thinking", "The soak receipt is still out; while it runs, check the blocked row for the shape the table needs."),
  copyItem(30, "assistant", "tool_use", "Check the soak receipt", {
    toolName: "Bash",
    toolUseId: "a-8",
    detail: "cat /tmp/soak-ledger.jsonl | tail -5",
  }),
  copyItem(31, "assistant", "tool_use", "Rewrite the blocked row", {
    toolName: "Edit",
    toolUseId: "a-9",
    detail: "docs/status.md",
  }),
  copyItem(32, "user", "tool_result", "The file docs/status.md has been updated.", { resultOf: "a-9" }),
];
/** `&phase=after`: more steps in the same trailing run, so its counter grows. */
const AUDIT_MORE: TranscriptItem[] = [
  copyItem(33, "assistant", "thinking", "The receipt is late; read the paging branch for the shape the row needs instead of waiting."),
  copyItem(34, "assistant", "tool_use", "Read the paging branch", {
    toolName: "Bash",
    toolUseId: "a-10",
    detail: "git show origin/status-table-paging --stat",
  }),
  copyItem(35, "user", "tool_result", " docs/status.md | 12 +++++---\n 1 file changed, 7 insertions(+), 5 deletions(-)", { resultOf: "a-10" }),
  copyItem(36, "assistant", "thinking", "The branch is small and only touches the doc; the shape itself is unchanged."),
  copyItem(37, "assistant", "tool_use", "Compare the paging branch with main", {
    toolName: "Bash",
    toolUseId: "a-11",
    detail: "git diff main...origin/status-table-paging -- docs/status.md",
  }),
  copyItem(38, "user", "tool_result", "the branch adds the cursor argument and leaves every existing caller alone", { resultOf: "a-11" }),
  copyItem(38.5, "user", "text", `${AUDIT_ENVELOPE}\n\nThe cursor argument is agreed in #318; keep the blocked row until it lands.\n</cross-session-message>`),
];
const auditPhase = query.get("phase") === "after" ? [...AUDIT_BASE, ...AUDIT_MORE] : AUDIT_BASE;
const auditWorking = query.get("state") === "working";
const AUDIT_ROW: SessionSummary = createSessionSummary({
  ...COPY_ROW,
  id: AUDIT_SESSION,
  title: AUDIT_TITLE,
  cwd: auditPath,
  filePath: `${auditPath}/.claude/projects/demo/${AUDIT_SESSION}.jsonl`,
  gitBranch: "main",
  sizeBytes: 61_004,
  status: auditWorking ? "running" : "idle",
  activity: auditWorking ? "working" : "idle",
  agentName: "droppen-e1",
  updatedAt: "2026-11-08T09:31:00Z",
});
const AUDIT_QUESTION: components["schemas"]["SessionQuestion"] = {
  requestId: "q-1",
  toolUseId: "a-3",
  state: "answered",
  createdAt: "2026-11-08T09:25:00Z",
  answeredAt: "2026-11-08T09:26:00Z",
  answeredBy: null,
  answers: { "How should the review state be recognised?": "By the state name, automatically (recommended)" },
  response: null,
  questions: [
    {
      header: "Review state",
      multiSelect: false,
      question: "How should the review state be recognised?",
      options: [
        { label: "By the state name, automatically", description: "The state's own name carries it; an unmapped name stays local." },
        { label: "Chosen by hand per team", description: "One more setting, and a team that never sets it maps nothing." },
      ],
    },
  ],
};
const AUDIT_RECORD: SessionRecord = createSessionRecord(AUDIT_ROW, auditPhase, {
  cliChoice: COPY_RECORD.cliChoice,
  injection: auditWorking
    ? { state: "running", startedAt: "2026-11-08T09:30:00Z", finishedAt: null, interrupted: false, error: null }
    : null,
  contextTokens: 42_000,
  contextWindow: 200_000,
  claudeRoot: "managed",
  account: COPY_ACCOUNT,
  questions: [AUDIT_QUESTION],
});
const AUDIT_STATE: FeedCopy = {
  started: true,
  startIndex: 0,
  endIndex: auditPhase.length,
  items: auditPhase,
  fp: "audit-fp",
  prefixFp: sessionPrefixFingerprint(AUDIT_RECORD.sigSeq, auditPhase.length),
};
const isAudit = (source: string, id: string) => source === "claude" && id === AUDIT_SESSION;
const AUDIT_MIRROR = {
  row: (source: string, id: string) => (isAudit(source, id) ? AUDIT_ROW : undefined),
  sessionNow: (source: string, id: string) => (isAudit(source, id) ? { source, id, state: AUDIT_STATE, seq: 3, freshestMs: COPY_AS_OF } : null),
  whenLoaded: async () => undefined,
  sessionHeld: async (source: string, id: string) => AUDIT_MIRROR.sessionNow(source, id),
};
const AUDIT_SHELL = {
  ...COPY_SHELL,
  machine: (key: string | null | undefined) => (key === AUDIT_MACHINE ? { mirror: AUDIT_MIRROR, transport: { current: "live" } } : null),
};

async function mountSessionAudit(): Promise<void> {
  const server = mountCopyMockMachine(AUDIT_MACHINE, AUDIT_RECORD, {
    live: true,
    info: { key: AUDIT_MACHINE, name: AUDIT_MACHINE, state: "online", since: 0, canManage: true, live: "live" },
  });
  server.setErrorInterceptor((_request, url) => {
    if (url.pathname === `/api/sessions/claude/${AUDIT_SESSION}/first-unread`) {
      return Response.json({ index: 41, count: 13 });
    }
    if (url.pathname === `/api/sessions/claude/${AUDIT_SESSION}/seen`) {
      return Response.json({ accepted: true, previousReadAt: "2026-11-08T09:10:00.000Z" });
    }
    return null;
  });
  await renderRoutedSession(AUDIT_MACHINE, AUDIT_SESSION, AUDIT_SHELL);
  // Open at the bottom so the visit's arrival report is made, then move to
  // the top: that is where the audit's rows (and the first-unread offer) are.
  setTimeout(() => {
    const sc = document.querySelector<HTMLElement>(".transcript-scroll");
    if (sc) sc.scrollTop = sc.scrollHeight;
  }, 50);
  for (const ms of [900, 1200, 1700]) {
    setTimeout(() => document.querySelector<HTMLElement>(".transcript-scroll")?.scrollTo({ top: 0 }), ms);
  }
}

// The agents, diagrams, images and session-opening fixtures' words go through
// i18n (counts, "5 min ago", the diagram and picture controls' labels, what an
// opening session waits for): English unless `&lang=` names another of the
// app's languages.

// The landing page in full, with the hub's switches at their defaults and no
// release to look up: the page's own composition, for a live screenshot.
function LandingFixture() {
  return <LandingPage release={null} />;
}

// Fixture copy goes through i18n (including cloud and welcome fixtures):
// mark both on-demand bundles active so every fixture's `applyLanguage` awaits them.
void loadLanguageBundle("cloud");
void loadLanguageBundle("welcome");

// Fixture copy goes through i18n: English unless `&lang=` names another app
// language.
if (fixture === "new-chat") {
  await mountNewChat();
} else if (fixture === "acp-permission") {
  await mountAcpPermission(query);
} else if (fixture === "session-list") {
  await mountSessionList();
} else if (fixture === "search-lazy-fold") {
  await mountSearchLazyFold();
} else if (fixture === "tool-use") {
  await mountToolUse(query);
} else if (fixture === "cross-session") {
  await mountCrossSession(query);
} else if (fixture === "quota") {
  await mountQuota(query);
} else if (fixture === "accounts") {
  await mountAccounts(query);
} else if (fixture === "cloud-bar") {
  await mountCloudBar();
} else if (fixture === "connection-log") {
  await mountConnectionLog();
} else if (fixture === "no-copy") {
  await mountNoCopy();
} else if (fixture === "session-from-copy") {
  await mountSessionFromCopy();
} else if (fixture === "session-audit") {
  await mountSessionAudit();
} else if (fixture === "welcome") {
  await mountWelcome(query);
} else if (fixture === "desktop-app") {
  await mountDesktopApp(query);
} else if (fixture === "updates") {
  await mountUpdates(query);
} else {
  if (fixture === "agents" || fixture === "diagrams" || fixture === "hostile" || fixture === "images" || fixture === "session-opening" || fixture === "landing")
    await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  if (fixture === "images") {
    // Cloud mode is the hub's marker in the shell (`lib/hub/config.ts`),
    // where no picture from elsewhere is ever asked for.
    if (query.get("cloud")) {
      const marker = document.createElement("meta");
      marker.name = "droppen-hub";
      marker.content = "wss://hub.example";
      document.head.prepend(marker);
    } else {
      requestImage(LOADED_IMAGE);
    }
  }
  createRoot(document.getElementById("root")!).render(
    fixture === "devices" ? (
      <DevicesFixture />
    ) : fixture === "agents" ? (
      <AgentsFixture />
    ) : fixture === "diagrams" ? (
      <DiagramsFixture />
    ) : fixture === "hostile" ? (
      <HostileFixture />
    ) : fixture === "images" ? (
      <ImagesFixture />
    ) : fixture === "session-opening" ? (
      <SessionOpeningFixture />
    ) : fixture === "landing" ? (
      <LandingFixture />
    ) : (
      <SettingsFixture />
    ),
  );
}
