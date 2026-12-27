# 部署静态网页（my. / www.）

[English](web-deploy.md) | 简体中文

`my.droppen.app`（app 角色）和 `www.droppen.app`（site 角色）是同一个仓库、
同一份源码构建出的两个 Cloudflare Worker。构建和发布由 **Cloudflare Workers
Builds** 完成：合并到 `main` 即自动构建并部署，不需要 GitHub Actions 里的
Cloudflare API token。

所以这两个主机跑的是 `main`，不是发版：两次发版之间，它们通常跑着还没发版的
代码，只有刚发版、`main` 还等于那次发版时才对得上发版的网页清单。别的时候怎样
验证它们（自己构建同一个 `main` 提交，用 `verify-web.mjs --manifest` 对照），见
[`docs/web-integrity.zh-CN.md`](web-integrity.zh-CN.md) §2。

## 两个 Worker 的配置

| | `droppen-my` | `droppen-www` |
|---|---|---|
| Git 仓库 | `getdroppen/droppen` | `getdroppen/droppen` |
| 生产分支 | `main` | `main` |
| Root directory | `/` | `/` |
| Build command | 留空（部署脚本自己安装和构建） | 同左 |
| Deploy command | `pnpm deploy:web:my` | `pnpm deploy:web:www` |
| 构建变量 | `NODE_VERSION=22.23.3` | 同左 |
| Preview builds | 关 | 关 |
| Preview command | — | — |
| Build caching | 开 | 开 |

Root 必须是仓库根：`web/package.json` 依赖 workspace 包
`@droppen/plugin-sdk`，只有在根目录 `pnpm install` 才能解析。

## 命令在仓库里

`package.json`：

- `pnpm deploy:web:my` — 清理 `web/dist`、`pnpm install --frozen-lockfile`、
  以 `DROPPEN_WEB_MODE=cloud DROPPEN_WEB_ROLE=app` 和 `SOURCE_DATE_EPOCH`
  构建、用 `wrangler@4.171.0` 部署到 `droppen-my`；
- `pnpm deploy:web:www` — 同上，`DROPPEN_WEB_ROLE=site`，部署到 `droppen-www`
  （这个角色还把公开页面各画成一个文件，见下文「www. 的页面」）；
- `pnpm build:preview` / `pnpm check:preview:dist` — 构建并校验隔离 PR 主应用预览产物（`web/dist-preview`）；
- `pnpm build:preview:www` / `pnpm check:preview:www:dist` — 构建并校验隔离 PR 官网预览产物（`web/dist-preview-www`）。

每个生产部署命令各自完整，Workers Builds 的 Deploy command 填对应的一个。本仓库**不在 GitHub Actions 中保留生产 Cloudflare 部署 workflow 或生产 Cloudflare secrets**；PR 预览一律走独立的预览账号与 `droppen-preview` Worker（见下文「PR 纯前端预览」）。

## www. 的页面

`www.` 不是单页应用。`DROPPEN_WEB_ROLE=site` 的构建（`web/build/site-build.ts`，
原理见 [`docs/web-integrity.zh-CN.md`](web-integrity.zh-CN.md) §3「站点主机的页面」）给出：

| 地址 | 回答 |
|---|---|
| `/`、`/download`、`/pricing`、`/security`、`/privacy`、`/terms`，带不带查询串、斜杠结尾都一样 | `200`，这一页自己的 HTML（`download.html` 等） |
| `/download.html` 这样的文件名 | `307` 到 `/download` |
| 应用的路径（`/signin`、`/sessions/…`、`/settings/…` 等，名单是 `web/build/site-paths.ts` 的 `APP_PATHS`） | `302` 到 `my.droppen.app` 的同一路径，查询串保留 |
| `/robots.txt`、`/sitemap.xml`、`/THIRD_PARTY_NOTICES.txt`、`/sw.js`、`/assets/*`、`/.well-known/droppen-hub` | `200`，文件本身 |
| 其他任何地址 | `404`，`404.html` |

`404.html` 靠 `web/wrangler.www.jsonc` 的 `not_found_handling: "404-page"`，跳转靠
构建写出的 `_redirects`。应用新增一条顶层路径时，要把它加进 `APP_PATHS`：漏了的话
`web/test/site-build.test.ts` 会失败。

