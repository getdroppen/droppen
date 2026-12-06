# Standalone Frontend Preview (`web/preview/`)

Run the real Droppen web app against strongly typed, 100% synthetic in-memory mock data (`web/fixtures/`) with zero backend process, zero real accounts, and zero impact on the production `web/dist` bundle.

## Commands

| Command | Purpose |
|---|---|
| `pnpm dev:preview` | Start the standalone Vite dev server on `http://localhost:5181` (override with `DROPPEN_PREVIEW_PORT`) |
| `pnpm build:preview` | Build the static preview bundle into `web/dist-preview/` |
| `pnpm check:preview` | Run static isolation, strict-typing, and synthetic-email checks (`scripts/check-preview-boundary.mjs`) |
| `pnpm typecheck` | Typecheck `web/src`, `web/fixtures`, and `web/preview` in one pass (`web/tsconfig.json`) against OpenAPI `schema.d.ts` |
| `pnpm lint:web` | Lint `web/src`, `web/fixtures`, and `web/preview` with Biome |
| `pnpm --filter @droppen/web exec tsx --test test/preview-*.test.ts` | Run the preview boundary, router, mock-transport/FeedHub contract, and scenario unit tests |

## URL Parameters

| Parameter | Values | Default | Effect |
|---|---|---|---|
| `scenario` | Any scenario ID from the table below (21 built-in scenarios) | `workspace-default` | Loads the named synthetic dataset and navigates to its default route |
| `route` | Any same-origin relative path (e.g. `/sessions/codex/sess-search-index`, `/files?path=/Users/alex/code/shop-api`) | Scenario default | Overrides the initial app route (protocol-relative `//` and external URLs are rejected) |
| `theme` | `light` \| `dark` | Stored / system | Applies the color theme before mount |
| `lang` | `en` \| `zh-CN` \| `zh-TW` \| `ja` | Stored / browser | Applies the UI language before mount |
| `viewport` | `full` \| `desktop` \| `mobile` | `full` | Frames the preview in a `1440×1000` or `390×844` stage without losing live state |
| `chrome` | `1` \| `0` (`false`) | `1` | Set `chrome=0` to hide the floating preview switcher bar for clean screenshots |

Press **`Alt+P`** (or **`Option+P`** on macOS; matched by physical `KeyP`) or click the bottom-right pill to open the floating switcher drawer.

### Live Triggers in the Switcher Drawer

- **Stream reply**: emits a live `draft` thinking block followed by staggered `delta` tool call, tool result, and final answer frames on the active session.
- **Permission / ACP perm**: pushes an interactive Claude (`allow_once`/`allow_always`/`reject_once`) or ACP permission card onto the active session.
- **Question**: pushes an interactive `AskUserQuestion` card onto the active session.
- **Queue msg**: appends a queued message to `resident.queuedMessages` for testing Steer and Cancel.
- **Quota rotate**: triggers a recent `RotationNotice` and appends an entry to the shared limit log.
- **Next write error**: arms a one-shot error (`403 limited_device`, `412 stale`, `503 machine_offline`, `500 internal_error`) on the next `POST`/`PUT`/`PATCH`/`DELETE` request.
- **Connection**: toggles `Online` / `Offline` (modeled on `web/src/lib/transport/offline.ts`: `fromCopy: true`, `canSend: false`, `sendBlockReason`, and `503 machine_offline` responses with `hint`) / `Reconn` (holds the mux socket disconnected for a configurable duration — default `3s` — so the reconnecting banner is visibly rendered before resuming).
- **Viewport**: toggles `Full` / `1440` / `390` framed preview in place without reloading, emulating width-based CSS `@media` breakpoints and `window.matchMedia` queries while keeping live state intact. Note: floating popovers/dialogs can overflow the framed `390px` emulation box; for mobile screenshots, use a real `390×844` browser/Playwright viewport instead of the framed emulation.
- **Desktop update state** (on desktop scenarios): switches `window.__droppenDesktop` between `ready`, `downloading`, `idle`, `translocated`, `package`, and `problem-signature`.
- **Reset state / Copy link**: restores fresh scenario state or copies a shareable deep link.

