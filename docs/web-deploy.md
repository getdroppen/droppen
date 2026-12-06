# 部署静态网页（my. / www.）

`my.droppen.app`（app 角色）和 `www.droppen.app`（site 角色）是同一个仓库、
同一份源码构建出的两个 Cloudflare Worker。构建和发布由 **Cloudflare Workers
Builds** 完成：合并到 `main` 即自动构建并部署，不需要 GitHub Actions 里的
Cloudflare API token。

所以这两个主机跑的是 `main`，不是发版：两次发版之间，它们通常跑着还没发版的
代码，只有刚发版、`main` 还等于那次发版时才对得上发版的网页清单。别的时候怎样
验证它们（自己构建同一个 `main` 提交，用 `verify-web.mjs --manifest` 对照），见
[`docs/web-integrity.md`](web-integrity.md) §2。

## 两个 Worker 的配置

| | `droppen-my` | `droppen-www` |
|---|---|---|
| Git 仓库 | `getdroppen/droppen` | `getdroppen/droppen` |
| 生产分支 | `main` | `main` |
| Root directory | `/` | `/` |
| Build command | 留空（部署脚本自己安装和构建） | 同左 |
| Deploy command | `pnpm deploy:web:my` | `pnpm deploy:web:www` |
| 构建变量 | `NODE_VERSION=22.23.3` | 同左 |
| Preview builds | 关 | 开（Worker Previews） |
| Preview command | — | `pnpm preview:web:www` |
| Build caching | 开 | 开 |

Root 必须是仓库根：`web/package.json` 依赖 workspace 包
`@droppen/plugin-sdk`，只有在根目录 `pnpm install` 才能解析。

## 命令在仓库里

`package.json`：

- `pnpm deploy:web:my` — 清理 `web/dist`、`pnpm install --frozen-lockfile`、
  以 `DROPPEN_WEB_MODE=cloud DROPPEN_WEB_ROLE=app` 和 `SOURCE_DATE_EPOCH`
  构建、用 `wrangler@4.152.0` 部署到 `droppen-my`；
- `pnpm deploy:web:www` — 同上，`DROPPEN_WEB_ROLE=site`，部署到 `droppen-www`；
- `pnpm preview:web:my` / `pnpm preview:web:www` — 同样安装和构建，最后一步换成
  `wrangler preview`，发布到该分支自己的 Preview。`droppen-my` 关着 Preview URL
  （见「自定义域名」），所以 `preview:web:my` 没有 workers.dev 地址。

每个命令各自完整，Workers Builds 的 Deploy command / Preview command 填对应的一个。
`.github/workflows/web-deploy.yml`（需要 `WEB_DEPLOY=true` 与 Cloudflare
secrets）调用同样的两个 deploy 命令，作为手动/备用通道。

## 手动触发

Workers Builds 在 push 时构建。要强制重建而不改代码，可在 Cloudflare
Dashboard 的 Worker → Deployments 里用 Deploy Hook，或推一个空提交；本仓库
不使用这两种做法，正常合并即可。

## 自定义域名

生产只走自定义域名 `my.droppen.app` 和 `www.droppen.app`。两份配置都写了
`workers_dev: false`，`droppen-my.<子域>.workers.dev` 和
`droppen-www.<子域>.workers.dev` 不提供服务。

原因是同站。同一个 Cloudflare 账号下的 Worker 都发布在同一个
`<子域>.workers.dev` 下：其中有跑未合并代码的 `droppen-www` 分支预览，也有同账号
下其他项目的 Worker。`workers.dev` 在 Public Suffix List 上，所以
`*.<子域>.workers.dev` 全属于 `<子域>.workers.dev` 这一个站点。这些页面能向同站的
生产主机发同站请求，也能给整个 `<子域>.workers.dev` 写 cookie（cookie tossing）。
自定义域名在 `droppen.app` 下，和 `workers.dev` 不同站。

workers.dev 上的生产地址和 Preview URL 是两个开关，所以两份配置都写明了
`preview_urls`，值不同。省略 `preview_urls` 时，wrangler 不发这个字段，由
Cloudflare 保留已有设置；没有设置时按 `workers_dev` 计算。写明以后，每次部署都
强制设成这个值。

- `droppen-my`：`preview_urls: false`。Version URL
  （`<版本前缀>-droppen-my.<子域>.workers.dev`）和 Preview URL 都关。没有地方用
  它们：app 的预览构建是关的，hub 的 CORS 只放行 `droppen.app` 下的源，
  workers.dev 上的 app 调不通 API。以后要做 app 预览，要连同 hub 的 CORS 一起改。
- `droppen-www`：`preview_urls: true`。Workers Builds 的分支预览
  （`<预览名>-droppen-www.<子域>.workers.dev`）依赖它。它的 Version URL 和分支预览
  仍在 `<子域>.workers.dev` 上，这部分同站风险另行评估。