**回滚。** 把那次合并 revert 掉、合进 `main`，Workers Builds 会照常重新构建部署；急的
时候先在 Dashboard 的 Deployments 里 Rollback 到上一个版本（`not_found_handling` 和
`_redirects` 属于版本，会一起回去）。两种做法都不会留下坏的缓存：

- HTML 的响应是 `Cache-Control: public, max-age=0, must-revalidate`，浏览器和
  Cloudflare 每次都回来核对，回滚后的下一次打开就是旧外壳；
- `www.` 从来没有应用的 Service Worker，`/sw.js` 在回滚前后都是同一个退役 Worker，
  没有它留下的缓存；
- 跳转用的是 `302`，浏览器不记住它；
- `/assets/*` 的文件名带内容哈希，同名必同字节。回滚前打开的标签页要用的
  `assets/site-*` 在回滚后没有了：英文页面照样能看、链接能点，换语言之类还没取到的
  脚本会失败，刷新即可。这与任何一次发布换掉脚本时一样。

## 应急手动发布（本机）

如 Cloudflare Workers Builds 发生故障需要紧急发布，请在干净的本地 `main` 检出（`git status` 无未提交改动，且 `HEAD` 已对齐 `origin/main`）由维护者本机手动执行：

```bash
# 使用本机已登录的 wrangler 会话（或临时导出最小权限 CLOUDFLARE_API_TOKEN / CLOUDFLARE_ACCOUNT_ID）
pnpm deploy:web:my
pnpm deploy:web:www
```

不要把生产 `CLOUDFLARE_API_TOKEN` 写入 GitHub 仓库或 Actions secrets。

## 手动触发

Workers Builds 在 push 时构建。要强制重建而不改代码，可在 Cloudflare
Dashboard 的 Worker → Deployments 里用 Deploy Hook，或推一个空提交；本仓库
不使用这两种做法，正常合并即可。

## 自定义域名

生产只走自定义域名 `my.droppen.app` 和 `www.droppen.app`。两份配置都写了
`workers_dev: false`，`droppen-my.<子域>.workers.dev` 和
`droppen-www.<子域>.workers.dev` 不提供服务。

原因是同站。同一个 Cloudflare 账号下的 Worker 都发布在同一个
`<子域>.workers.dev` 下：其中可能存在同账号下其他项目的 Worker，如果开启生产账号
上的分支预览，未合并代码也会共享这一站点。`workers.dev` 在 Public Suffix List 上，所以
`*.<子域>.workers.dev` 全属于 `<子域>.workers.dev` 这一个站点。这些页面能向同站的
生产主机发同站请求，也能给整个 `<子域>.workers.dev` 写 cookie（cookie tossing）。
自定义域名在 `droppen.app` 下，和 `workers.dev` 不同站。

workers.dev 上的生产地址和 Preview URL 是两个开关，所以两份生产配置都显式写明了
`workers_dev: false` 和 `preview_urls: false`（且不含 `previews` 块）。省略
`preview_urls` 时，wrangler 不发这个字段，由 Cloudflare 保留已有设置；没有设置时按
`workers_dev` 计算。写明以后，每次部署都强制设成 `false`：

- `droppen-my`：`workers_dev: false`、`preview_urls: false`。Version URL
  （`<版本前缀>-droppen-my.<子域>.workers.dev`）和 Preview URL 都关。hub 的 CORS
  只放行 `droppen.app` 下的源，workers.dev 上的 app 调不通 API。
- `droppen-www`：`workers_dev: false`、`preview_urls: false`。生产账号关闭 Workers
  Builds Preview builds，不再在生产账号构建或发布未合并分支；官网的 PR 预览与主应用
  一样，统一发布到独立预览账号下的 `droppen-preview` Worker（`pr-<N>-www`）。

要恢复 workers.dev，把 `workers_dev` 改回 `true` 再合一个 PR，Workers Builds
部署时会重新打开它。版本回滚（Dashboard 的 Deployments → Rollback，或
`wrangler rollback`）不会恢复 workers.dev：这个开关不属于版本，要改配置再部署。
在 Dashboard 里手动打开会立刻生效，但下一次部署又会按配置关掉。

