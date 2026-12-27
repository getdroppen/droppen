# Deploying the static web app (my. / www.)

English | [简体中文](web-deploy.zh-CN.md)

`my.droppen.app` (`app` role) and `www.droppen.app` (`site` role) are two
Cloudflare Workers built from the same repository and the same source.
**Cloudflare Workers Builds** handles building and publishing: every merge to
`main` triggers a build and deploy automatically; it needs no Cloudflare API
token in GitHub Actions.

Both hosts therefore track `main`, not releases. Between releases they usually
run unreleased code; they match a release's web manifest only right after a
release while `main` still equals that release. To verify them at any other
time (build the same `main` commit yourself and compare with
`verify-web.mjs --manifest`), see [`docs/web-integrity.md`](web-integrity.md) §2.

## Configuration of the two Workers

| | `droppen-my` | `droppen-www` |
|---|---|---|
| Git repository | `getdroppen/droppen` | `getdroppen/droppen` |
| Production branch | `main` | `main` |
| Root directory | `/` | `/` |
| Build command | Empty (the deploy script installs and builds) | Same |
| Deploy command | `pnpm deploy:web:my` | `pnpm deploy:web:www` |
| Build variables | `NODE_VERSION=22.23.3` | Same |
| Preview builds | Off | Off |
| Preview command | — | — |
| Build caching | On | On |

The root directory must be the repository root: `web/package.json` depends on
the workspace package `@droppen/plugin-sdk`, which resolves only when
`pnpm install` runs at the root.

## Commands in the repository

In `package.json`:

- `pnpm deploy:web:my` — removes `web/dist`, runs `pnpm install --frozen-lockfile`,
  builds with `DROPPEN_WEB_MODE=cloud DROPPEN_WEB_ROLE=app` and
  `SOURCE_DATE_EPOCH`, and deploys to `droppen-my` with `wrangler@4.171.0`;