## Built-in Scenarios

| Scenario ID | Group | Default route | What it covers |
|---|---|---|---|
| `workspace-default` | Sessions | `/sessions/claude/sess-checkout-retry` | Multi-project sessions across Claude Code, Codex, ACP, and an external read-only session |
| `session-streaming` | Sessions | `/sessions/claude/sess-streaming-live` | Live `draft` thinking tokens, KaTeX math, Mermaid diagram, code diff, wide table, inline PNG lightbox, and file chip |
| `session-tools` | Sessions | `/sessions/claude/sess-tool-matrix` | Collapsed `StepGroup`, Claude/MCP/Codex/ACP tools, succeeded/failed/rejected/running/background states, `structuredPatch`, and 35-line collapsible output |
| `session-approvals` | Sessions | `/sessions/claude/sess-approvals-live` | Pending Claude + ACP permission cards, single/multi-select `AskUserQuestion`, server queue (steer/cancel), Turbo, model fallback, rotation, and session notices |
| `session-cross-agent` | Sessions | `/sessions/claude/sess-coordinator` | Cross-session messages, Droppen `turn_end`/`waiting` status receipts, and navigable Claude `agent` + Codex `thread` subagents |
| `session-long-history` | Sessions | `/sessions/claude/sess-long-history` | 840 items with bidirectional pagination, `CompactDivider`, `CommandChip`, search jump (`needle-canary-42`), and interrupted turn |
| `session-errors` | Sessions | `/sessions/claude/sess-cli-error` | CLI error banner & failed tool, plus sidebar sessions for `<SessionOpening>` progress (`sess-opening`), offline copy (`sess-offline-copy`), and missing copy (`sess-no-copy`) |
| `session-new` | Sessions | `/sessions/new` | New session composer with synthetic directories, models, efforts, permissions, and accounts |
| `instant-chat` | Chat & Workspace | `/chat/api/chat-api-release` | Multi-turn API chat with live `text/event-stream` SSE replies and new-chat creation |
| `workspace-split` | Chat & Workspace | `/screens/scr-dev-workspace` | 3-pane split screen (session + interactive `MockTerminalSocket` + files with PNG preview) plus `/terminals`, `/files`, and 7/30/90d `/stats` |
| `settings-general` | Settings & Accounts | `/settings` | General preferences, archive retention, Bark notifications, server info, plus populated Access, Plugins, and Scheduled tasks tabs |
| `settings-accounts` | Settings & Accounts | `/settings?section=accounts` | All 5 Claude `autoCompactWindow` visual states (default, set, capped, env-override, stale-saved), Codex env, ACP ready/missing/unchecked, and shared limit log |
| `accounts-quota-alerts` | Settings & Accounts | `/settings?section=accounts` | 5h+weekly, weekly-only, no-data, 3d stale probe, expired `/usage`, 7d stale local login, rest chips (`weekly`/`session`/`auth`), and signed-out local login alert |
| `accounts-empty` | Settings & Accounts | `/settings?section=accounts` | Zero configured Claude/Codex accounts and empty ACP presets |
| `settings-access` | Settings & Accounts | `/settings?section=access` | Password auth, active sessions revocation, linked cloud status, remote access toggles, and aggregator controls |
| `settings-schedules` | Settings & Accounts | `/settings?section=scheduled%20tasks` | Cron scheduled tasks across `ok`, `skippedBusy`, `failed`, and paused states with full create/edit/delete |
| `desktop-updates` | Settings & Accounts | `/updates` | Synthetic `window.__droppenDesktop` bridge on `/updates` (ready/downloading/place/problem) and `/settings?section=desktop%20app` |
| `alerts-local` | Alerts & States | `/sessions` | `VersionBanner` version drift, archive retention (`7d`), and missing/outdated CLI tool alerts (`SetupBars` + `/welcome`) |
| `empty-fresh` | Alerts & States | `/sessions` | First-run workspace with zero sessions, folders, chats, terminals, plugins, or scheduled tasks |
| `error-offline` | Alerts & States | `/sessions/claude/sess-offline-copy` | Offline read-only copy state where write requests fail with `503 machine_offline` |
| `error-boundary` | Alerts & States | `/sessions` | Triggers `AppErrorBoundary` crash recovery UI while keeping `<PreviewBar />` alive outside the boundary |