两个 Worker 的 `wrangler.my.jsonc` / `wrangler.www.jsonc` 里已经有
`routes`（`custom_domain: true`）；连接 Git 时选**现有** Worker，域名不动。

## PR 纯前端预览（`droppen-preview`）

仓库内 PR 改动前端或官网后，会在独立预览账号的同一个 `droppen-preview` Worker 下发布两套纯前端静态 mock 预览地址（Cloudflare Worker Previews，**open beta**）：主应用预览（`pr-<N>`）与官网预览（`pr-<N>-www`），方便桌面与手机直接打开验收；PR 关闭或每日巡检时自动删除这两套预览。

### 架构与隔离

- **独立 Worker**：默认名为 `droppen-preview`（可通过变量 `WEB_PREVIEW_WORKER_NAME` 覆盖，上限 40 字符以防 `<alias>-<worker>` 超过 63 字符 DNS 标签上限，配置见 `web/wrangler.preview.jsonc`），仅托管静态预览资源，不挂任何自定义域名、路由、binding、环境变量或生产代码：
  - **主应用预览（`pr-<N>` / `web/dist-preview`）**：`web/preview/vite.preview.config.ts` 关闭了 `publicDir` 复制（仅保留 `favicon.svg`），彻底不带 `sw.js`、`manifest.webmanifest`、`.well-known`、`tour/`、`splash/`、`og.png`。
  - **官网预览（`pr-<N>-www` / `web/dist-preview-www`）**：`web/preview/vite.preview-www.config.ts` 同样关闭 `publicDir`，仅显式复制 `favicon.svg` 与扁平 `tour/*.webp`（禁止子目录、点文件、下划线文件、符号链接或其他扩展名），绝不带 `sw.js`、`manifest.webmanifest`、`.well-known`、`splash/`、`og.png`、`plugin-frame.html` 或生产 `robots.txt`；页面通过本地 mock `WaitlistApi` 渲染 6 个公开路由（`/` · `/download` · `/pricing` · `/security` · `/privacy` · `/terms`），与主应用共享逐字节一致的 `_headers` 与 `robots.txt`。
- **三段式权限隔离**：
  1. `.github/workflows/web-preview.yml`（`pull_request`）：在 PR 分支上顺序构建并校验主应用与官网两套产物，分别上传 `web-preview-dist` 与 `web-preview-www-dist`，**不持有任何密钥、不引用任何 environment**。
  2. `.github/workflows/web-preview-deploy.yml`（`workflow_run`）：始终执行默认分支 `main` 上的定义，进入受 `main` 分支限制的 `web-preview` environment；**不检出 PR 代码、不跑 `pnpm install`、不执行仓库脚本**，从 `workflow_run` payload 解析并二次核验同仓库未关闭 PR 与 `head_sha`，按 `run_id` 分别下载 `web-preview-dist` 与 `web-preview-www-dist` 并执行各自严格的文件白名单与策略校验（主应用仍禁止 `tour/`；官网仅额外允许扁平 `tour/*.webp`；两者均拦截 `_redirects`、`_routes.json`、`_worker.js`、`.assetsignore` 与任意点文件；`_headers` 与 `robots.txt` 逐字节比对；`index.html` 的正则/属性检查仅作尽力而为的纵深防御——实体编码或属性值注释技巧可绕过正则扫描，**真正的安全防线是逐字节校验并在部署后经 `curl` 实测的 `_headers` CSP**，如 `script-src 'self'`、`connect-src 'self'`、`base-uri 'self'`、`frame-ancestors 'none'` 与 `X-Robots-Tag: noindex`），用锁定在 `.github/preview-wrangler/package-lock.json` 的 `wrangler@4.171.0`（`npm ci --ignore-scripts`，`WRANGLER_SEND_METRICS=false`）分别发布 `pr-<N>` 与 `pr-<N>-www` 并在同一条 PR 评论中列出两者链接。**任一发布部分失败或线上 header 校验失败都会自动同时撤回 `pr-<N>` 与 `pr-<N>-www`**。
  3. `.github/workflows/web-preview-cleanup.yml`（`pull_request_target: [closed]` + 每日 `schedule` + 手动 `workflow_dispatch`）：同样不检出 PR 代码、不受 `paths` 过滤，带 3 次重试同时删除 `pr-<N>` 与 `pr-<N>-www`（仅将 Cloudflare `10025` 视为已不存在，不掩盖 `10007` 等配置错误），同步将对应 GitHub Deployment 标为 `inactive` 并更新 PR 评论；每日定时清扫同时匹配 `pr-<N>` 与 `pr-<N>-www`（`/^pr-(\d+)(?:-www)?$/`），兜底清理所有已关闭 PR（含叠分支 PR，以及在推送后立即关闭 PR 时因 deploy 与 cleanup 竞态可能短暂留下的孤儿预览）。

