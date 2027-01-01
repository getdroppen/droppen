/**
 * Lightweight preview scenario metadata without app imports so the preview
 * entrypoint can parse URL params and resolve routes before loading the app.
 */

export type PreviewScenarioId =
  | "workspace-default"
  | "session-streaming"
  | "session-tools"
  | "session-turn-running"
  | "session-thinking-tail"
  | "session-prose-after-running"
  | "session-capsule-mixed"
  | "session-steps-only-bubble"
  | "session-background"
  | "session-approvals"
  | "session-approval-only"
  | "session-cross-agent"
  | "session-long-history"
  | "session-many-inputs"
  | "session-errors"
  | "session-schedules"
  | "session-auto-mode"
  | "session-new"
  | "session-new-fallback"
  | "voice-idle"
  | "voice-recording"
  | "voice-transcribing"
  | "voice-error"
  | "voice-error-no-key"
  | "voice-error-credit"
  | "voice-error-network"
  | "voice-too-short"
  | "voice-mic-denied"
  | "voice-recorder-unloaded"
  | "voice-insecure"
  | "voice-no-provider"
  | "voice-split"
  | "voice-unreachable"
  | "voice-reloaded"
  | "instant-chat"
  | "workspace-split"
  | "list-showcase"
  | "settings-general"
  | "settings-multi-device"
  | "settings-accounts"
  | "accounts-quota-alerts"
  | "accounts-quota-layout"
  | "accounts-empty"
  | "settings-mcp-empty"
  | "settings-mcp"
  | "settings-mcp-checking"
  | "settings-mcp-error"
  | "settings-mcp-long"
  | "settings-voice"
  | "settings-voice-empty"
  | "settings-voice-edit"
  | "settings-voice-full"
  | "settings-access"
  | "settings-access-single"
  | "settings-schedules"
  | "settings-schedules-empty"
  | "settings-schedules-old-device"
  | "settings-schedules-error"
  | "settings-schedules-many"
  | "settings-schedules-other-clock"
  | "desktop-updates"
  | "alerts-local"
  | "empty-fresh"
  | "error-offline"
  | "error-boundary"
  | "cloud-devices"
  | "cloud-empty-devices"
  | "cloud-outdated"
  | "cloud-security-alerts"
  | "cloud-account"
  | "cloud-pairing"
  | "cloud-pairing-failed"
  | "cloud-hub-offline"
  | "cloud-second-computer"
  | "cloud-second-computer-offline"
  | "cloud-passkey-only"
  | "cloud-link-done"
  | "cloud-sign-in"
  | "cloud-email-sign-in"
  | "cloud-email-sign-in-used"
  | "tour-app"
  | "tour-devices"
  | "tour-phone"
  | "tour-pair";

export type PreviewScenarioGroup = "sessions" | "workspace" | "settings" | "states" | "cloud" | "tour";

export type PreviewDesktopUpdatePreset =
  | "ready"
  | "downloading"
  | "idle"
  | "checking"
  | "installing"
  | "restarting"
  | "long-notes"
  | "translocated"
  | "package"
  | "problem-signature";

/**
 * How a voice input scenario puts the composer's microphone button in its
 * state once the scenario mounts (`preview/fake-microphone.ts` is the
 * microphone): `press` presses it once; `listen` presses it and lets the
 * synthetic microphone speak for about 3.5 s, long enough to fill the
 * recording modal's waveform; `record` presses it, lets the microphone speak
 * for about 1.5 s and presses the modal's stop, which sends the recording;
 * `record-briefly` does the same after 0.2 s, too short to send.
 */
export interface PreviewVoicePreset {
  readonly microphone?: "granted" | "denied" | "missing" | "unloaded" | "insecure" | "unsupported";
  readonly drive?: "press" | "listen" | "record" | "record-briefly";
  /** The page before this one went with voice input under way: the line that says so is up. */
  readonly reloaded?: boolean;
}