## PR Screenshot Recipe

Use `?chrome=0` so the floating preview bar is omitted, and capture desktop (`1440×1000`) and mobile (`390×844`) using real browser/Playwright viewports (do not rely on the framed `390` emulation for mobile screenshots) in both `light` and `dark` themes:

```sh
# 1. Start the preview server
pnpm dev:preview

# 2. Target URLs (pass ?chrome=0 for clean captures)
# Desktop 1440x1000 & Mobile 390x844, light and dark:
#   http://127.0.0.1:5181/?scenario=session-tools&theme=light&lang=en&chrome=0
#   http://127.0.0.1:5181/?scenario=session-tools&theme=dark&lang=en&chrome=0
#   http://127.0.0.1:5181/?scenario=accounts-quota-alerts&theme=light&lang=en&chrome=0
#   http://127.0.0.1:5181/?scenario=accounts-quota-alerts&theme=dark&lang=en&chrome=0
```

For UI PRs, capture identical scenario/route/theme/viewport pairs before and after your change, push the PNGs to a dedicated `assets/<topic>` branch, and embed SHA-pinned raw GitHub URLs in the PR's **Before / after** section (see [`docs/ui-spec.md`](../../docs/ui-spec.md) §6–§7 and `.claude/skills/ui-consistency/SKILL.md`).

## Known Differences from Production

### Vite build plugins (`vite.preview.config.ts` vs `vite.config.ts`)
- **Shared with production**: `react()`, `tailwindcss()`, `phosphorTrim()` (audits disallowed Phosphor icon weights and trims unused outlines), and `katexWoff2Only()` (drops unused `.woff`/`.ttf` KaTeX fonts).
- **Intentionally omitted in preview**: `guardBootChunks`, `localBoot`, `viewPrefetch`, `precacheBootSet` (preview never registers or fills `sw.js`), `pluginShared` / `pluginFrame` (external runtime plugin import maps only run in production builds), `thirdPartyNotices`, `cloudBuild`, and `devTools`. Always run `pnpm --filter @droppen/web build` to verify production chunk budgets, boot-set guards, and service-worker integrity.

### Mock transport & WebSocket / SSE protocol (`web/fixtures/mock-transport.ts`)
- All REST routes run in memory via `createTypedRouter<paths>()` (any unintercepted `/api/*` HTTP request reaching Vite dev returns `404` JSON instead of HTML; unknown WebSocket URLs throw loudly until cloud gateway sockets are added in PR 3).
- `POST /api/api-chats/{id}/message` (not in OpenAPI `schema.d.ts`) is handled explicitly in `transport.fetch` using typed `ApiChatStreamEvent` SSE frames matching `api-chat-view.tsx`.
- `MockMuxSocket` negotiates `hello` with `compress: null` (raw deflate binary frames are not exercised in preview), does not enforce the server's `MAX_SUBSCRIPTIONS` (`limit`) fallback, and emits `draft` frames with monotonic `turn` and `v` counters matching `stream-draft.ts`.
- Real consumer compatibility (`FeedHub` + `SessionFeedPool`, asserting zero `resync` fallbacks across live deltas, triggers, progress frames, and `fromCopy`) is verified by the contract tests in `web/test/preview-mock-transport.test.ts`.

### Storage isolation boundaries (`web/preview/storage-isolation.ts`)
- Before any `@/` app module loads, preview replaces `localStorage` and `sessionStorage` with in-memory maps and shadows `indexedDB` with `undefined` (failing closed with a visible error if any property cannot be replaced).
- **Not isolated on the same origin**: Service Workers, `CacheStorage`, and cookies. Keep preview on its own dedicated origin (default port `5181`, separate from `5180` and `8700`) so a production Service Worker cannot intercept navigation or share cookies/caches.