### 启用前配置

默认关闭（未设 `WEB_PREVIEW_DEPLOY=true` 时全部作业干净跳过，CI 保持绿灯）。预览部署使用**独立的 Cloudflare 账号**，按以下步骤配置：

1. 在独立的 Cloudflare 账号中开启 `workers.dev` 子域名，预先手动创建名为 `droppen-preview` 的空静态 Worker（开启 Preview URLs，无 routes / 自定义域名 / bindings / vars）。
2. 在该独立账号中创建 `CLOUDFLARE_PREVIEW_API_TOKEN`：**Individual Workers → 只勾 `droppen-preview`，角色 Workers Editor**（不要赋予任何生产账号权限或 Zone/DNS/KV/D1/R2 权限）。
3. 在 GitHub 新建 Environment `web-preview`，部署分支策略设为**仅允许 `main`**（无需人工审批）；写入 environment secret `CLOUDFLARE_PREVIEW_API_TOKEN`，并**新建** environment 变量（或 secret）`CLOUDFLARE_ACCOUNT_ID`（指向该独立预览账号；如需改名可设变量 `WEB_PREVIEW_WORKER_NAME`）。

最后设置仓库变量 `WEB_PREVIEW_DEPLOY=true` 即可生效。开启后请用测试 PR 走完“发布预览 → 关闭 PR → 验证 `web-preview-cleanup` 清理成功”全流程（缺权限时只按最小化原则补缺项，绝不升级到产品范围；删不掉时 cleanup 会大声失败）。**关闭开关前**，请先手动触发一次 `web-preview-cleanup`（勾选 `include_open=true`）清理所有线上预览，否则关闭 `WEB_PREVIEW_DEPLOY` 后自动清理会被跳过。

### 配额、公开性、竞态与隔离说明

- **Open Beta 与配额**：Cloudflare Worker Previews 当前处于 open beta；每个 Worker 最多 **100 个（免费）或 500 个（付费）** Preview（每个 Preview 最多 100 个 deployment），超限时由 Cloudflare 自动淘汰最久未部署的 Preview。
- **公网可读与防索引**：Preview URL 公网可访问（无 Cloudflare Access 鉴权），仅包含 100% 合成数据，通过 Cloudflare 默认 `X-Robots-Tag: noindex` + 产物自带 `_headers`（严格 CSP 与 `X-Robots-Tag: noindex, nofollow`）+ `robots.txt`（`Disallow: /`）防止索引和外联。
- **公开仓库 `pull_request_target` 策略**：本仓库为公开仓库，GitHub 自 2026-12-02 起默认拦截公开仓库的 `pull_request_target`（2026-12-06 实测本仓库未被拦截）。若后续启用或收紧该策略导致拦截，请在仓库 Actions 设置中放行 `web-preview-cleanup.yml`；否则关闭 PR 后的清理将退化为依赖每日 `schedule` 巡检。
- **关闭 PR 与部署竞态**：`web-preview-deploy.yml` 与 `web-preview-cleanup.yml` 分属不同 concurrency 分组；若在推送新提交后极短时间内关闭 PR，进行中的部署可能在 cleanup 之后才完成发布并短暂留下孤儿预览，由每日巡检（扫描 Cloudflare 列表、GitHub Deployment 与 PR 评论）自动兜底清理。
- **为什么不和生产共用账号**：`workers.dev` 在 PSL 上，同一账号下所有 `workers.dev` 主机（包括其他 Worker 及其 Preview / Version URL）都和 PR 预览同站，只关生产 Worker 的 `workers_dev` 不能消除这个风险（见「自定义域名」一节）。
