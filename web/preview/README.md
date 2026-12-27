# Standalone Frontend Preview (`web/preview/`)

Run the real Droppen web app against strongly typed, 100% synthetic in-memory mock data (`web/fixtures/`) with zero backend process, zero real accounts, and zero impact on the production `web/dist` bundle.

## Commands

| Command | Purpose |
|---|---|
| `pnpm dev:preview` | Start the standalone Vite dev server on `http://localhost:5181` (override with `DROPPEN_PREVIEW_PORT`) |
| `pnpm build:preview` | Build the static preview bundle into `web/dist-preview/` |
| `pnpm preview:shots` | Capture clean Playwright screenshots across scenarios × `light`/`dark` × real `1440×1000`/`390×844` viewports into a directory outside the repo |
| `pnpm check:preview` | Run static isolation, strict-typing, and synthetic-email checks (`scripts/check-preview-boundary.mjs`) |
| `pnpm typecheck` | Typecheck `web/src`, `web/fixtures`, and `web/preview` in one pass (`web/tsconfig.json`) against OpenAPI `schema.d.ts` |
| `pnpm lint:web` | Lint `web/src`, `web/fixtures`, and `web/preview` with Biome |
| `pnpm --filter @droppen/web exec tsx --test test/preview-*.test.ts` | Run the preview boundary, router, mock-transport/FeedHub contract, and scenario unit tests |

## URL Parameters

| Parameter | Values | Default | Effect |
|---|---|---|---|
| `scenario` | Any scenario ID from the table below (83 built-in scenarios: 65 local + 18 cloud) | `workspace-default` | Loads the named synthetic dataset and navigates to its default route |
| `route` | Any same-origin relative path (e.g. `/sessions/codex/sess-search-index`, `/files?path=/Users/alex/code/shop-api`) | Scenario default | Overrides the initial app route (protocol-relative `//` and external URLs are rejected) |
| `theme` | `light` \| `dark` | Stored / system | Applies the color theme before mount |
| `lang` | `en` \| `zh-CN` \| `zh-TW` \| `ja` | Stored / browser | Applies the UI language before mount |
| `viewport` | `full` \| `desktop` \| `mobile` | `full` | Frames the preview in a `1440×1000` or `390×844` stage without losing live state |
| `chrome` | `1` \| `0` (`false`) | `1` | Set `chrome=0` to hide the floating preview switcher bar for clean screenshots |
| `reconnectHoldMs` | Non-negative integer (`0`..`600000`) or `infinity` | `3000` | Overrides how long **Reconn** holds `/api/events` disconnected before resuming; preserved by **Copy link** |

Press **`Alt+P`** (or **`Option+P`** on macOS; matched by physical `KeyP`) or click the bottom-right pill to open the floating switcher drawer.

### Live Triggers in the Switcher Drawer

