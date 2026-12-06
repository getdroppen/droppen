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

仓库内 PR 改动前端后，由 `.github/workflows/web-preview.yml` 发布一个独立的纯前端
mock 预览地址，方便桌面与手机直接打开验收；PR 关闭时自动删除该预览。

- **独立 Worker**：`droppen-preview`（配置见 `web/wrangler.preview.jsonc`），仅托管
  `web/dist-preview` 静态资源，不挂任何自定义域名、路由、binding、环境变量或生产代码，
  也不包含 `sw.js` 或 hub 元信息。
- **两段式隔离**：`preview-build` 作业不持有任何密钥，仅构建并上传静态产物；
  `preview-deploy` / `preview-cleanup` 作业不检出 PR 代码、不运行 `pnpm install` 或仓库
  脚本，仅下载静态产物并用 workflow 内写死的受信任配置和固定版本 `wrangler@4.152.0`
  调用 `wrangler preview` / `wrangler preview delete`。
- **开启开关与凭据**：默认关闭（未开启时所有作业自动跳过）。开启需配置仓库变量
  `WEB_PREVIEW_DEPLOY=true`、GitHub Environment `web-preview`、以及该环境下的专用密钥
  `CLOUDFLARE_PREVIEW_API_TOKEN`（仅授予 `Account -> Workers Scripts: Edit`，不复用生产
  `CLOUDFLARE_API_TOKEN`）和 `CLOUDFLARE_ACCOUNT_ID`。
- **安全与防索引**：预览产物通过 `_headers` 强制 `Content-Security-Policy`
  （`connect-src 'self'`、`script-src 'self'`、`frame-ancestors 'none'`）与
  `X-Robots-Tag: noindex, nofollow`，并附带 `Disallow: /` 的 `robots.txt`；部署后 workflow
  会立即 `curl` 实测线上响应头。