要恢复 workers.dev，把 `workers_dev` 改回 `true` 再合一个 PR，Workers Builds
部署时会重新打开它。版本回滚（Dashboard 的 Deployments → Rollback，或
`wrangler rollback`）不会恢复 workers.dev：这个开关不属于版本，要改配置再部署。
在 Dashboard 里手动打开会立刻生效，但下一次部署又会按配置关掉。

两个 Worker 的 `wrangler.my.jsonc` / `wrangler.www.jsonc` 里已经有
`routes`（`custom_domain: true`）；连接 Git 时选**现有** Worker，域名不动。

## PR 纯前端预览（`droppen-preview`）

仓库内 PR 改动前端后，会发布一个独立的纯前端 mock 预览地址（Cloudflare Worker Previews，**open beta**），方便桌面与手机直接打开验收；PR 关闭或每日巡检时自动删除该预览。

### 架构与隔离

- **独立 Worker**：默认名为 `droppen-preview`（可通过变量 `WEB_PREVIEW_WORKER_NAME` 覆盖，配置见 `web/wrangler.preview.jsonc`），仅托管 `web/dist-preview` 静态资源，不挂任何自定义域名、路由、binding、环境变量或生产代码；`web/preview/vite.preview.config.ts` 关闭了 `publicDir` 复制（仅保留 `favicon.svg`），彻底不带 `sw.js`、`manifest.webmanifest`、`.well-known`、`tour/`、`splash/`、`og.png`。
- **三段式权限隔离**：
  1. `.github/workflows/web-preview.yml`（`pull_request`）：在 PR 分支上只跑构建、检查和上传静态产物 `web-preview-dist`，**不持有任何密钥、不引用任何 environment**。
  2. `.github/workflows/web-preview-deploy.yml`（`workflow_run`）：始终执行默认分支 `main` 上的定义，进入受 `main` 分支限制的 `web-preview` environment；**不检出 PR 代码、不跑 `pnpm install`、不执行仓库脚本**，从 `workflow_run` payload 解析并二次核验同仓库未关闭 PR 与 `head_sha`，按 `run_id` 下载静态产物并执行文件白名单与策略校验（仅允许 `index.html`、`_headers`、`robots.txt`、`favicon.svg` 与 `assets/` 下已知静态扩展名，拦截 `_redirects`、`_routes.json`、`_worker.js`、`.assetsignore` 与任意点文件；`_headers` 与 `robots.txt` 逐字节比对；`index.html` 的正则/属性检查仅作尽力而为的纵深防御——实体编码或属性值注释技巧可绕过正则扫描，**真正的安全防线是逐字节校验并在部署后经 `curl` 实测的 `_headers` CSP**，如 `script-src 'self'`、`connect-src 'self'`、`base-uri 'self'`、`frame-ancestors 'none'` 与 `X-Robots-Tag: noindex`），用锁定在 `.github/preview-wrangler/package-lock.json` 的 `wrangler@4.152.0`（`npm ci --ignore-scripts`，`WRANGLER_SEND_METRICS=false`）发布。**publish 部分失败或线上 header 校验失败都会自动执行 `wrangler preview delete` 撤回本次预览**。
  3. `.github/workflows/web-preview-cleanup.yml`（`pull_request_target: [closed]` + 每日 `schedule` + 手动 `workflow_dispatch`）：同样不检出 PR 代码、不受 `paths` 过滤，带 3 次重试删除预览（仅将 Cloudflare `10025` 视为已不存在，不掩盖 `10007` 等配置错误），同步将对应 GitHub Deployment 标为 `inactive` 并更新 PR 评论；每日定时清扫兜底清理所有已关闭 PR（含叠分支 PR，以及在推送后立即关闭 PR 时因 deploy 与 cleanup 竞态可能短暂留下的孤儿预览）。

### 启用前配置（二选一）

默认关闭（未设 `WEB_PREVIEW_DEPLOY=true` 时全部作业干净跳过，CI 保持绿灯）。代码通过 `CLOUDFLARE_ACCOUNT_ID` 和 `WEB_PREVIEW_WORKER_NAME` 变量同时支持以下两种隔离方案：