- **Stream reply**: emits a live `draft` thinking block followed by staggered `delta` tool call, tool result, and final answer frames on the active session.
- **Permission / ACP perm**: pushes an interactive Claude (`allow_once`/`allow_always`/`reject_once`) or ACP permission card onto the active session.
- **Question**: pushes an interactive `AskUserQuestion` card onto the active session.
- **Queue msg**: appends a queued message to `resident.queuedMessages` for testing Steer and Cancel.
- **Quota rotate**: triggers a recent `RotationNotice` and appends an entry to the shared limit log.
- **Voice answer**: how the next `POST /api/voice/transcribe` answers: the synthetic transcript, or one of the device's refusals (`invalid_key`, `missing_key` (the device's 409 `invalid_key`: no key saved), `out_of_credit`, `rate_limited`, `unsupported_audio`, `too_long`, `upstream_rejected`, `upstream_unavailable`, `network`, `voice_base_url_not_public`), each with a status and synthetic provider words.
- **Next write error**: arms a one-shot error (`403 limited_device`, `412 stale`, `503 machine_offline`, `500 internal_error`) on the next `POST`/`PUT`/`PATCH`/`DELETE` request.
- **Connection**: toggles `Online` / `Offline` (modeled on `web/src/lib/transport/offline.ts`: `fromCopy: true`, `canSend: false`, localized `i18next` `sendBlockReason` / `noCopy` copy, `503 machine_offline` responses with localized `hint`, and `canManage` aligned to `isAdmin` semantics) / `Reconn` (holds the mux socket disconnected for `reconnectHoldMs` — default `3s`, configurable via `?reconnectHoldMs=...` — so the reconnecting banner is visibly rendered before resuming).
- **Viewport**: toggles `Full` / `1440` / `390` framed preview in place without reloading, emulating width-based CSS `@media` breakpoints and `window.matchMedia` queries while keeping live state intact. Note: floating popovers/dialogs can overflow the framed `390px` emulation box (the recording modal opens inside the frame, through `PortalHost` in `web/src/lib/portal-host.ts`); for mobile screenshots, use a real `390×844` browser/Playwright viewport instead of the framed emulation.
- **Desktop update state** (on desktop scenarios): switches `window.__droppenDesktop` between `ready`, `downloading`, `idle`, `checking`, `installing`, `restarting`, `long-notes`, `translocated`, `package`, and `problem-signature`.
- **Cloud controls** (on cloud scenarios): toggles **Hub link** (`Online` / `Offline`), switches between **My devices** (`/devices`) and **Account** (`/account`), and selects injected pairing errors (`429 too_many_pairings`, `403 pairing_window_closed`, `404 expired` on message routes, `429 pairing_full` on `POST /v1/pairings/{id}/messages`, `429 rate`, network offline, `503 unavailable`) on pairing scenarios. Note on `429 pairing_full`: matching the real hub, `pairing_full` only triggers on `POST /v1/pairings/{id}/messages` once a peer device joins the exchange, so selecting `full` on the solo pairing screen without a peer keeps the screen waiting (use `too_many_pairings`, `pairing_window_closed`, `expired`, `rate`, `offline`, or `unavailable` to trigger an immediate solo-screen error). Note on opening hosts: because cloud preview deliberately omits real Noise XX handshakes and remote relay dials, clicking **open →** on an online host renders its pre-seeded cached copy while the top-bar channel indicator periodically retries connecting through relays/hub before falling back to the copy; use the local scenarios above for interactive live session and terminal editing.
- **Mock diagnostics & fail-closed network guard**: preview wraps `fetch`, `WebSocket`, `EventSource`, `XMLHttpRequest`, and `navigator.sendBeacon` fail-closed against external origins. Any unregistered REST route (`404 mock_not_found`, distinct from intentional `404` responses returned by registered handlers), unsupported mock socket (e.g. `/api/agg/ws` in a scenario without other computers), unrecognized mux client frame, or blocked external request calls `console.error`, exposes `data-preview-diagnostics` on `<html>`, renders an always-visible alert badge even when `chrome=0`, surfaces in the `PreviewBar` diagnostics drawer, and causes `pnpm preview:shots` to exit non-zero naming the diagnostic.
- **Join codes** (`web/fixtures/join-codes.ts`): the mock hub makes and takes the QR codes a phone joins by, by the hub's rules. Two pages on one hub (`e2e/preview-tests/two-devices.ts`) go the whole way; `window.__previewJoinCodes` makes a code run out or switches them off, and `window.__previewJoinCodesOff`, set before the page loads, has them off from the start, for specs.
- **Synthetic microphone** (`web/preview/fake-microphone.ts`): voice input records from a generated voice-like tone (syllables of varying loudness in phrases of about two seconds, so the recording modal's waveform moves as it would for speech), handed over in real time as the audio worklet would; the composer resamples it, encodes the WAV and sends it to the mock transcription route (`web/fixtures/voice.ts`) as it would a recording. A voice scenario can have the browser refuse it, or be a page that cannot record. No real microphone is asked for. `<html data-preview-microphone="open|closed">` says whether it is live, `window.__previewVoiceUploads` counts the recordings the mock route received, and `window.__previewVoiceAborted` those whose request was aborted before it answered, for specs.
- **Voice scenarios drive themselves**: a scenario whose meta has `voice.drive` presses the microphone button once the provider list is in, which opens the recording modal (and for a recording, presses the modal's stop after the tone has played; `listen` keeps recording for about 3.5 s, long enough to fill the waveform), marking `<html data-preview-busy>` until the state is reached; `pnpm preview:shots` waits for the marker to clear.
- **Reset state / Copy link**: restores fresh scenario state or copies a shareable deep link.
- **Actions on load**: a scenario whose meta names `openOnLoad` (a CSS selector) has the preview click it once when it appears after each mount (`settings-voice-edit` opens the provider form this way), so `pnpm preview:shots` captures the dialog with no production deep link and no click of its own.

## Built-in Scenarios

| Scenario ID | Group | Default route | What it covers |
|---|---|---|---|
| `workspace-default` | Sessions | `/sessions/claude/sess-checkout-retry` | Multi-project sessions across Claude Code, Codex, ACP, and an external read-only session |
| `session-streaming` | Sessions | `/sessions/claude/sess-streaming-live` | Live `draft` thinking tokens, KaTeX math, Mermaid diagram, code diff, wide table, inline PNG lightbox, and file chip |
| `session-tools` | Sessions | `/sessions/claude/sess-tool-matrix` | Collapsed `StepGroup`, Claude/MCP/Codex/ACP tools, succeeded/failed/rejected/running/background states, `structuredPatch`, and 35-line collapsible output |
| `session-turn-running` | Sessions | `/sessions/acp/sess-turn-running` | Earlier interrupted turn with an orphaned tool call beside a currently running tool call in the active turn |
| `session-thinking-tail` | Sessions | `/sessions/acp/sess-thinking-tail` | Working ACP session ending on a thinking row with in-progress dot and highlight |
| `session-prose-after-running` | Sessions | `/sessions/acp/sess-prose-after-running` | Collapsed `StepGroup` holding unfinished calls followed by assistant prose (`N running` count remains visible) |
| `session-capsule-mixed` | Sessions | `/sessions/acp/sess-capsule-mixed` | Collapsed `StepGroup` with failed, rejected, and running counts together beside a live running tool row (includes completed sibling `/sessions/acp/sess-steps-completed`) |
| `session-steps-only-bubble` | Sessions | `/sessions/acp/sess-steps-only-running` | Bubble layout with running and completed steps-only agent turns beside a long-prose reference turn (includes `/sessions/acp/sess-steps-only-completed` and `/screens/scr-steps-split`) |
| `session-background` | Sessions | `/sessions` | Fold and expand `shop-api` to compare counts for working and background sessions. Rows show background tasks alone and alongside work, a queue, a question, and unread messages. |
| `session-approvals` | Sessions | `/sessions/claude/sess-approvals-live` | Pending Claude + ACP permission cards, single/multi-select `AskUserQuestion`, server queue (steer/cancel), Turbo, model fallback, rotation, and session notices |
| `session-cross-agent` | Sessions | `/sessions/claude/sess-coordinator` | Cross-session messages, Droppen `turn_end`/`waiting` status receipts, and navigable Claude `agent` + Codex `thread` subagents |
| `session-long-history` | Sessions | `/sessions/claude/sess-long-history` | 840 items with bidirectional pagination, `CompactDivider`, `CommandChip`, search jump (`needle-canary-42`), and interrupted turn |
| `session-many-inputs` | Sessions | `/sessions/claude/sess-many-inputs` | 1,100 answered prompts: the input rail's count of earlier inputs passes a thousand and reads `+1K`; the same session in the left pane of a split screen at `/screens/scr-shard-sweep-split` |
| `session-errors` | Sessions | `/sessions/claude/sess-cli-error` | CLI error banner & failed tool, plus sidebar sessions for `<SessionOpening>` progress (`sess-opening`), offline copy (`sess-offline-copy`), and missing copy (`sess-no-copy`) |
| `session-auto-mode` | Sessions | `/sessions/claude/sess-gateway-changelog` | The line over the composer after a turn auto mode could not check: the reason, the mode to choose, and the way to the scheduled task that started the session |
| `session-new` | Sessions | `/sessions/new` | New session composer with synthetic directories, models, efforts, permissions, and accounts |
| `voice-idle` | Sessions | `/sessions/claude/sess-checkout-retry` | The composer's microphone button at rest beside send, with a default speech-to-text provider |
| `voice-recording` | Sessions | `/sessions/claude/sess-checkout-retry` | The recording modal over the synthetic microphone: live waveform, running time against the 2:00 limit, cancel beside the large stop button, and × |
| `voice-transcribing` | Sessions | `/sessions/claude/sess-checkout-retry` | A recording sent and held open by the mock route: the modal's spinner, and cancel or × to throw it away |
| `voice-error` | Sessions | `/sessions/claude/sess-checkout-retry` | Transcription refused with `invalid_key`, in the modal: the reason, the provider's redacted words, the way to Settings › Voice input, "close" and "record again" |
| `voice-error-no-key` | Sessions | `/sessions/claude/sess-checkout-retry` | The device's 409 `invalid_key` (no API key saved, nothing sent), worded apart from the provider refusing a key |
| `voice-error-credit` | Sessions | `/sessions/claude/sess-checkout-retry` | Transcription refused with `out_of_credit` |
| `voice-error-network` | Sessions | `/sessions/claude/sess-checkout-retry` | Transcription refused with `network` (provider unreachable from the device) |
| `voice-too-short` | Sessions | `/sessions/claude/sess-checkout-retry` | A recording under half a second, refused in the browser with nothing sent |
| `voice-mic-denied` | Sessions | `/sessions/claude/sess-checkout-retry` | The browser refused the microphone: how to allow it, in the modal, with "try again"; the button struck through |
| `voice-recorder-unloaded` | Sessions | `/sessions/claude/sess-checkout-retry` | The recorder's own file could not be fetched (a device restarting, the connection gone): said as that in the modal, not as the microphone |
| `voice-insecure` | Sessions | `/sessions/claude/sess-checkout-retry` | A plain http page that cannot record: the button greyed, with the reason |
| `voice-no-provider` | Sessions | `/sessions/claude/sess-checkout-retry` | No speech-to-text provider configured: the composer omits the microphone button |
| `voice-split` | Sessions | `/screens/scr-voice-split` | Two sessions side by side on a screen, each composer with its own microphone button; transcription held 2.5 s |
| `voice-unreachable` | Sessions | `/sessions/claude/sess-checkout-retry` | The provider list answers 503 with nothing cached: the composer omits the microphone button |
| `voice-reloaded` | Sessions | `/sessions/claude/sess-checkout-retry` | The page was reloaded while a transcription was under way: the line at the top of the composer says it was lost |
| `instant-chat` | Chat & Workspace | `/chat/api/chat-api-release` | Multi-turn API chat with live `text/event-stream` SSE replies and new-chat creation |
| `workspace-split` | Chat & Workspace | `/screens/scr-dev-workspace` | 3-pane split screen (session + interactive `MockTerminalSocket` + files with PNG preview) plus `/terminals`, `/files`, and 7/30/90d `/stats` |
| `list-showcase` | Settings & Accounts | `/settings` | Standalone List examples. Expand rows, toggle switches, run a simulated check or use the menu. Reset restores both densities and the empty, loading and error examples. |
| `settings-general` | Settings & Accounts | `/settings` | General preferences, archive retention, Bark notifications, server info, plus populated Access, Plugins, and Scheduled tasks tabs |
| `settings-accounts` | Settings & Accounts | `/settings?section=accounts` | All 5 Claude `autoCompactWindow` visual states (default, set, capped, env-override, stale-saved), Codex env, ACP ready/missing/unchecked, and shared limit log |
| `accounts-quota-alerts` | Settings & Accounts | `/settings?section=accounts` | 5h+weekly, weekly-only, no-data, 3d stale probe, expired `/usage`, 7d stale local login, rest chips (`weekly`/`session`/`auth`), and signed-out local login alert |
| `accounts-empty` | Settings & Accounts | `/settings?section=accounts` | Zero configured Claude/Codex accounts and empty ACP presets |
| `settings-mcp-empty` | Settings & Accounts | `/settings?section=mcp` | No configured servers. Import candidates are available. |
| `settings-mcp` | Settings & Accounts | `/settings?section=mcp` | Ready, failed and disabled servers, hidden arguments and an import conflict. |
| `settings-mcp-checking` | Settings & Accounts | `/settings?section=mcp` | The first connection test stays pending for ten seconds. |
| `settings-mcp-error` | Settings & Accounts | `/settings?section=mcp` | One enabled and one disabled server failed. Expand to request diagnostics. |
| `settings-mcp-long` | Settings & Accounts | `/settings?section=mcp` | Long names, targets, keys and tool names with the first row expanded. |
| `settings-voice` | Settings & Accounts | `/settings?section=voice` | Voice input's four synthetic speech-to-text providers: OpenAI as the default, Gemini missing its API key, a custom OpenAI-compatible base URL (`stt.example.com`) with a language hint, and Fish Audio; add, edit, make default and delete work against the in-memory mock (`web/fixtures/voice.ts`), which never calls a provider and never returns a key |
| `settings-voice-edit` | Settings & Accounts | `/settings?section=voice` | The same providers with the edit form open on the custom provider (base URL, write-only key shown as saved, model, language hint), opened on load by the scenario's `openOnLoad` click |
| `settings-voice-full` | Settings & Accounts | `/settings?section=voice` | Sixteen synthetic providers, the most an instance keeps (the four above and twelve `stt-N.example.com` addresses): the add button is off and says the limit is reached |
| `settings-access` | Settings & Accounts | `/settings?section=access` | Password auth, active sessions revocation, linked cloud status, remote access toggles, and aggregator controls |
| `settings-schedules` | Settings & Accounts | `/settings?section=scheduled%20tasks` | A task in every state and a run of every kind: sessions started, messages sent, a target that is gone, one this page cannot read and one the device cannot, two waiting for approval, the finished ones folded away |
| `settings-schedules-empty` | Settings & Accounts | `/settings?section=scheduled%20tasks` | No scheduled tasks yet |
| `settings-schedules-old-device` | Settings & Accounts | `/settings?section=scheduled%20tasks` | A device from before run records: the list and form it always had |
| `settings-schedules-error` | Settings & Accounts | `/settings?section=scheduled%20tasks` | The device fails to give its scheduled tasks: the reason and a retry |
| `settings-schedules-many` | Settings & Accounts | `/settings?section=scheduled%20tasks` | More than fifty tasks on one device |
| `desktop-updates` | Settings & Accounts | `/updates` | Synthetic `window.__droppenDesktop` bridge on `/updates` (ready/downloading/place/problem) and `/settings?section=desktop%20app` |
| `alerts-local` | Alerts & States | `/sessions` | `VersionBanner` version drift, archive retention (`7d`), and missing/outdated CLI tool alerts (`SetupBars` + `/welcome`) |
| `empty-fresh` | Alerts & States | `/sessions` | First-run workspace with zero sessions, folders, chats, terminals, plugins, or scheduled tasks |
| `error-offline` | Alerts & States | `/sessions/claude/sess-offline-copy` | Offline read-only copy state where write requests fail with `503 machine_offline` |
| `error-boundary` | Alerts & States | `/sessions` | Triggers `AppErrorBoundary` crash recovery UI while keeping `<PreviewBar />` alive outside the boundary |
| `cloud-devices` | Cloud & Devices | `/devices` | Multi-device `/devices` list (`Studio Mac` & `Linux Workstation` online, `Office Mini` offline) with `hostname`, `os`, `agentVersion`, relays, and unread counts |
| `cloud-empty-devices` | Cloud & Devices | `/devices` | Cloud account with zero enrolled AI hosts and onboarding guidance |
| `cloud-outdated` | Cloud & Devices | `/devices` | Pre-v3 account (`chain_v3.in_use: false`, `mode: "write"`, `writable: false`) blocked on outdated `0.1.94` host (`reads_v3: false`, `relays: false`) showing the chain v2 upgrade notice and update prompt beside current `Studio Mac` |
| `cloud-security-alerts` | Cloud & Devices | `/devices` | Unverified email, plan downgrade grace, passkey/password sign-in changes, unjoined password device, pending recovery join, peer device changes, key rotation due, and missing user key |
| `cloud-account` | Cloud & Devices | `/account` | Cloud account settings: email, password, passkeys, recovery words, plan/billing, and recent sign-in changes |
| `cloud-pairing` | Cloud & Devices | `/devices` | Unjoined browser device pairing screen: live QR offer, 8-digit pairing code tab, and recovery tab |
| `cloud-pairing-failed` | Cloud & Devices | `/devices` | Code pairing screen hitting `429 too_many_pairings` error with restart & QR fallback actions |
| `cloud-hub-offline` | Cloud & Devices | `/sessions/claude/sess-cloud-rate-limit` | Hub unreachable after hydration: `CloudBar` reconnecting indicator, `OfflineNotice`, and read-only cached transcript |
| `cloud-passkey-only` | Cloud & Devices | `/devices` | An account that signs in with a passkey alone: the offer to set a password for the phone, and what adding a browser or phone says then |
| `cloud-link-done` | Cloud & Devices | `/link` | The sign-in window after it added this device, for the same account: the phone is the next step (what it opens in a tab opens in the page here) |
| `cloud-sign-in` | Cloud & Devices | `/signin` | The real `CloudApp` from its sign-in page on, on a device without the account's passkey; every password is refused until one is set at the hub it asks |
| `cloud-email-sign-in` | Cloud & Devices | `/signin` | The same page where the hub sends sign-in links, for an account whose one password is forgotten. No mail is sent: a link's token says what becomes of it, on `/signin#t=v1.preview-<what>.1.sample` — `ok`, `another` (someone else's account), `added` (its one browser was added already), `rate`, `human`, anything else: does not work |
| `cloud-email-sign-in-used` | Cloud & Devices | `/devices` | A device of that account hears that a link sent by e-mail signed someone in |
| `tour-app` | Product Tour | `/sessions/claude/tour-rate-limit` | The Mac app signed in to an account with two more computers, all their sessions in one list through the mock gateway (`web/fixtures/mock-gateway.ts`); also `/screens/tour-screen` and `/terminals?id=tour-term-shop-api` |
| `tour-devices` | Product Tour | `/devices` | The same account's devices page in a desktop browser |
| `tour-phone` | Product Tour | `/devices` | The same account on a phone; opening the MacBook Pro goes live over a relay |
| `tour-pair` | Product Tour | `/devices` | A phone showing the QR code that lets it in to the account |

The `tour-*` scenarios are the pictures on the website, in the READMEs and in the social card: [`web/fixtures/tour/README.md`](../fixtures/tour/README.md).

## PR Screenshot Recipe

Use `pnpm preview:shots` (run in CI or an isolated Playwright environment — outputs PNGs outside the repo tree and rejects `--out` paths inside the repo). It serves `web/dist-preview` under strict preview CSP and captures real `1440×1000` desktop and `390×844` mobile viewports (never framed CSS emulation) in both `light` and `dark` themes with `?chrome=0`:

```sh
# Full-scenario mounted-app smoke test after changing mocks or adding routes:
pnpm preview:shots --viewport desktop --theme light

# Capture the default 2×2 matrix (desktop/mobile × light/dark) for specific scenarios:
pnpm preview:shots --scenario session-tools,accounts-quota-alerts --out /tmp/pr-shots

# Capture all cloud scenarios:
pnpm preview:shots --group cloud --out /tmp/cloud-shots

# Single theme or viewport, reusing an existing build:
pnpm preview:shots --scenario cloud-devices --theme dark --viewport mobile --skip-build --out /tmp/single-shot
```

For manual inspection during development, start `pnpm dev:preview` and open URLs such as `http://127.0.0.1:5181/?scenario=cloud-devices&theme=light&lang=en&chrome=0`.

For UI PRs, capture identical scenario/route/theme/viewport pairs before and after your change, push the PNGs to a dedicated `assets/<topic>` branch, and embed SHA-pinned raw GitHub URLs in the PR's **Before / after** section (see [`docs/ui-spec.md`](../../docs/ui-spec.md) §6–§7 and `.claude/skills/ui-consistency/SKILL.md`).

## Known Differences from Production

### Vite build plugins (`vite.preview.config.ts` vs `vite.config.ts`)
- **Shared with production**: `react()`, `tailwindcss()`, `phosphorTrim()` (audits disallowed Phosphor icon weights and trims unused outlines), and `katexWoff2Only()` (drops unused `.woff`/`.ttf` KaTeX fonts).
- **Intentionally omitted in preview**: `guardBootChunks`, `localBoot`, `viewPrefetch`, `precacheBootSet` (preview never registers or fills `sw.js`), `pluginShared` / `pluginFrame` (external runtime plugin import maps only run in production builds), `thirdPartyNotices`, `cloudBuild`, and `devTools`. Always run `pnpm --filter @droppen/web build` to verify production chunk budgets, boot-set guards, and service-worker integrity.

### Mock transport, cloud hub mock & WebSocket / SSE protocol (`web/fixtures/`)
- All local REST routes run in memory via `createTypedRouter<paths>()` (`@/api/schema`), and all cloud Hub REST routes run in memory via `createTypedRouter<hubPaths>()` (`@/api/hub-schema`); any unintercepted `/api/*` request reaching Vite dev returns `404` JSON, and the preview fetch guard fails closed (`503 preview_network_blocked`) on any external/production origin.
- Cloud scenarios use a lightweight in-memory Hub mock (`web/fixtures/mock-hub.ts`) plus pre-seeded `MachineMirror` copies (`web/fixtures/mock-cloud.ts`): real `CloudAccount`, `HubLink`, `RelayPool`, and `HubShell` run end-to-end without real Noise XX tunnels, CPace handshakes, or remote relays.
- **Unknown socket / frame handling**: `MockTransport.openSocket()` returns a non-throwing `UnsupportedMockSocket` (closes asynchronously with code `4404`) and `MockMuxSocket.send()` ignores unrecognized client frames while recording structured diagnostics displayed in `PreviewBar`, preventing white-screen crashes on unexpected endpoints or frames.
- `POST /api/api-chats/{id}/message` (not in OpenAPI `schema.d.ts`) is handled explicitly in `transport.fetch` using typed `ApiChatStreamEvent` SSE frames matching `api-chat-view.tsx`.
- `MockMuxSocket` negotiates `hello` with `compress: null` (raw deflate binary frames are not exercised in preview), does not enforce the server's `MAX_SUBSCRIPTIONS` (`limit`) fallback, and emits `draft` frames with monotonic `turn` and `v` counters matching `stream-draft.ts`.
- Real consumer compatibility (`FeedHub` + `SessionFeedPool`, asserting zero `resync` fallbacks across live deltas, triggers, progress frames, and `fromCopy`) is verified by the contract tests in `web/test/preview-mock-transport.test.ts`.

### Storage isolation boundaries (`web/preview/storage-isolation.ts`)
- Before any `@/` app module loads, preview replaces `localStorage` and `sessionStorage` with in-memory maps and shadows `indexedDB` with `undefined`, or on `cloud-sign-in` and `cloud-email-sign-in`, whose page checks for one, with a factory that opens nothing (failing closed with a visible error if any property cannot be replaced).
- **Not isolated on the same origin**: Service Workers, `CacheStorage`, and cookies. Keep preview on its own dedicated origin (default port `5181`, separate from `5180` and `8700`) so a production Service Worker cannot intercept navigation or share cookies/caches.
