# Synthetic Fixtures & Typed Mock Kernel (`web/fixtures/`)

Single source of synthetic data and in-memory transport mocks used by the standalone frontend preview (`web/preview/`), visual audit fixtures (`web/ui-audit/`), and unit tests (`web/test/`).

## Rules

1. **Production isolation**: Nothing under `web/src/` (TS/JS/JSX/MTS/CTS/CJS/MJS or CSS) may reference `web/fixtures/` or `web/preview/` via relative imports, `@/` alias traversal, Vite root-absolute paths, `import.meta.glob`, `new URL(..., import.meta.url)`, Web Workers, or CSS `@import`/`@source`/`url()`. Enforced statically across source files by `pnpm check:preview` (`scripts/check-preview-boundary.mjs`), at production build time across the main bundle, worker sub-builds, watched files, emitted asset origins, CSS `@import`/`url()`, and `new URL(..., import.meta.url)` by `guardPreviewIsolation()` in `web/vite.config.ts`, and excluded from production Tailwind scanning via `@source not "../fixtures"` in `web/src/index.css`.
2. **Schema & protocol coupling**:
   - Every mock REST route (including `onRaw` binary downloads and multipart `POST /api/uploads`) is registered on `createTypedRouter<paths>()` in `typed-router.ts`, locking route paths, HTTP methods, path params, query params, JSON request bodies, and JSON response payloads directly to `web/src/api/schema.d.ts` (typechecked in a single `web/tsconfig.json` pass during `pnpm typecheck`).
   - WebSocket `/api/events?v=2` frames use the shared discriminated unions exported from `web/src/app/global-feed.tsx` and `web/src/features/sessions/session-feed-state.ts`, and are verified end-to-end against the real `FeedHub` and `SessionFeedPool` consumers in `web/test/preview-mock-transport.test.ts`.
3. **No type escape hatches**: Do not use `as any`, `as unknown as`, `@ts-ignore`, or `@ts-nocheck` under `web/fixtures/`. Use explicit return types or `satisfies components["schemas"]["..."]` so backend contract changes surface immediately during `pnpm typecheck`.
4. **100% synthetic, open-source-safe data**:
   - Hosts: `studio-mac`, `workstation-linux`, `mini-office`
   - Emails & accounts: `*.example.test` or `*.example.com` only (e.g. `alex@example.test`, `team@example.test`)
   - Paths & projects: fictional home `/Users/alex` and projects `~/code/shop-api`, `~/code/web-app`, `~/code/docs-site`
   - The product tour (`tour/`) has its own, since its pictures are public: the user `dev` (`dev@example.com`), the hosts `macbook`, `server` and `mini`, and projects under `/Users/dev/code`
   - Never copy real user accounts, real emails, real machine hostnames, real local paths, real session transcripts, or internal issue/infrastructure identifiers into fixtures.