- **方案 A（推荐）：独立 Cloudflare 账号**
  1. 在独立的 Cloudflare 账号中开启 `workers.dev` 子域名，预先手动创建名为 `droppen-preview` 的空静态 Worker（开启 Preview URLs，无 routes / 自定义域名 / bindings / vars）。
  2. 创建该独立账号的 `CLOUDFLARE_PREVIEW_API_TOKEN`（可为 Workers 产品范围 Editor，或 Individual Workers 仅勾选 `droppen-preview`；不要赋予任何生产账号权限或 Zone/DNS/KV/D1/R2 权限）。
  3. 在 GitHub 新建 Environment `web-preview`，部署分支策略设为**仅允许 `main`**（无需人工审批）；写入 environment secret `CLOUDFLARE_PREVIEW_API_TOKEN`，并**新建** environment 变量（或 secret）`CLOUDFLARE_ACCOUNT_ID`（仓库现有配置中不存在该项，需新建；如需改名可设变量 `WEB_PREVIEW_WORKER_NAME`）。
- **方案 B：同一 Cloudflare 账号 + 单 Worker 最小权限 Token**
  1. 由管理员先手动创建 Worker `droppen-preview`（例如本地 `pnpm build:preview` 后一次性发布，或在 Dashboard 创建；**首次 `wrangler preview` 在最小权限下无法自动创建 Worker**），确认账号已开启 `workers.dev` 子域名，开启 Preview URLs，不配 routes / 自定义域名 / bindings / vars。
  2. 创建 `CLOUDFLARE_PREVIEW_API_TOKEN`：**Workers Editor 角色，范围必须选 Individual Workers → 仅勾选 `droppen-preview`**；切勿授予 `Account → Workers Scripts: Edit`（它等价于账号内所有 Worker 的 Editor，会覆盖生产 `droppen-my` / `droppen-www`），也不授予 Zone/DNS/Routes/KV/D1/R2 权限。首次开启后请开一个测试 PR 实测：先确认 `wrangler preview` 成功拿到预览地址，再**关闭该测试 PR 并验证 `web-preview-cleanup` 删除成功**（若缺少权限仅按最小化原则补缺项，绝不升级到产品范围；删不掉时 cleanup 会大声失败）。
  3. 在 GitHub Environment `web-preview`（部署分支**仅允许 `main`**）写入 secret `CLOUDFLARE_PREVIEW_API_TOKEN`，并**新建**变量/secret `CLOUDFLARE_ACCOUNT_ID`（及可选 `WEB_PREVIEW_WORKER_NAME`）。

最后设置仓库变量 `WEB_PREVIEW_DEPLOY=true` 即可生效。开启后请用测试 PR 走完“发布预览 → 关闭 PR → 验证 `web-preview-cleanup` 清理成功”全流程。**关闭开关前**，请先手动触发一次 `web-preview-cleanup`（勾选 `include_open=true`）清理所有线上预览，否则关闭 `WEB_PREVIEW_DEPLOY` 后自动清理会被跳过。

### 配额、公开性、竞态与同站风险说明

- **Open Beta 与配额**：Cloudflare Worker Previews 当前处于 open beta；每个 Worker 最多 **100 个（免费）或 500 个（付费）** Preview（每个 Preview 最多 100 个 deployment），超限时由 Cloudflare 自动淘汰最久未部署的 Preview。
- **公网可读与防索引**：Preview URL 公网可访问（无 Cloudflare Access 鉴权），仅包含 100% 合成数据，通过 Cloudflare 默认 `X-Robots-Tag: noindex` + 产物自带 `_headers`（严格 CSP 与 `X-Robots-Tag: noindex, nofollow`）+ `robots.txt`（`Disallow: /`）防止索引和外联。
- **公开仓库 `pull_request_target` 策略**：本仓库为公开仓库，GitHub 自 2026-12-02 起默认拦截公开仓库的 `pull_request_target`（2026-12-06 实测本仓库未被拦截）。若后续启用或收紧该策略导致拦截，请在仓库 Actions 设置中放行 `web-preview-cleanup.yml`；否则关闭 PR 后的清理将退化为依赖每日 `schedule` 巡检。
- **关闭 PR 与部署竞态**：`web-preview-deploy.yml` 与 `web-preview-cleanup.yml` 分属不同 concurrency 分组；若在推送新提交后极短时间内关闭 PR，进行中的部署可能在 cleanup 之后才完成发布并短暂留下孤儿预览，由每日巡检（扫描 Cloudflare 列表、GitHub Deployment 与 PR 评论）自动兜底清理。
- **同账号 `workers.dev` 同站风险**：若采用方案 B（与生产共用同一 Cloudflare 账号），且生产 Worker `droppen-my` / `droppen-www` 仍开启 `workers_dev: true`，则 `pr-<n>-droppen-preview.<sub>.workers.dev` 与 `droppen-my.<sub>.workers.dev` 同属 `<sub>.workers.dev` 同一站点（`workers.dev` 在 PSL 上），PR 控制的预览 JS 理论上可对生产 `workers.dev` 主机发起同站请求或 cookie tossing。**方案 A（独立 Cloudflare 账号）可从根源消除该风险**；如使用方案 B，建议同时关闭生产 Worker 的 `workers_dev`。
