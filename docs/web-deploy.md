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
  `wrangler preview`，发布到该分支自己的 Preview。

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
`<子域>.workers.dev` 下，其中也有跑未合并代码的预览：分支预览、PR 预览。
`workers.dev` 在 Public Suffix List 上，所以 `*.<子域>.workers.dev` 全属于
`<子域>.workers.dev` 这一个站点。预览页能向同站的生产主机发同站请求，也能给整个
`<子域>.workers.dev` 写 cookie（cookie tossing）。自定义域名在 `droppen.app`
下，和 `workers.dev` 不同站。

`preview_urls: true` 是有意写明的。workers.dev 上的生产地址和 Preview URL 是
两个开关：配置里省略 `preview_urls` 时，wrangler 不改现有设置；没有现有设置时，
它跟着 `workers_dev` 走。写明 `true`，关掉 `workers_dev` 时 Preview URL 照旧：
包括 Version URL（`<版本前缀>-<Worker 名>.<子域>.workers.dev`）和 `droppen-www`
的分支预览（`<预览名>-droppen-www.<子域>.workers.dev`）。这些预览地址仍在
`<子域>.workers.dev` 上。

要恢复 workers.dev，把 `workers_dev` 改回 `true` 再合一个 PR，Workers Builds
部署时会重新打开它。

两个 Worker 的 `wrangler.my.jsonc` / `wrangler.www.jsonc` 里已经有
`routes`（`custom_domain: true`）；连接 Git 时选**现有** Worker，域名不动。