export interface PreviewScenarioMeta {
  readonly id: PreviewScenarioId;
  readonly label: string;
  readonly group: PreviewScenarioGroup;
  readonly description: string;
  readonly defaultRoute: string;
  readonly desktop?: boolean;
  readonly desktopUpdatePreset?: PreviewDesktopUpdatePreset;
  readonly cloud?: true;
  readonly crashMessage?: string;
  /**
   * A selector the preview clicks once, when it appears after the scenario
   * mounts: a dialog the screenshot should show open, without a production
   * deep link for it.
   */
  readonly openOnLoad?: string;
  /** A voice input scenario's microphone and button (`PreviewVoicePreset`). */
  readonly voice?: PreviewVoicePreset;
  /** Mount two writable synthetic devices so Settings shows the header DevicePicker. */
  readonly multiDevice?: boolean;
}

export const DEFAULT_SCENARIO_ID: PreviewScenarioId = "workspace-default";

/** The session whose composer the voice input scenarios show. */
const VOICE_ROUTE = "/sessions/claude/sess-checkout-retry";

export const PREVIEW_SCENARIO_META: readonly PreviewScenarioMeta[] = [
  // --- Sessions ---
  {
    id: "workspace-default",
    label: "Default workspace",
    group: "sessions",
    description: "Multi-project sessions across Claude Code, Codex, ACP, and external read-only",
    defaultRoute: "/sessions/claude/sess-checkout-retry",
  },
  {
    id: "session-streaming",
    label: "Session · Streaming & Markdown",
    group: "sessions",
    description: "Live draft thinking tokens, KaTeX math, Mermaid diagram, diff, wide table, and attachments",
    defaultRoute: "/sessions/claude/sess-streaming-live",
  },
  {
    id: "session-tools",
    label: "Session · All tool states",
    group: "sessions",
    description: "Collapsed StepGroup, Claude/MCP/Codex/ACP tools, failed/rejected/running/background, 35-line fold",
    defaultRoute: "/sessions/claude/sess-tool-matrix",
  },
  {
    id: "session-turn-running",
    label: "Session · Active turn call",
    group: "sessions",
    description: "Interrupted previous turn with an orphaned call beside a running call in the active turn",
    defaultRoute: "/sessions/acp/sess-turn-running",
  },
  {
    id: "session-thinking-tail",
    label: "Session · Trailing thinking",
    group: "sessions",
    description: "Working ACP session ending on an active thinking row (Model A synthetic fixture)",
    defaultRoute: "/sessions/acp/sess-thinking-tail",
  },
  {
    id: "session-prose-after-running",
    label: "Session · Prose after running group",
    group: "sessions",
    description: "Collapsed StepGroup with unfinished calls followed by assistant prose (Model A synthetic fixture)",
    defaultRoute: "/sessions/acp/sess-prose-after-running",
  },
  {
    id: "session-capsule-mixed",
    label: "Session · Mixed running capsule",
    group: "sessions",
    description: "In-progress StepGroup with failed, rejected, and running counts alongside a live tool row",
    defaultRoute: "/sessions/acp/sess-capsule-mixed",
  },
  {
    id: "session-steps-only-bubble",
    label: "Session · Steps-only bubbles",
    group: "sessions",
    description: "Bubble layout with running and completed steps-only agent turns beside a long-prose reference turn",
    defaultRoute: "/sessions/acp/sess-steps-only-running",
  },
  {
    id: "session-background",
    label: "Sessions · Background tasks",
    group: "sessions",
    description: "Background tasks in a directory with working, queued, asking, and unread sessions",
    defaultRoute: "/sessions",
  },
  {
    id: "session-approvals",
    label: "Session · Approvals & queue",
    group: "sessions",
    description: "Claude + ACP permission cards, single/multi-select questions, server queue, Turbo/fallback/rotation",
    defaultRoute: "/sessions/claude/sess-approvals-live",
  },
  {
    id: "session-approval-only",
    label: "Session · Approval only",
    group: "sessions",
    description: "Pending Claude tool permission with no question: header shows needs approval while sidebar shows waiting",
    defaultRoute: "/sessions/claude/sess-approval-only",
  },
  {
    id: "session-cross-agent",
    label: "Session · Cross-agent & subagents",
    group: "sessions",
    description: "Cross-session messages, Droppen turn_end/waiting receipts, and Claude/Codex subagent lineage",
    defaultRoute: "/sessions/claude/sess-coordinator",
  },
  {
    id: "session-long-history",
    label: "Session · Long history (840)",
    group: "sessions",
    description: "840 items with bidirectional pagination, CompactDivider, CommandChip, search jump, and interrupt",
    defaultRoute: "/sessions/claude/sess-long-history",
  },
  {
    id: "session-many-inputs",
    label: "Session · Many inputs (1,100)",
    group: "sessions",
    description: "1,100 prompts: the input rail's count of earlier inputs passes a thousand (+1K); also in a split screen",
    defaultRoute: "/sessions/claude/sess-many-inputs",
  },
  {
    id: "session-errors",
    label: "Session · Errors, opening & copy",
    group: "sessions",
    description: "CLI failure banner, opening progress bar, offline read-only copy, and missing-copy states",
    defaultRoute: "/sessions/claude/sess-cli-error",
  },
  {
    id: "session-schedules",
    label: "Session · Scheduled messages",
    group: "sessions",
    description: "A session scheduled tasks send and report to: a message made for later from its menu, and what archiving it asks first",
    defaultRoute: "/sessions/claude/sess-checkout-retry",
  },
  {
    id: "session-auto-mode",
    label: "Session · Auto mode unavailable",
    group: "sessions",
    description: "A scheduled task's session on a gateway that does not answer auto mode's safety check: why its turn failed, and where to choose another mode",
    defaultRoute: "/sessions/claude/sess-gateway-changelog",
  },
  {
    id: "session-new",
    label: "New session composer",
    group: "sessions",
    description: "Composer with recent directories, models, efforts, permissions, accounts, and ACP agents",
    defaultRoute: "/sessions/new",
  },
  {
    id: "session-new-fallback",
    label: "New session · Gateway fallback",
    group: "sessions",
    description: "New session on a Claude fallback gateway without a model list: defaults to Claude Code's own default",
    defaultRoute: "/sessions/new",
  },
  {
    id: "voice-idle",
    label: "Voice input · Idle",
    group: "sessions",
    description: "The composer's microphone button at rest beside send, with OpenAI as the default speech-to-text provider",
    defaultRoute: VOICE_ROUTE,
    voice: {},
  },
  {
    id: "voice-recording",
    label: "Voice input · Recording",
    group: "sessions",
    description: "The recording modal over the synthetic microphone: live waveform, running time against the 2:00 limit, the large stop button and × to cancel",
    defaultRoute: VOICE_ROUTE,
    voice: { drive: "listen" },
  },
  {
    id: "voice-transcribing",
    label: "Voice input · Transcribing",
    group: "sessions",
    description: "A recording sent to the device, whose transcription is held open: the modal's spinner and × to throw it away",
    defaultRoute: VOICE_ROUTE,
    voice: { drive: "record" },
  },
  {
    id: "voice-error",
    label: "Voice input · Error: invalid key",
    group: "sessions",
    description: "The provider refused its API key: the reason, the provider's redacted words and the way to Settings › Voice input",
    defaultRoute: VOICE_ROUTE,
    voice: { drive: "record" },
  },
  {
    id: "voice-error-no-key",
    label: "Voice input · Error: no key saved",
    group: "sessions",
    description: "The device refused before sending anything: no API key is saved for the provider (409 invalid_key), with the way to Settings › Voice input",
    defaultRoute: VOICE_ROUTE,
    voice: { drive: "record" },
  },
  {
    id: "voice-error-credit",
    label: "Voice input · Error: out of credit",
    group: "sessions",
    description: "The provider's account has no credit left (out_of_credit)",
    defaultRoute: VOICE_ROUTE,
    voice: { drive: "record" },
  },
  {
    id: "voice-error-network",
    label: "Voice input · Error: provider unreachable",
    group: "sessions",
    description: "The device could not reach the provider (network)",
    defaultRoute: VOICE_ROUTE,
    voice: { drive: "record" },
  },
  {
    id: "voice-too-short",
    label: "Voice input · Too short",
    group: "sessions",
    description: "A recording under half a second, refused before anything is sent",
    defaultRoute: VOICE_ROUTE,
    voice: { drive: "record-briefly" },
  },
  {
    id: "voice-mic-denied",
    label: "Voice input · Microphone refused",
    group: "sessions",
    description: "The browser refused the microphone: the struck-through button and how to allow it",
    defaultRoute: VOICE_ROUTE,
    voice: { microphone: "denied", drive: "press" },
  },
  {
    id: "voice-recorder-unloaded",
    label: "Voice input · Recorder not loaded",
    group: "sessions",
    description: "The recorder's file could not be fetched (the device restarting for an update, or the connection gone): said as that, not as the microphone",
    defaultRoute: VOICE_ROUTE,
    voice: { microphone: "unloaded", drive: "press" },
  },
  {
    id: "voice-insecure",
    label: "Voice input · Insecure page",
    group: "sessions",
    description: "A plain http page on the local network, where browsers offer no microphone: the button greyed, with the reason",
    defaultRoute: VOICE_ROUTE,
    voice: { microphone: "insecure", drive: "press" },
  },
  {
    id: "voice-no-provider",
    label: "Voice input · No provider",
    group: "sessions",
    description: "No speech-to-text provider configured: the composer omits the microphone button",
    defaultRoute: VOICE_ROUTE,
    voice: {},
  },
  {
    id: "voice-split",
    label: "Voice input · Split screen",
    group: "sessions",
    description: "Two sessions side by side on a screen, each composer with its own microphone button: a transcript goes only into the composer it was recorded in",
    defaultRoute: "/screens/scr-voice-split",
    voice: {},
  },
  {
    id: "voice-unreachable",
    label: "Voice input · Providers not read",
    group: "sessions",
    description: "The device's provider list could not be read (503, nothing cached): the composer omits the microphone button",
    defaultRoute: VOICE_ROUTE,
    voice: {},
  },
  {
    id: "voice-reloaded",
    label: "Voice input · Lost with a reload",
    group: "sessions",
    description: "The page was reloaded while a transcription was under way: the composer's line says it was lost",
    defaultRoute: VOICE_ROUTE,
    voice: { reloaded: true },
  },

  // --- Workspace & Chat ---
  {
    id: "instant-chat",
    label: "Instant chat (SSE)",
    group: "workspace",
    description: "Multi-turn API chat with live text/event-stream token replies",
    defaultRoute: "/chat/api/chat-api-release",
  },
  {
    id: "workspace-split",
    label: "Workspace · Split, Term, Files, Stats",
    group: "workspace",
    description: "3-pane split screen (session + interactive terminal + files) plus 7/30/90d usage stats",
    defaultRoute: "/screens/scr-dev-workspace",
  },

  // --- Settings & Accounts ---
  {
    id: "list-showcase",
    label: "List · Rows & states",
    group: "settings",
    description: "Interactive normal and compact lists, long content, disabled controls, errors, empty and loading states",
    defaultRoute: "/settings",
  },
  {
    id: "settings-general",
    label: "Settings · General",
    group: "settings",
    description: "General preferences, retention, Bark notifications, and populated Access/Plugins/Schedules tabs",
    defaultRoute: "/settings",
  },
  {
    id: "settings-multi-device",
    label: "Settings · Multi-device",
    group: "settings",
    description: "Two writable devices with a long synthetic hostname plus neutral accounts, ACP agents, and MCP servers",
    defaultRoute: "/settings",
    multiDevice: true,
  },
  {
    id: "settings-accounts",
    label: "Settings · Accounts, compact & ACP",
    group: "settings",
    description: "All 5 auto-compact states, Codex env, ACP ready/missing/unchecked, and shared limit log",
    defaultRoute: "/settings?section=accounts",
  },
  {
    id: "accounts-quota-alerts",
    label: "Accounts · Quota & alert states",
    group: "settings",
    description: "5h+weekly, weekly-only, no-data, 3d stale probe, expired /usage, 7d local, rest chips, signed-out local",
    defaultRoute: "/settings?section=accounts",
  },
  {
    id: "accounts-quota-layout",
    label: "Accounts · Quota bar layout",
    group: "settings",
    description: "Multi-model Antigravity quotas, long-date weekly (Fable), single-window, stale dimmed, and 0%/100% bars",
    defaultRoute: "/settings?section=accounts",
  },
  {
    id: "accounts-empty",
    label: "Accounts · Empty",
    group: "settings",
    description: "Zero configured Claude/Codex accounts and empty ACP presets",
    defaultRoute: "/settings?section=accounts",
  },
  {
    id: "settings-mcp-empty",
    label: "MCP servers · Empty",
    group: "settings",
    description: "No configured servers. Import candidates are available.",
    defaultRoute: "/settings?section=mcp",
  },
  {
    id: "settings-mcp",
    label: "MCP servers · HTTP and stdio",
    group: "settings",
    description: "Ready, failed and disabled servers, hidden arguments and an import conflict.",
    defaultRoute: "/settings?section=mcp",
  },
  {
    id: "settings-mcp-checking",
    label: "MCP servers · Checking",
    group: "settings",
    description: "The first connection test stays pending for ten seconds.",
    defaultRoute: "/settings?section=mcp",
    openOnLoad: '[data-mcp-check="example-docs"]',
  },
  {
    id: "settings-mcp-error",
    label: "MCP servers · Errors",
    group: "settings",
    description: "One enabled and one disabled server failed. Expand to request diagnostics.",
    defaultRoute: "/settings?section=mcp",
  },
  {
    id: "settings-mcp-long",
    label: "MCP servers · Long content",
    group: "settings",
    description: "Long names, targets, keys and tool names with the first row expanded.",
    defaultRoute: "/settings?section=mcp",
    openOnLoad: '[data-mcp-server="example-docs"] [data-list-summary] button[aria-controls]',
  },
  {
    id: "settings-voice",
    label: "Settings · Voice input providers",
    group: "settings",
    description: "Four speech-to-text providers: OpenAI default, Gemini missing its key, a custom OpenAI-compatible address, and Fish Audio",
    defaultRoute: "/settings?section=voice",
  },
  {
    id: "settings-voice-empty",
    label: "Settings · Voice input (empty)",
    group: "settings",
    description: "Zero configured speech-to-text providers showing the empty state",
    defaultRoute: "/settings?section=voice",
  },
  {
    id: "settings-voice-edit",
    label: "Settings · Voice provider form",
    group: "settings",
    description: "The add/edit form open on the custom OpenAI-compatible provider: base URL, write-only key shown as saved, model, and language hint",
    defaultRoute: "/settings?section=voice",
    openOnLoad: '[data-voice-edit="custom"]',
  },
  {
    id: "settings-voice-full",
    label: "Settings · Voice providers at the limit",
    group: "settings",
    description: "Sixteen speech-to-text providers, the most an instance keeps: the add button is off and says the limit is reached",
    defaultRoute: "/settings?section=voice",
  },
  {
    id: "settings-access",
    label: "Settings · Access & Cloud link",
    group: "settings",
    description: "Password auth, active sessions revocation, linked cloud status, remote access, and plugins",
    defaultRoute: "/settings?section=access",
  },
  {
    id: "settings-access-single",
    label: "Settings · Access (current session only)",
    group: "settings",
    description: "Password auth with only the current signed-in session in the framed session list",
    defaultRoute: "/settings?section=access",
  },
  {
    id: "settings-schedules",
    label: "Settings · Scheduled tasks",
    group: "settings",
    description: "Every state of a task and of a run, two tasks waiting for approval, and the finished ones folded away",
    defaultRoute: "/settings?section=scheduled%20tasks",
  },
  {
    id: "settings-schedules-empty",
    label: "Settings · Scheduled tasks (empty)",
    group: "settings",
    description: "Zero scheduled tasks showing the empty state and creation trigger",
    defaultRoute: "/settings?section=scheduled%20tasks",
  },
  {
    id: "settings-schedules-old-device",
    label: "Settings · Scheduled tasks (device to update)",
    group: "settings",
    description: "A device from before run records: the list and form it always had, and a line that says what updating brings",
    defaultRoute: "/settings?section=scheduled%20tasks",
  },
  {
    id: "settings-schedules-error",
    label: "Settings · Scheduled tasks (error)",
    group: "settings",
    description: "The device fails to give its scheduled tasks: the reason, and a retry",
    defaultRoute: "/settings?section=scheduled%20tasks",
  },
  {
    id: "settings-schedules-many",
    label: "Settings · Scheduled tasks (long list)",
    group: "settings",
    description: "More than fifty scheduled tasks on one device",
    defaultRoute: "/settings?section=scheduled%20tasks",
  },
  {
    id: "settings-schedules-other-clock",
    label: "Settings · Scheduled tasks (device in another time zone)",
    group: "settings",
    description: "A device three hours behind this browser: whose clock each time is on",
    defaultRoute: "/settings?section=scheduled%20tasks",
  },
  {
    id: "desktop-updates",
    label: "Desktop · Updates & app settings",
    group: "settings",
    description: "Desktop bridge on /updates (ready/downloading/place/problem) + Settings → Desktop app",
    defaultRoute: "/updates",
    desktop: true,
    desktopUpdatePreset: "ready",
  },

  // --- States & Alerts ---
  {
    id: "alerts-local",
    label: "Alerts · Version drift & CLI tools",
    group: "states",
    description: "VersionBanner drift, archive retention, and missing/outdated CLI tool alerts (Desktop mode)",
    defaultRoute: "/sessions",
    desktop: true,
    desktopUpdatePreset: "idle",
  },
  {
    id: "empty-fresh",
    label: "Empty workspace",
    group: "states",
    description: "Fresh instance with zero sessions, folders, chats, terminals, plugins, or schedules",
    defaultRoute: "/sessions",
  },
  {
    id: "error-offline",
    label: "Offline read-only copy (503)",
    group: "states",
    description: "Offline machine read-only copy state where write requests return 503 machine_offline",
    defaultRoute: "/sessions/claude/sess-offline-copy",
  },
  {
    id: "error-boundary",
    label: "Error boundary crash recovery",
    group: "states",
    description: "Renders AppErrorBoundary fallback while keeping the preview switcher interactive outside it",
    defaultRoute: "/sessions",
    crashMessage: "Preview simulated render exception (AppErrorBoundary recovery test).",
  },

  // --- Cloud & Devices ---
  {
    id: "cloud-devices",
    label: "Cloud · My devices (multi-host)",
    group: "cloud",
    description: "Online Studio Mac & Linux Workstation, offline Office Mini, hostname/os/agentVersion, relays, and unread counts",
    defaultRoute: "/devices",
    cloud: true,
  },
  {
    id: "cloud-empty-devices",
    label: "Cloud · Empty devices",
    group: "cloud",
    description: "Cloud account with zero AI host devices enrolled and onboarding guidance",
    defaultRoute: "/devices",
    cloud: true,
  },
  {
    id: "cloud-outdated",
    label: "Cloud · Outdated agent version",
    group: "cloud",
    description: "Legacy 0.1.94 agent awaiting upgrade (chain_v3 waiting + relays unsupported) beside current Studio Mac",
    defaultRoute: "/devices",
    cloud: true,
  },
  {
    id: "cloud-security-alerts",
    label: "Cloud · Security alerts stack",
    group: "cloud",
    description: "Unverified email, downgrade grace, passkey/password changes, unjoined device, pending recovery, peer changes, key rotation & missing UK",
    defaultRoute: "/devices",
    cloud: true,
  },
  {
    id: "cloud-account",
    label: "Cloud · Account settings",
    group: "cloud",
    description: "Account email, password, passkeys, recovery words, plan/billing, and recent sign-in changes (/account)",
    defaultRoute: "/account",
    cloud: true,
  },
  {
    id: "cloud-pairing",
    label: "Cloud · Pairing in progress",
    group: "cloud",
    description: "Unjoined browser device showing live QR offer, 8-digit pairing code tab, and recovery words flow",
    defaultRoute: "/devices",
    cloud: true,
  },
  {
    id: "cloud-pairing-failed",
    label: "Cloud · Pairing failed (429)",
    group: "cloud",
    description: "Code pairing screen hitting 429 too_many_pairings error with recovery & QR fallback actions",
    defaultRoute: "/devices",
    cloud: true,
  },
  {
    id: "cloud-hub-offline",
    label: "Cloud · Hub offline (cached copy)",
    group: "cloud",
    description: "Hub unreachable after hydration: CloudBar reconnecting status, OfflineNotice, and read-only cached transcript",
    defaultRoute: "/sessions/claude/sess-cloud-rate-limit",
    cloud: true,
  },
  {
    id: "cloud-second-computer",
    label: "Cloud · Second computer (main disconnected)",
    group: "cloud",
    description: "Viewing Linux Workstation while the main device Studio Mac is online but not yet connected",
    defaultRoute: "/m/m-workstation-linux/sessions/codex/sess-cloud-node-bump",
    cloud: true,
  },
  {
    id: "cloud-second-computer-offline",
    label: "Cloud · Second computer (main offline)",
    group: "cloud",
    description: "Viewing Linux Workstation while the main device Studio Mac is offline",
    defaultRoute: "/m/m-workstation-linux/sessions/codex/sess-cloud-node-bump",
    cloud: true,
  },
  {
    id: "cloud-passkey-only",
    label: "Cloud · Passkey, no password",
    group: "cloud",
    description: "An account that signs in with a passkey alone: the offer to set a password for the phone",
    defaultRoute: "/devices",
    cloud: true,
  },
  {
    id: "cloud-link-done",
    label: "Cloud · Device added, next step",
    group: "cloud",
    description: "The sign-in window after adding this device (/link), for an account with a passkey alone: the phone is next",
    defaultRoute: "/link",
    cloud: true,
  },
  {
    id: "cloud-sign-in",
    label: "Cloud · Sign in",
    group: "cloud",
    description: "The real sign-in page on a device without the account's passkey; every password is refused until one is set",
    defaultRoute: "/signin",
    cloud: true,
  },
  {
    id: "cloud-email-sign-in",
    label: "Cloud · Sign in by e-mail",
    group: "cloud",
    description: "The real sign-in page where the hub sends sign-in links, for an account whose password is forgotten; a link's own page is `/signin#t=v1.preview-ok.1.sample`",
    defaultRoute: "/signin",
    cloud: true,
  },
  {
    id: "cloud-email-sign-in-used",
    label: "Cloud · Signed in by e-mail",
    group: "cloud",
    description: "A device in the account hears that a link sent by e-mail signed someone in",
    defaultRoute: "/devices",
    cloud: true,
  },

  // --- Product tour (`pnpm shots:product`) ---
  {
    id: "tour-app",
    label: "Tour · Mac app",
    group: "tour",
    description: "The Mac app signed in to an account with two more computers: every computer's sessions in one list, a question, a split screen, terminals",
    defaultRoute: "/sessions/claude/tour-rate-limit",
  },
  {
    id: "tour-devices",
    label: "Tour · my.droppen.app in a browser",
    group: "tour",
    description: "The same account's devices page, with what needs you on every computer",
    defaultRoute: "/devices",
    cloud: true,
  },
  {
    id: "tour-phone",
    label: "Tour · my.droppen.app on a phone",
    group: "tour",
    description: "The same account from the phone that is looking; opening the MacBook Pro shows its sessions live",
    defaultRoute: "/devices",
    cloud: true,
  },
  {
    id: "tour-pair",
    label: "Tour · Adding a phone",
    group: "tour",
    description: "A phone that signed in and shows the QR code another device scans to let it in",
    defaultRoute: "/devices",
    cloud: true,
  },
];

const BY_ID = new Map<string, PreviewScenarioMeta>(
  PREVIEW_SCENARIO_META.map((entry) => [entry.id, entry]),
);

export function isScenarioId(value: string | null | undefined): value is PreviewScenarioId {
  return typeof value === "string" && BY_ID.has(value);
}

export function getScenarioMeta(id: string | null | undefined): PreviewScenarioMeta {
  return (id ? BY_ID.get(id) : undefined) ?? BY_ID.get(DEFAULT_SCENARIO_ID)!;
}
