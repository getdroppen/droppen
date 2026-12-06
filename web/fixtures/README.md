# Synthetic Fixtures & Typed Mock Kernel (`web/fixtures/`)

Single source of synthetic data and in-memory transport mocks used by the standalone frontend preview (`web/preview/`), unit tests (`web/test/`), and future visual audit fixtures.

## Rules

1. **Production isolation**: Nothing under `web/src/` may import from `web/fixtures/` or `web/preview/`. Enforced in CI by `pnpm check:preview` (`scripts/check-preview-boundary.mjs`) and excluded from production Tailwind scanning via `@source not "../fixtures"` in `web/src/index.css`.
2. **Compile-time schema coupling**: Every mock REST route goes through `createTypedRouter<paths>()` in `typed-router.ts`, locked directly to `web/src/api/schema.d.ts` (and `hub-schema.d.ts` for cloud routes). WebSocket frames use the shared discriminated unions exported from `web/src/app/global-feed.tsx` and `web/src/features/sessions/session-feed-state.ts`. Typechecked by `web/tsconfig.preview.json` as part of `pnpm typecheck`.
3. **No type escape hatches**: Do not use `as any`, `as unknown as`, `@ts-ignore`, or `@ts-nocheck` under `web/fixtures/`. Use explicit return types or `satisfies components["schemas"]["..."]` so backend contract changes surface immediately during `pnpm typecheck`.
4. **100% synthetic, open-source-safe data**:
   - Hosts: `studio-mac`, `workstation-linux`, `mini-office`
   - Emails & accounts: `*.example.test` or `*.example.com` only (e.g. `alex@example.test`, `team@example.test`)
   - Paths & projects: fictional home `/Users/alex` and projects `~/code/shop-api`, `~/code/web-app`, `~/code/docs-site`
   - Never copy real user accounts, real emails, real machine hostnames, real local paths, real session transcripts, or internal issue/infrastructure identifiers into fixtures.