- `pnpm deploy:web:www` — same with `DROPPEN_WEB_ROLE=site`, deploying to
  `droppen-www` (this role also renders each public page as its own HTML file;
  see [Pages on www.](#pages-on-www));
- `pnpm build:preview` / `pnpm check:preview:dist` — builds and checks the
  isolated PR preview bundle for the main app (`web/dist-preview`);
- `pnpm build:preview:www` / `pnpm check:preview:www:dist` — builds and checks
  the isolated PR preview bundle for the public website (`web/dist-preview-www`).

Each production deploy command is self-contained, and Workers Builds' Deploy
command runs the matching one. This repository keeps **no production Cloudflare
deploy workflow or production Cloudflare secrets in GitHub Actions**; all PR
previews go to a separate preview account and the `droppen-preview` Worker (see
[PR frontend-only previews (`droppen-preview`)](#pr-frontend-only-previews-droppen-preview)).

## Pages on www.

`www.` is not a single-page app. The `DROPPEN_WEB_ROLE=site` build
(`web/build/site-build.ts`; see [`docs/web-integrity.md`](web-integrity.md) §3,
"Site host pages") serves:

| Path | Response |
|---|---|
| `/`, `/download`, `/pricing`, `/security`, `/privacy`, `/terms`, with or without a query string or trailing slash | `200`, that page's own HTML (`download.html`, etc.) |
| Filenames such as `/download.html` | `307` to `/download` |
| App paths (`/signin`, `/sessions/…`, `/settings/…`, etc. — listed in `APP_PATHS` in `web/build/site-paths.ts`) | `302` to the same path on `my.droppen.app`, keeping the query string |
| `/robots.txt`, `/sitemap.xml`, `/THIRD_PARTY_NOTICES.txt`, `/sw.js`, `/assets/*`, `/.well-known/droppen-hub` | `200`, the file itself |
| Any other path | `404`, `404.html` |

`404.html` relies on `not_found_handling: "404-page"` in
`web/wrangler.www.jsonc`, and redirects come from the `_redirects` file emitted
by the build. Whenever the app gains a top-level route, add it to `APP_PATHS`;
if you miss it, `web/test/site-build.test.ts` fails.

**Rollback.** Revert the merge and merge into `main`, and Workers Builds
rebuilds and deploys as usual; in a hurry, roll back to the previous version
first in Dashboard → Deployments (`not_found_handling` and `_redirects` belong
to the version and roll back with it). Neither path leaves stale cache behind:

- HTML responses carry `Cache-Control: public, max-age=0, must-revalidate`, so
  browsers and Cloudflare revalidate on every visit and the next load after a
  rollback gets the previous HTML;
- `www.` never installs the app's Service Worker — `/sw.js` is the same retiring
  worker before and after a rollback and leaves no cache;
- redirects use `302`, which browsers do not cache;
- `/assets/*` filenames contain content hashes, so the same name always means
  the same bytes. A tab opened before the rollback may ask for `assets/site-*`
  files that no longer exist after it: English pages still read and links still
  work, while lazy scripts such as language switching fail until you reload,
  the same as on any release that replaces scripts.

## Emergency manual deploy (local)

If Cloudflare Workers Builds is down and an urgent deploy is needed, a
maintainer can deploy manually from a clean local `main` checkout (`git status`
clean and `HEAD` equal to `origin/main`):

```bash
# Use a local signed-in wrangler session (or temporarily export a least-privilege CLOUDFLARE_API_TOKEN / CLOUDFLARE_ACCOUNT_ID)
pnpm deploy:web:my
pnpm deploy:web:www
```

Do not put a production `CLOUDFLARE_API_TOKEN` in the GitHub repository or
Actions secrets.

## Manual triggers

Workers Builds builds on push. To force a rebuild without changing code, you
could use a Deploy Hook under Worker → Deployments in the Cloudflare Dashboard
or push an empty commit; this repository uses neither — normal merges are
enough.

## Custom domains

Production is served only on the custom domains `my.droppen.app` and
`www.droppen.app`. Both configs set `workers_dev: false`, so
`droppen-my.<subdomain>.workers.dev` and `droppen-www.<subdomain>.workers.dev`
do not serve traffic.

The reason is same-site isolation. Every Worker in a Cloudflare account shares
the same `<subdomain>.workers.dev`: other projects' Workers in the same account
may live there, and enabling branch previews on the production account would
share that site with unmerged code. Because `workers.dev` is on the Public
Suffix List, every `*.<subdomain>.workers.dev` belongs to the single site
`<subdomain>.workers.dev`. Pages there can send same-site requests to a
production host on the same site and set cookies across `<subdomain>.workers.dev`
(cookie tossing). Custom domains under `droppen.app` are cross-site from
`workers.dev`.

The production `workers.dev` address and Preview URLs are separate switches, so
both production configs explicitly set `workers_dev: false` and
`preview_urls: false` (and omit any `previews` block). Omitting `preview_urls`
causes wrangler not to send that field, leaving Cloudflare's existing setting
in place (or deriving it from `workers_dev` when unset). Setting both explicitly
enforces `false` on every deploy:

- `droppen-my`: `workers_dev: false`, `preview_urls: false`. Both Version URLs
  (`<version-prefix>-droppen-my.<subdomain>.workers.dev`) and Preview URLs are
  off. The Hub's CORS allows only origins under `droppen.app`, so the app on
  `workers.dev` cannot call the API anyway.
- `droppen-www`: `workers_dev: false`, `preview_urls: false`. Workers Builds
  Preview builds are turned off on the production account so unmerged branches
  are never built or published there; website PR previews, like the main app's,
  publish to the `droppen-preview` Worker in a separate preview account
  (`pr-<N>-www`).

To re-enable `workers.dev`, set `workers_dev` back to `true` and merge a PR so
Workers Builds turns it back on. Rolling back a version (Dashboard →
Deployments → Rollback, or `wrangler rollback`) does not restore `workers.dev`:
that switch is not part of a version and requires a config change and deploy.
Turning it on manually in the Dashboard takes effect immediately, but the next
deploy turns it back off according to config.

Both `wrangler.my.jsonc` and `wrangler.www.jsonc` already define `routes`
(`custom_domain: true`); when connecting Git, pick the **existing** Worker so
the domains stay untouched.

## PR frontend-only previews (`droppen-preview`)

When an in-repo PR changes the web app or public website, two frontend-only
static mock previews are published under the same `droppen-preview` Worker in
an isolated preview account (Cloudflare Worker Previews, **open beta**): the
main app preview (`pr-<N>`) and the website preview (`pr-<N>-www`), for direct
review on desktop and mobile. Both are deleted automatically when the PR closes
or during the daily sweep.

### Architecture and isolation

- **Isolated Worker:** defaults to `droppen-preview` (overridable via
  `WEB_PREVIEW_WORKER_NAME`, capped at 40 characters so `<alias>-<worker>` stays
  within the 63-character DNS label limit; config in
  `web/wrangler.preview.jsonc`). It serves static preview assets only, with no
  custom domains, routes, bindings, environment variables, or production code:
  - **Main app preview (`pr-<N>` / `web/dist-preview`):**
    `web/preview/vite.preview.config.ts` disables `publicDir` copying (keeping
    only `favicon.svg`), so `sw.js`, `manifest.webmanifest`, `.well-known`,
    `tour/`, `splash/`, and `og.png` are never included.
  - **Website preview (`pr-<N>-www` / `web/dist-preview-www`):**
    `web/preview/vite.preview-www.config.ts` also disables `publicDir` and
    explicitly copies only `favicon.svg` and flat `tour/*.webp` files (no
    subdirectories, dotfiles, underscore-prefixed files, symlinks, or other
    extensions), never `sw.js`, `manifest.webmanifest`, `.well-known`, `splash/`,
    `og.png`, `plugin-frame.html`, or production `robots.txt`. It renders the 6
    public routes (`/` · `/download` · `/pricing` · `/security` · `/privacy` ·
    `/terms`) using a local mock `WaitlistApi`, sharing byte-identical
    `_headers` and `robots.txt` with the main app preview.
- **Three-stage permission split:**
  1. `.github/workflows/web-preview.yml` (`pull_request`): runs on the PR branch,
     sequentially builds and checks both the app and website bundles, and
     uploads `web-preview-dist` and `web-preview-www-dist`. It holds **no
     secrets and references no environment**.
  2. `.github/workflows/web-preview-deploy.yml` (`workflow_run`): always runs
     the definition on the default branch `main` and enters the `web-preview`
     environment restricted to `main`. It **never checks out PR code, runs
     `pnpm install`, or executes repository scripts**; it parses the
     `workflow_run` payload, re-verifies that the PR is open in the same
     repository at that `head_sha`, downloads `web-preview-dist` and
     `web-preview-www-dist` by `run_id`, and enforces strict per-bundle file
     allowlists and policy checks (the app still forbids `tour/`; the website
     additionally allows only flat `tour/*.webp`; both reject `_redirects`,
     `_routes.json`, `_worker.js`, `.assetsignore`, and any dotfile; `_headers`
     and `robots.txt` are compared byte for byte; regex/attribute checks on
     `index.html` are best-effort defense in depth only — entity encoding or
     attribute tricks can bypass regex scans — and **the real security boundary
     is the byte-verified `_headers` CSP verified live with `curl` after
     deploy**, including `script-src 'self'`, `connect-src 'self'`,
     `base-uri 'self'`, `frame-ancestors 'none'`, and `X-Robots-Tag: noindex`).
     It publishes `pr-<N>` and `pr-<N>-www` using `wrangler@4.171.0` locked in
     `.github/preview-wrangler/package-lock.json` (`npm ci --ignore-scripts`,
     `WRANGLER_SEND_METRICS=false`) and lists both URLs in one PR comment.
     **Any partial publish failure or live header check failure automatically
     rolls back both `pr-<N>` and `pr-<N>-www`.**
  3. `.github/workflows/web-preview-cleanup.yml`
     (`pull_request_target: [closed]` + daily `schedule` + manual
     `workflow_dispatch`): also never checks out PR code and has no `paths`
     filter. It deletes both `pr-<N>` and `pr-<N>-www` with 3 retries (treating
     only Cloudflare error `10025` as already absent, never masking config
     errors such as `10007`), marks the corresponding GitHub Deployments
     `inactive`, and updates the PR comment. The daily sweep matches both
     `pr-<N>` and `pr-<N>-www` (`/^pr-(\d+)(?:-www)?$/`) to clean up all closed
     PRs, including stacked PRs and any orphan previews left briefly by a race
     between deploy and cleanup when a PR is closed right after a push.

### Setup before enabling

Off by default (all jobs skip cleanly and CI stays green until
`WEB_PREVIEW_DEPLOY=true` is set). Preview deployments use a **separate
Cloudflare account**:

1. Enable a `workers.dev` subdomain in the separate Cloudflare account and
   manually create an empty static Worker named `droppen-preview` (Preview URLs
   enabled; no routes, custom domains, bindings, or vars).
2. In that account, create `CLOUDFLARE_PREVIEW_API_TOKEN`: **Individual Workers
   → select `droppen-preview` only, role Workers Editor** (grant no production
   account access and no Zone, DNS, KV, D1, or R2 permissions).
3. In GitHub, create Environment `web-preview` with its deployment branch
   policy set to **`main` only** (no manual reviewers needed); add environment
   secret `CLOUDFLARE_PREVIEW_API_TOKEN`, and add environment variable (or
   secret) `CLOUDFLARE_ACCOUNT_ID` pointing to the preview account (set
   `WEB_PREVIEW_WORKER_NAME` if you renamed the Worker).

Finally, set repository variable `WEB_PREVIEW_DEPLOY=true`. After enabling,
verify the full cycle with a test PR (publish preview → close PR → confirm
`web-preview-cleanup` succeeds; if a permission is missing, add only the
minimal missing scope, never production scope; cleanup fails loudly if deletion
fails). **Before turning the switch off**, trigger `web-preview-cleanup`
manually with `include_open=true` to delete all live previews, because
automatic cleanup skips once `WEB_PREVIEW_DEPLOY` is no longer `true`.

### Quotas, public access, races, and isolation

- **Open Beta and quotas:** Cloudflare Worker Previews is in open beta; each
  Worker allows up to **100 (Free) or 500 (Paid)** previews (up to 100
  deployments per preview), after which Cloudflare evicts the least recently
  deployed preview automatically.
- **Publicly readable, not indexed:** preview URLs are publicly reachable (no
  Cloudflare Access gate) and hold 100% synthetic data. Cloudflare's default
  `X-Robots-Tag: noindex`, the bundle's `_headers` (strict CSP and
  `X-Robots-Tag: noindex, nofollow`), and `robots.txt` (`Disallow: /`) are
  there to prevent indexing and outbound connections.
- **Public-repository `pull_request_target` policy:** this repository is public,
  and GitHub blocks `pull_request_target` on public repositories by default
  starting 2026-12-02 (tested unblocked on this repository on 2026-12-06). If a
  later policy change blocks it, allow `web-preview-cleanup.yml` in the
  repository's Actions settings; otherwise cleanup after PR close falls back to
  the daily `schedule` sweep.
- **Close-vs-deploy race:** `web-preview-deploy.yml` and
  `web-preview-cleanup.yml` use separate concurrency groups. Closing a PR
  immediately after pushing a commit can let an in-flight deploy finish after
  cleanup and briefly leave an orphan preview; the daily sweep (scanning
  Cloudflare's list, GitHub Deployments, and PR comments) cleans it up.
- **Why not share the production account:** because `workers.dev` is on the
  Public Suffix List, every `workers.dev` host in the same account (including
  other Workers and their Preview / Version URLs) is same-site with PR previews.
  Turning off `workers_dev` on production Workers alone does not eliminate that
  risk (see [Custom domains](#custom-domains)).
