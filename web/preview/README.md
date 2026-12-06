# Standalone Frontend Preview (`web/preview/`)

Run the real Droppen web app against strongly typed, 100% synthetic in-memory mock data (`web/fixtures/`) with zero backend process, zero real accounts, and zero impact on the production `web/dist` bundle.

## Commands

| Command | Purpose |
|---|---|
| `pnpm dev:preview` | Start the standalone Vite dev server on `http://localhost:5181` (override with `DROPPEN_PREVIEW_PORT`) |
| `pnpm build:preview` | Build the static preview bundle into `web/dist-preview/` |
| `pnpm check:preview` | Run static isolation, strict-typing, and synthetic-email checks (`scripts/check-preview-boundary.mjs`) |
| `pnpm typecheck` | Typecheck `web/src` and `web/fixtures` + `web/preview` (`web/tsconfig.preview.json`) against OpenAPI `schema.d.ts` |
| `pnpm lint:web` | Lint `web/src`, `web/fixtures`, and `web/preview` with Biome |
| `pnpm --filter @droppen/web exec tsx --test test/preview-*.test.ts` | Run the preview boundary, router, mock-transport/FeedHub contract, and scenario unit tests |

## URL Parameters

| Parameter | Values | Default | Effect |
|---|---|---|---|
| `scenario` | `workspace-default` \| `session-new` \| `settings-general` \| `settings-accounts` \| `empty-fresh` | `workspace-default` | Loads the named synthetic dataset and navigates to its default route |
| `route` | Any same-origin relative path (e.g. `/sessions/codex/sess-search-index`, `/files?path=/Users/alex`) | Scenario default | Overrides the initial app route (protocol-relative `//` and external URLs are rejected) |
| `theme` | `light` \| `dark` | Stored / system | Applies the color theme before mount |
| `lang` | `en` \| `zh-CN` \| `zh-TW` \| `ja` | Stored / browser | Applies the UI language before mount |
| `chrome` | `1` \| `0` (`false`) | `1` | Set `chrome=0` to hide the floating preview switcher bar for clean screenshots |

Press **`Alt+P`** (or **`Option+P`** on macOS; matched by physical `KeyP`) or click the bottom-right pill to toggle the floating switcher drawer, switch scenarios/theme/language, reset in-memory mutations, or copy a shareable deep link.

## Built-in Scenarios

| Scenario ID | Group | Default route | What it covers |
|---|---|---|---|
| `workspace-default` | Workspace | `/sessions/claude/sess-checkout-retry` | Multi-project sessions across Claude Code, Codex, and ACP (working, asking, unread, pinned, idle) |
| `session-new` | Workspace | `/sessions/new` | New session composer with synthetic directories, models, efforts, permissions, and accounts |
| `settings-general` | Settings | `/settings?section=general` | General preferences, retention, notifications, and synthetic server details |
| `settings-accounts` | Settings | `/settings?section=accounts` | Claude/Codex accounts, quota gauges, auto-compact windows, and ACP agent cards |
| `empty-fresh` | States | `/sessions` | First-run workspace with zero sessions, zero terminals, and empty recent directories |

## PR Screenshot Recipe

Use `?chrome=0` so the floating preview bar is omitted, and capture desktop (`1440×1000`) and mobile (`390×844`) in both `light` and `dark` themes:

```sh
# 1. Start the preview server
pnpm dev:preview

# 2. Target URLs (pass ?chrome=0 for clean captures)
# Desktop 1440x1000 & Mobile 390x844, light and dark:
#   http://127.0.0.1:5181/?scenario=workspace-default&theme=light&lang=en&chrome=0
#   http://127.0.0.1:5181/?scenario=workspace-default&theme=dark&lang=en&chrome=0
#   http://127.0.0.1:5181/?scenario=settings-accounts&theme=light&lang=en&chrome=0
#   http://127.0.0.1:5181/?scenario=settings-accounts&theme=dark&lang=en&chrome=0
```

For UI PRs, capture identical scenario/route/theme/viewport pairs before and after your change, push the PNGs to a dedicated `assets/<topic>` branch, and embed SHA-pinned raw GitHub URLs in the PR's **Before / after** section (see [`docs/ui-spec.md`](../../docs/ui-spec.md) §6–§7 and `.claude/skills/ui-consistency/SKILL.md`).

## Known Differences from Production

### Vite build plugins (`vite.preview.config.ts` vs `vite.config.ts`)
- **Shared with production**: `react()`, `tailwindcss()`, `phosphorTrim()` (audits disallowed Phosphor icon weights and trims unused outlines), and `katexWoff2Only()` (drops unused `.woff`/`.ttf` KaTeX fonts).
- **Intentionally omitted in preview**: `guardBootChunks`, `localBoot`, `viewPrefetch`, `precacheBootSet` (preview never registers or fills `sw.js`), `pluginShared` / `pluginFrame` (external runtime plugin import maps only run in production builds), `thirdPartyNotices`, `cloudBuild`, and `devTools`. Always run `pnpm --filter @droppen/web build` to verify production chunk budgets, boot-set guards, and service-worker integrity.

### Mock transport & WebSocket protocol (`web/fixtures/mock-transport.ts`)
- All REST routes run in memory via `createTypedRouter<paths>()` (any unintercepted `/api/*` HTTP request reaching Vite dev returns `404` JSON instead of HTML; unknown WebSocket URLs throw loudly).
- `MockMuxSocket` negotiates `hello` with `compress: null` (raw deflate binary frames are not exercised in preview), does not enforce the server's `MAX_SUBSCRIPTIONS` (`limit`) fallback, and emits `draft` frames without `turn`/`v` fields.
- Real consumer compatibility (`FeedHub` + `SessionFeedPool`) is verified by the contract test in `web/test/preview-mock-transport.test.ts`.

### Storage isolation boundaries (`web/preview/storage-isolation.ts`)
- Before any `@/` app module loads, preview replaces `localStorage` and `sessionStorage` with in-memory maps and shadows `indexedDB` with `undefined` (failing closed with a visible error if any property cannot be replaced).
- **Not isolated on the same origin**: Service Workers, `CacheStorage`, and cookies. Keep preview on its own dedicated origin (default port `5181`, separate from `5180` and `8700`) so a production Service Worker cannot intercept navigation or share cookies/caches.
