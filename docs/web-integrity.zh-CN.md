# 网页完整性：droppen.app 上的网页是不是开源构建

[English](web-integrity.md) | 简体中文

> SPA 完整性的第一阶段（方案 a）：可复现构建、公开哈希、验证脚本。背景见 `docs/cross-machine-architecture.md` §7 的「网页前端投递」一行。

droppen.app 的网页由运营者下发：`droppen.app` 由闭源的 Hub 下发，`my.droppen.app` 和 `www.droppen.app` 是运营者从 `main` 部署的两个 Cloudflare Worker（[`docs/web-deploy.zh-CN.md`](web-deploy.zh-CN.md)）。下文说 Hub 下发网页时，对这两个主机指的就是运营者。端到端加密防得住 Hub 读数据，防不住 Hub 下发一段改过的 JS：那段 JS 能用这台浏览器的设备钥，解开发给它的一切，还能把这台浏览器存着的私钥和 `UK` 读出来带走（WebCrypto 的「不可导出」挡不住同源代码）。本文说明怎样检查 droppen.app 下发的网页就是开源仓库 `web/` 的构建，以及这项检查证明不了什么。

## 1. 它证明什么，不证明什么

**能证明：** 检查的那一刻，被检查的主机发给验证脚本的每个文件，与某次发版构建出来、经 GitHub Actions 证明（attestation）过的文件逐字节相同；对照自己构建的清单时（两次发版之间的 `my.`、`www.` 只能这样查，§2），是与你从那个提交构建出的文件逐字节相同。那次构建又能由任何人从源码重建出同样的字节。

**不能证明：**

- **别人、别的时候拿到的是什么。** 浏览器不校验它加载的 JS。Hub 可以只给某个账号、某个 IP、某一次请求下发恶意代码，对验证脚本照常下发干净的版本。验证脚本发现不了这种有针对性的、一次性的投递。检查越多、来源越分散，被盯上的代价越高，但永远不是保证。
- **已经装进浏览器的东西。** 网页带一个 Service Worker（`sw.js`）。恶意的一次投递可以在你的浏览器里留下缓存的恶意资源；干净的新 Worker 装上后只用与它自己脚本里的哈希表相符的缓存，别的都删掉（§3「Service Worker 的缓存」）。恶意的 Worker 本身也会被换掉：放在 `/sw.js` 的，浏览器下次检查更新时就换成 Hub 当时下发的；在别的地址（如 `/x.js`）为 `/` 注册的，Droppen Hub 和本机 `droppen` 服务器对那个地址的 Worker 请求回一段清空缓存、注销自己的小 Worker（同一节）。但那次投递在运行时做了什么（读走钥匙、写进 IndexedDB 和 localStorage 的东西），之后的干净检查改变不了。
- **源码和依赖本身可信。** 可复现只说明「字节来自这份源码和这份 `pnpm-lock.yaml`」。依赖里的恶意代码会被如实复现出来。
- **Hub 的接口说了真话。** 那是端到端加密和设备链的事（`docs/hub-api/README.md`「The hub is not trusted」），与本文无关。

**高保障的做法**是不从 Hub 加载代码：用 Droppen 桌面应用（最新版本见 [GitHub Releases](https://github.com/getdroppen/droppen/releases/latest)；macOS 版用 Apple 的 Developer ID 签名并经 Apple 公证，Linux 版提供 AppImage 与 `.deb`（`.deb` 不自动更新），安装后自动更新只接受更新密钥为那个版本签名的更新，见 [`docs/releasing.md`](releasing.md)「Verifying a download」），或本机 `droppen` 二进制自带的界面。桌面应用带着本机的 `droppen` 服务器，窗口里显示的是这个服务器内嵌的网页，不从 Hub 加载；`droppen` 二进制内嵌的网页，发版时 CI 核对过与发版清单逐字节相同（§3）。网页版适合方便，不适合对抗一个有针对性的 Hub。

**检查 droppen.app** 的三个主机——应用所在的 `my.droppen.app`、站点 `www.droppen.app` 和 `droppen.app` 本身——要知道它们跟的不是同一样东西：

- **`droppen.app` 跟着发版。** 它由 Hub 下发，Hub 用它带着的那次 droppen 发版构建网页，并在 `/.well-known/droppen-build` 报告这个构建（§3）。对照最新发版的清单检查它。
- **`my.` 和 `www.` 跟着 `main`。** 每次合并到 `main`，Cloudflare Workers Builds 都从那个提交重新构建、部署这两个主机（[`docs/web-deploy.zh-CN.md`](web-deploy.zh-CN.md)），所以只有刚发版、`main` 还等于那次发版时，它们才对得上发版清单；两次发版之间，它们通常跑着还没发版的代码。它们也不说自己跑的是哪个提交（没有 `/.well-known/droppen-build`，那是 Hub 的回答）。这时要自己构建同一个 `main` 提交来对照（§2「my. 和 www.：对照 main 的构建」）。

对照发版用的是每次发版（v0.2.127 起）附带、经 GitHub Actions 证明的网页清单（`web-manifest.json` 和它的 Sigstore bundle `web-manifest.sigstore.json`），加上验证脚本 `scripts/verify-web.mjs`，步骤见下一节。`my.` 和 `www.` 的外壳带云构建写的 `droppen-hub` 标记，指向规范的服务源 `wss://api.droppen.app`，浏览器跨源调用 `https://api.droppen.app/v1/*`；`droppen.app` 的标记由 Hub 写（还没切换的 Hub 仍写 `rh-hub`，这一版两个都认）。droppen.app/security 的 7.1 和 8.5 节链接到这里。

## 2. 怎么验证

需要 Node 20 以上，核对证明还要装 GitHub CLI（`gh`）。不需要任何账号或令牌；脚本只访问被检查的站点和 GitHub 的公开发版（`gh` 还会取 Sigstore 的公开信任根），不发送 Cookie，User-Agent 是 `droppen-verify-web/1`。

取页面时，脚本带浏览器打开网页用的 `Accept: text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8` 请求头；包括外壳、各公开页、单独的 `.html` 文件（如 `plugin-frame.html`）、404 页面和重定向检查里的应用路由，JS、CSS、图片、`sw.js` 等非页面资源照旧。托管方的自动功能有时只在请求声明接受 `text/html` 时才往 HTML 里插脚本，带这个头才能看到浏览器实际收到的改动。页面对不上且多出别的来源的 `<script>` 时，失败信息会直接点出页面和脚本地址。这仍只能证明站点此刻对脚本给出的响应，证明不了服务器对别人、别的请求头或别的时候给的是什么（§1）。

```sh
node scripts/verify-web.mjs                       # 检查 my.droppen.app、www.droppen.app、droppen.app，对照最新发版
node scripts/verify-web.mjs --release v0.2.109    # 指定对照哪次发版
node scripts/verify-web.mjs --allow-older         # 站点还在跑较早的发版时，对照那次发版检查，不判失败
node scripts/verify-web.mjs --site https://a.example --site https://b.example   # 检查另一个 Hub：它的每个主机都给一次 --site
```

不给 `--site` 时依次检查 droppen.app 的三个主机，每个主机单独检查、单独给出 `PASS` 或 `FAIL`，最后列出汇总。一个 Hub 的几个主机要在同一次运行里一起检查：三个主机互相重定向（下面第 3 步），只查其中一个时，送往另一个主机的那些路径没人核对，这个主机就判失败。某个主机连不上时，它报「没能检查」，其余主机照常检查。

默认运行里 `droppen.app` 那一行就是对它的检查（它把 `/`、`/security`、`/download` 送去 `www`，不能单独查）。`my.` 和 `www.` 跟着 `main`（§1）：`main` 与最新发版的网页不同时，它们对不上发版清单、判失败是预期的，按下面「my. 和 www.：对照 main 的构建」再查。

对每个主机，脚本做这几件事：

1. 问站点它跑的是哪个构建：`GET /.well-known/droppen-build` 返回提交和构建摘要（下一节）。这只是指路，不是证据。只有 Hub 回答它，`my.`、`www.` 这样的静态主机不回答。站点不回答、回答的不是 JSON、或者里面没有构建摘要时，照样按最新发版的清单逐个核对它的文件（结果里注明站点没说它跑的是哪个构建），对不上就判失败。
2. 取**最新发版**（`--repo` 在 GitHub 上标为 latest 的那次发版，也就是 `install.sh` 安装的那次）的 `web-manifest.json`，站点报告的摘要必须与它相同。每次发版的构建都留着证明，一个停在较早发版的站点（没部署、或者故意给旧构建）照样能逐字节对上那次发版、证明也对得上，却没有之后的修改；所以只对得上较早发版时判**失败**，并说出是哪次发版、最新的是哪次。确实要对照较早的发版，加 `--allow-older`（在最近 `--releases` 次发版里找，默认 30；结果里注明不是最新发版），或用 `--release` 指明。站点报告的提交与清单的不同不算失败：比对的是摘要（字节），提交只是 Hub 自己说的标签，Hub 也可能从发版标签以外、网页相同的提交部署（§3）。对这份清单用随发版附上的 Sigstore bundle 执行 `gh attestation verify`（有 bundle 时不用登录）。发版在 getdroppen/droppen（`--repo`）：从 v0.2.127 起，`release.yml` 构建、签名并发布每一次发版，清单和它的 bundle（`web-manifest.sigstore.json`）就在同一个发版上。v0.2.126 及以前的发版在 getdroppen/releases（`--repo getdroppen/releases`），清单由 `scripts/release-public.sh` 在本机生成，文件和摘要与 CI 签名的那份相同，字节却不同（CI 的还写了仓库名），而 bundle 签的是字节。所以发版没附 bundle 时，改从签名仓库（`--signer-repo`，默认 getdroppen/droppen）同一标签的发版上取 `release.yml` 挂的清单和它的 bundle：这份清单的摘要必须与发版的相同，站点的文件按它核对，证明也对它验。签名仓库那边没有（或取不到）算没验到证明；有、却是另一个构建的清单，或证明对不上，都算失败，`--allow-unattested` 也不放过。能匿名取到发版，说明仓库是公开的，而公开仓库的每次发版都有证明，所以**默认没验到证明就算失败**：没装 `gh`、或发版没附 bundle，都失败。确实要接受未证明的清单，加 `--allow-unattested`。用自己重建的清单（`--manifest`）时不要求证明，除非给了 `--bundle` 或 `--require-attestation`。
3. 下载清单里的每个文件，再取各主机会给出页面外壳的路由——应用的 `/`、`/link`、`/signin`、`/sessions`、`/move`，站点的 `/security`、`/download`——逐个比较 sha256。外壳先去掉 Hub 加的唯一一处改动：`<head>` 紧后面的 `<meta name="droppen-hub" content="<origin>" />`；还没切换的 Hub 写的是 `<meta name="rh-hub" content="<origin>" />`，这一版也去掉（等所有 Hub 都改写 `droppen-hub` 后，下一版才不再认）。只去掉这个确切的标签，别的差异照样算不同。要验证带新标记的页面，得用当前仓库里的这份脚本：本版之前检出的 `verify-web.mjs` 只去掉 `rh-hub`，会把 `droppen-hub` 标记当成文件差异。
   脚本不跟随重定向，查的是这个主机自己给出的东西。一个回答若是重定向，只有它把浏览器送到**这次也在检查的另一个主机上的同一路径**（查询串也相同）才算通过，那边的内容在检查那个主机时核对；送去别处、或换了路径，都算失败。三个主机分工后正是这样：droppen.app 的 `/` 去 `www`，`www` 的 `/link` 去 `my`，`my` 的 `/download` 去 `www`。唯一的例外是外壳的文件名 `/index.html`：静态主机会把它重定向到**同一主机**的 `/`（Cloudflare 的静态资源默认如此），这也算通过，但只在这个主机的 `/` 给出的正是证过的外壳时；`/index.html` 的其他重定向照样失败。只有浏览器会跟随的状态码（301、302、303、307、308）才算重定向，而且送去的完整网址必须正好是那个路径：300 这类浏览器不跟随、而是直接显示响应内容的回答，以及多了空的 `?`、片段或用户名的网址，都算失败。整个主机都重定向到另一个主机时（如分工之前的 `www.droppen.app`），连 `/.well-known/droppen-build` 也按那个主机的回答对照。
4. 这个标签的 origin 决定页面去哪里登录、所有 Hub 请求发往哪里，所以它必须是**这个主机自己的**（`https://my.droppen.app` 对应 `wss://my.droppen.app`，`https://droppen.app` 对应 `wss://droppen.app`）**或站点的规范 API 源**（droppen.app 的三个主机都对应 `wss://api.droppen.app`，静态下发的云构建写的就是它），否则失败；别的 Hub 要用 `--hub-origin wss://…` 明确给出（对每个主机都有效）。字节相同、却指向别的 Hub 的页面，不算同一个页面。
5. 检查每个主机上每个页面（各路由的外壳和清单里的每个 `.html`）响应头里的 CSP。没有 CSP 响应头的页面算失败。普通页面上，`script-src`、`script-src-elem`、`script-src-attr`（以及兜底的 `default-src`）只许 `'self'`、`'none'` 和这些页面自己内联脚本的哈希；`frame-ancestors` 必须有，且只许 `'none'` 或 `'self'`（别的网站不能把页面框进去）；`object-src`（没有时看 `default-src`）只许 `'none'` 或 `'self'`。`/plugin-frame.html` 走单独的沙箱检查：必须带不含 `allow-same-origin` 的 `sandbox`、`connect-src 'none'`（或 `default-src 'none'`）、`object-src 'none'`（或 `default-src 'none'`），且 `frame-ancestors` 只许 `'self'` 或 `'none'`。一个响应头里有几条策略时，每条都生效，所以每一项有一条策略够严就行。各主机的 CSP 各不相同（`connect-src` 写的是自己的主机），所以每个主机单独检查。
6. 读清单里那份 `sw.js` 的完整性表（[下文](#service-worker-的缓存)），它必须与清单逐项一致：`assets/` 下的每个文件和它的 sha256，不多不少，外壳是 `index.html` 的 sha256，离线外壳允许的内联脚本正是 `index.html` 自己的。没有这张表的 `sw.js`（早于这项检查的构建）也算失败：它的缓存不经核对就交给页面。`/sw.js` 还按浏览器检查更新时的样子（带 `Service-Worker: script`）再取一次。不放应用的主机（应用搬到 `my.` 之后的 droppen.app，以及 `www`）在 `/sw.js` 给的是「退役 Worker」：清空这个源的缓存、注销自己，别的什么都不碰（[下文](#service-worker-的缓存)）。脚本只接受与它内置的那段代码逐字节相同的退役 Worker，别的都算失败。

**站点主机（`www.droppen.app`）没有外壳。** 它的每个公开页面是一个单独的文件，构建时就画好（§3「站点主机的页面」），清单把这些文件列在 `site` 里。清单有 `site` 时，`www.droppen.app` 总按站点主机检查，`my.droppen.app` 总按应用的主机检查，不看它们自己给出什么；别的主机先取一次 `/`，给出的是 `site` 里的首页才按站点主机检查。检查的东西换成这些，同样逐字节比较，标记和 CSP 的规则（第 4、5 步）对每一页都一样：

- 清单里的每个文件，`site` 里有同名的用 `site` 的那份；`/sw.js` 必须是退役 Worker；
- 每个页面在它自己的地址上（`/`、`/download`、`/pricing` 等，页面名单就是清单里的 `.html`）。页面的文件名（`/download.html`）只许给出这一页，或者重定向到**同一主机**上它自己的地址，而那里给出的正是证过的这一页；
- 一个当场随机生成、不可能存在的地址，必须是状态码 `404`，内容是证过的 `404.html`：给 `200`、给别的内容都算失败；
- 应用的路由 `/link`、`/signin`、`/sessions`、`/move` 必须重定向到这次也在检查的另一个主机上的同一路径，而且那个主机要自己给出它（`200`）：自己给出内容、给 `404`，或者那边不存在、又转走、又转回来，都算失败。所以 `www` 要和 `my` 在同一次运行里检查；
- 只有这几条路由可以送去别的主机。页面、文件和不存在的地址都是站点主机自己的，重定向到哪个主机都算失败。

清单里没有 `site` 的发版（有这几页之前的）对不上这样的主机，判失败。

结果是每个主机一个 `PASS` 或 `FAIL`，并列出不同的文件。退出码：0 全部通过，1 有主机不通过，2 有主机没能检查（网络、参数）、其余都通过。

### my. 和 www.：对照 main 的构建

两次发版之间，`my.droppen.app` 和 `www.droppen.app` 只能这样查：检出 Cloudflare 构建的那个 `main` 提交，做普通构建，写出清单，再拿它对照两个主机。

```sh
git clone https://github.com/getdroppen/droppen && cd droppen
git checkout <main 的提交>      # 刚克隆下来就是最新的 main，通常就是要的那个
# Node 用 .nvmrc 里的版本（如 nvm use），pnpm 用 package.json 里的 packageManager
pnpm install --frozen-lockfile --filter "@droppen/web..."
pnpm --filter @droppen/web build
DROPPEN_WEB_MODE=cloud DROPPEN_WEB_ROLE=site pnpm --filter @droppen/web build --outDir /tmp/droppen-site
node scripts/web-manifest.mjs web/dist --site /tmp/droppen-site --out main.json
node scripts/verify-web.mjs --site https://my.droppen.app --site https://www.droppen.app --manifest main.json
```

- **用干净的检出（下一节）。`web/dist` 是普通构建，不设 `DROPPEN_WEB_*`；`www` 自己的页面另做一次站点构建，用 `--site` 交给同一份清单。** `my` 的文件与普通构建的逐字节相同，只多了外壳上的标记（脚本剥掉它）和不在清单 `files` 里的 `_headers`、`.well-known/droppen-hub`（§3）；`www` 与普通构建不同和多出的文件（页面、`assets/site-*`、`.well-known/droppen-hub` 等）都列在清单的 `site` 里，只有托管自己读的 `_headers`、`_redirects` 和退役的 `sw.js` 不列，所以一份清单对照两个主机。`www` 的 `/sw.js` 是退役 Worker，脚本按它内置的那段代码核对。
- **要的是 Cloudflare 构建的那个提交。** 两个主机不说是哪个，通常是 `main` 的最新提交。对不上时，可能是刚合并了新提交、部署还没换完（两个主机可能一个已换、一个还没换）：过几分钟用新的 `main` 再查，或用前一个提交查。
- **这份清单没有证明。** `PASS` 说明两个主机给出的正是你从这个提交构建的字节；可信程度来自你自己的检出和构建，不来自 GitHub Actions。

### 不信 CI，自己重建

```sh
git clone https://github.com/getdroppen/droppen && cd droppen
git checkout <站点报告的提交或发版标签>
# Node 用 .nvmrc 里的版本（如 nvm use），pnpm 用 package.json 里的 packageManager
pnpm install --frozen-lockfile --filter "@droppen/web..."
pnpm --filter @droppen/web build
node scripts/web-manifest.mjs web/dist --out mine.json
node scripts/verify-web.mjs --manifest mine.json
```

要用干净的检出：`web/` 下多出的文件会被 Tailwind 扫到，改变 CSS。拿自己的构建对照发版清单：`node scripts/web-manifest.mjs web/dist --check web-manifest.json`，站点构建一起对照就加 `--site <目录>`。

不用 Node 也能算摘要：

```sh
cd web/dist && find . -type f | sed 's|^\./||' | LC_ALL=C sort | xargs sha256sum | sha256sum
```

## 3. 怎么做到的

**可复现构建。** Node 钉在 `.nvmrc`（22.23.3），Hub 的镜像构建网页时用同一版本；pnpm 是 `packageManager` 里的 10.6.3；依赖由 `pnpm-lock.yaml` 钉死。网页构建本身不带任何插件：插件按实例在运行时安装，由该实例自己的服务器提供（[plugins/runtime.md](plugins/runtime.md)）。构建产物里没有时间戳和本机路径；发版和 CI 仍设 `SOURCE_DATE_EPOCH`（提交时间），留给以后读时间的工具。

**云构建（静态下发）。** 默认的 `pnpm --filter @droppen/web build` 不设任何变量，产物就是证过的这一份：没有标记，没有云文件。要交给静态托管（Cloudflare Pages 一类）时设 `DROPPEN_WEB_MODE=cloud`，它在同一个产物上再加三样东西：`index.html` 的 `<head>` 后面写上指向规范服务源的 `droppen-hub` 标记（默认 `wss://api.droppen.app`；还没切换的 Hub 仍写 `rh-hub`，这一版两个都认），`dist/.well-known/droppen-hub`（`{origin, app, site}`，与 Hub 的回答同形），以及 `dist/_headers`（CSP、`Permissions-Policy`、`Referrer-Policy`、HSTS）。CSP 里内联脚本的哈希用的就是 Service Worker 表里那套例程；标记在 `sw.js` 的完整性表写好之后才写进外壳，所以外壳的 sha256 仍是加标记之前的那一份。`sw.js` 也是证过的那一份，逐字节相同：每次构建的 Worker 都在自己的源码里写着 droppen.app 的规范服务源（`CANONICAL_HUB`，即 `wss://api.droppen.app`），接受指向它的标记（[下文](#service-worker-的缓存)），云构建不必往里填任何东西。只有把 `DROPPEN_WEB_HUB_ORIGIN` 设成别的服务源时，构建才把它写进 `sw.js` 的 `HUB_ORIGIN`，那个 Worker 也接受它：这样的构建照常工作，只是 `sw.js` 与发版清单里的不同，对不上清单（别的文件不受影响）。`DROPPEN_WEB_ROLE=app|site`（默认 `app`）说明这份 dist 部署在哪一类主机上：`app`（`my.`）允许本站 WebAuthn、可框 Turnstile、跨源调用 API 与中继；`site`（`www.`、apex）一律 `=()`、`frame-src 'none'`，`connect-src` 只有本站和 API 的 `https://` origin（公开页面要问最新发版、加入候补名单，apex 上的迁移提示要用 `/v1/me` 和 `/v1/logout`；不连 socket，也不连中继）。`app` 的其余文件与普通构建逐字节相同；`site` 多出自己的页面（下一段），`sw.js` 是退役 Worker（[下文](#service-worker-的缓存)）。云构建不写 `/.well-known/droppen-build`（那是 Hub 的回答），所以静态主机不说自己是哪个构建，验证脚本按给它的清单核对（默认是最新发版的，两次发版之间用自己构建的，§2），标记剥掉、清单外的文件不看。主机、应用与站点、Turnstile、中继的 origin 都能用 `DROPPEN_WEB_*` 变量改，默认即 droppen.app 的值；不设 `DROPPEN_WEB_MODE=cloud` 时它们一概不参与，自建服务器与公开分发不受影响。

**站点主机的页面。** `DROPPEN_WEB_ROLE=site` 在云构建之后再加一步（`web/build/site-build.ts`）：在 Node 里把 6 个公开页面（`/`、`/download`、`/pricing`、`/security`、`/privacy`、`/terms`）各画成一个 HTML 文件，用的是浏览器里同一套 React 组件，语言是英文，各有自己的标题、描述、`og:url` 和 canonical（标题和描述只写在页面自己的 `usePageMeta` 里）；另有一套只含公开页面的脚本 `assets/site-*`、`404.html`、`sitemap.xml`、带 `Sitemap:` 一行的 `robots.txt`，以及静态托管读的 `_redirects`（应用的路径去 `my.` 的同一路径，斜杠结尾的页面地址仍是那一页）。普通构建的其余文件都还在，逐字节不变：这一步只加文件，只换掉 `index.html`、`robots.txt`、`sw.js`、`_headers`，遇到同名而内容不同的资源就让构建失败。

页面里取决于读者的部分（主题按钮、是否减少动画、按系统给的下载方式）每种都画一份，`<head>` 里的一小段内联脚本（`web/src/site/boot.ts`）在绘制之前选出这位读者的那份；构建时逐一核对，每种读者剩下的都正好等于单独为他画的那一页，对不上就让构建失败。英文读者的页面由 React 原地接管；别的语言在自己的翻译到齐之前什么也不显示，与从外壳打开时一样。内联脚本只有两段，每一页都相同，哈希写在 `_headers` 的 CSP 里；CSP 没有放宽。

画的时候不读构建机器的时间、语言和时区，所以同一份源码给出同样的字节，`site` 的文件与别的文件一样可以逐字节核对。

CI 的 `web-reproducible` 任务每次都检查：两个全新检出放在不同目录、不同时区分别构建，`web/dist` 必须逐字节相同，站点构建也是。Hub 的镜像用同样的命令构建同一份网页，构建出的字节要与发版清单相同（这项检查在 Hub 的仓库里）。`web-reproducible-macos` 再在 macOS 上把普通构建和站点构建各做一次，必须与 Linux 的清单相同；macOS 的 runner 在高峰时段常常排不上，所以它不在每个 PR 上跑，而是在 `macos-nightly.yml` 里每天在 main 上跑一次，也可以手动在任一分支上跑（`gh workflow run macos-nightly.yml --ref <分支>`）。发版本身不在 macOS 上构建网页：`release.yml` 的 `meta` 任务查发版的那个提交上 `web-reproducible-macos` 最新的结果。失败了，或者问不到 GitHub，发版就停；这个提交还没有结果时，发版可以继续，但会警告批准的人（候选版本完全不查，§4）。验证脚本自己的测试（`node --test scripts/verify-web.test.mjs`）也在这个任务里跑。

**清单。** 每次发版，`release.yml` 的 `web` 任务在 Linux 上按 Hub 镜像构建网页时同样的命令构建一次，站点构建也在这里做。构建二进制的任务内嵌的就是这份构建；`stage` 任务里的 `scripts/release-public.sh` 不再构建，直接用 `scripts/web-manifest.mjs` 从同一份文件写出 `web-manifest.json`。这些任务都先核对这份构建的 SHA-256 与 `web` 任务报告的相同才使用，所以清单列的就是二进制内嵌的那份网页（[`docs/releasing.md`](releasing.md)）：

- `files`：每个文件的路径、大小、sha256；
- `digest`：构建摘要。每个文件一行 `<sha256>  <路径>\n`（即 `sha256sum` 的输出），按路径逐字节排序，整体再取 sha256；
- `site`：站点构建里普通构建没有、或与它不同的文件，同样是路径、大小、sha256，加上它们自己的 `digest`；页面按去掉标记之后的字节算。`sw.js`（必须是退役 Worker）和没有地址能取到的 `_headers`、`_redirects` 不列：脚本检查的是它们的效果（每一页的 CSP、应用路由的重定向）。它和 `files` 在同一个文件里，所以由同一份证明覆盖；`digest` 仍只算 `files`，Hub 报告的摘要和旧清单都不受影响；
- `commit`、`ref`、`repository`，以及构建输入：Node 和 pnpm 版本、`SOURCE_DATE_EPOCH`、`.nvmrc`、`package.json`、`pnpm-lock.yaml` 的哈希。

签名与构建分开。构建任务要跑依赖代码（安装、vite、cargo），所以没有签名权限（没有 `id-token`），也拿不到任何密钥。签发证明和发布都在 `publish` 任务里完成，只在真正发布 `v*` 标签时运行（试运行不生成证明），不持有密钥或 environment，不装依赖、不编译，也不运行任何构建出来的程序，构建产物都先按产出它的任务给的 sha256 核对：它用 GitHub 自己的 `actions/attest-build-provenance` 为发版的每个文件（清单也在内）生成 SLSA 构建来源证明，再为清单单独生成一份，然后把清单和这份 bundle（`web-manifest.sigstore.json`）连同发版的其他文件一起发布到本仓库同一标签的 GitHub Release 上。这样任何构建期依赖都拿不到能签证明的 OIDC 令牌。证明把清单绑定到这个仓库、`release.yml` 和发版标签。

**Hub 报告自己跑的构建。** Hub 启动时对它加载的文件（外壳取加标记之前的原样）算同一个摘要，在 `GET /.well-known/droppen-build` 返回 `{commit, web: {digest, files}}`（`docs/hub-api/http.md`）。这里的身份是**网页构建**的身份：提交是网页从 `getdroppen/droppen` 的哪个提交构建的，不是 Hub 自己那个私有仓库的提交。发版提交通常只改 Cargo 版本号，所以 Hub 部署的提交与发版标签不同也没关系：验证按摘要找清单，不按提交。

### Service Worker 的缓存

网页带的 Service Worker（`web/public/sw.js`）把 `/assets/` 下的文件存进浏览器的缓存，以后先用缓存。这是一个能留下来的入口：页面里的脚本能写 Cache Storage，一次恶意投递就能在那里放下改过的资源；Vite 的文件名只随内容变，很少变的块（如 `vendor`）名字一直不变，之后干净的发版也不会把它换掉。

所以构建时（`web/build/service-worker.ts`）把 `assets/` 下每个文件的 sha256、外壳 `index.html` 的 sha256 和外壳内联脚本的 CSP 哈希写进 `sw.js` 自己（`INTEGRITY`、`SHELL_SHA256`、`SHELL_SCRIPTS`）。Worker 只信自己脚本里的这张表，不信缓存里的任何东西：

- 资源只在这些条件都满足时才写进缓存：请求的是它自己的地址（本站、不带查询串、表里列出的路径）；回答是完整的 `200`，没有经过重定向，最终地址还是它；`Content-Type` 与它的种类相符（`.js` 必须是 JavaScript 类型，`.css` 必须是 `text/css`，见 `sw.js` 的 `ASSET_KINDS`）；字节与表里的 sha256 相同。写进去的是用这些字节和这个类型重新构造的响应，原响应的其它头（`Vary`、`Content-Encoding` 等）不带进去；它存在 Worker 自己的请求下（带 `X-Droppen-Copy: 1` 头），响应另带一个只看这个头的 `Vary`。别的方式存下的副本（旧 Worker 或页面写的）的请求都没有这个头，所以按它们自己的请求删除时，永远删不到 Worker 的那份。每次从缓存取出都按同一套规则重新检查。同一地址在缓存里可能按不同的 `Vary` 存着几份（WebKit 会，Chromium 每个地址只留一份），每一份都看，用第一份对得上的；它若不是 Worker 这样存的，或旁边还有别的副本，就先按 Worker 的方式写入重新构造的那份，回读确认它在、字节也对，再按每一份别的副本自己的请求逐个删掉。写不进去（比如配额不足）或回读不对，就什么都不删，缓存里那份对的照旧留着，核对过的那份照样交给页面。一份都对不上，别的方式存下的副本就按各自的请求逐个删掉，再看一遍缓存，没有对的才改从网络取；不按地址一次全删，因为看过之后 Worker 可能已经为别的请求存下了对的那份。Worker 自己请求下那份不对的留着，等对的那份写在它上面。
- 从网络取到的对不上，就绕过浏览器的 HTTP 缓存（`/assets/` 在那里一年不过期）再取一次；还对不上就拒绝（`502`），不交给页面，也不缓存；对得上的照样交给页面，存不进缓存（配额不足）也一样。除完整的 `200` 外，任何成功状态（如 `203`、`206`）都算对不上；只有不成功的回答（如真实的 `404`）原样交给页面，也不缓存。表里没有的资源（Worker 还是旧版、页面已是新发版时）和带查询串的请求直接走网络，不缓存。
- 每个构建用自己的缓存 `droppen-sw-v1-<BUILD>`。`BUILD` 由构建最后写进 `sw.js`：其它表都填好之后，`sw.js` 全文 sha256 的前 16 位十六进制。装新版本因此从不碰正在管事的 Worker 离线时要用的缓存。
- 安装要么全成，要么不算：先取 `/sessions` 的外壳（必须是这次构建的；有没有 Hub 的标记决定要不要连云端应用的块），再取启动要的全部资源（`PRECACHE`，Hub 下发的页面还有 `PRECACHE_CLOUD`，以及这个浏览器显示的语言的翻译块）。发版没改的资源先从之前的缓存里拿，同样逐项核对；其余从网络取。最后去掉安装中标记，再按名字重新打开自己的缓存回读：外壳必须还是刚取到的那份（字节相同，有没有标记也相同），启动要的一项不少，才 `skipWaiting()`。缓存若中途被删，按名字打开的就是一个新的空缓存，既没有标记可去，也没有装进去的东西，这两步都会失败。中途断网、取到的不是这次构建的、缓存被删、外壳被改写或配额不足，安装都失败：删掉它自己建的缓存，把配额还回去，之前的 Worker 照旧管事，它的缓存原样不动；浏览器下次检查更新时（导航，或 `sw-register.ts` 回到前台时的 `update()`）再装。
- 安装从不删除别的正式缓存。每次安装都先在要填的缓存上写一个安装中标记（`/__droppen-sw/installing`），回读之前去掉；建缓存和写标记都在失败回滚的范围里。安装失败时只删它自己建的缓存：之前没有的，或是带着标记、或是空的（之前装这个构建的 Worker 中途停下留下的）。之前就有、里面有东西又没有标记的同一构建缓存，失败时保留这个缓存，只去掉标记：原有的内容留着，这次安装已经写进去的（外壳、资源）也可能留下，不回滚成原样。这样的缓存不是正在管事的 Worker 要用的（同一构建的 Worker 在管事时，浏览器不会再装一个字节相同的），从里面取用时仍逐项核对。写了记录之后才失败的（去标记或回读时），记录也留在这个缓存里：之前记下它的激活看到最后装它的已换了一次安装，就不删它，要等之后的安装记下它、由那次的激活删掉，其间多占一份空间；正在管事的 Worker 不受影响。同一作用域的安装一次只跑一个，所以安装开始时还带着标记的缓存，不论哪一代，都是之前的安装中途停下留下的，这时删掉。没有这个标记的缓存，不管里面有什么、缺什么，安装一律不碰：那可能就是正在管事的 Worker 离线时要用的。
- 只有激活会删旧缓存，而且只删它的安装开始时就有、之后又没被别的安装重新装过的那些。每次安装都在自己的缓存里留一份记录（`/__droppen-sw/before`，填完、去掉标记之前最后写，所以在写记录之前失败的安装不留自己的记录）：这次安装自己的随机标识，以及安装开始时别的每个缓存的名字和最后装它的那次安装的标识（没有记录的记为空）。本次安装开始之后才建的缓存（之后发版正在装或刚装好的，不论 `CACHE` 是哪一代）因此不在其中；这份记录丢了，就一个都不删。激活先确认自己的缓存里有这次构建的外壳（字节和有没有标记都要对）和完整的启动集，缺的从之前的缓存或网络补上。只有备齐了，才处理名单上的缓存：此刻带着安装中标记的，或最后装它的已不是记下的那次安装的（之后又被安装接手、重新装好了，比如站点回滚后重新装回的旧构建），或记录读不出来、说不清最后是谁装的，都跳过（安装开始时记录就读不出来的缓存，也不记进名单）；其余的，先把这次构建仍列出的资源（只按它们自己的地址，逐项核对）搬过来，删之前再这样看一遍，没变才删。然后删掉自己缓存里表里没有、或字节对不上的每一项；安装的记录留着，它说明这个缓存是哪次安装装的。备不齐（比如激活时离线），旧缓存全部留着，Worker 照样接管页面。之后联网导航拿到这次构建的外壳时，按这份外壳的模式（有没有 Hub 的标记）对照它的完整启动集（`PRECACHE`、Hub 页面的 `PRECACHE_CLOUD`、显示的语言的翻译块），只补自己缓存里缺的，并记住已经对哪种模式备齐；同一构建换了模式（如本机→云端），就再对照一次。导航从不删别的缓存（那可能是之后发版刚装好的），旧缓存要等下一次激活才删，其间两份同时占着空间。
- 离线外壳同样只在核对通过时保存和使用：它要么没有 Hub 的标记，要么只有一个，紧跟在 `<head>` 后面，指向本站自己的 Hub（`https` 上是 `wss://<本站主机>`，`http` 上是 `ws://`）或 droppen.app 的规范服务源 `wss://api.droppen.app`（指向别的服务源的云构建，还有它写进 `sw.js` 的那一个），与验证脚本的规则相同；去掉后是这次构建的 `index.html`，才保存，才在离线时使用。标记指向别的 Hub 的外壳会去那里登录、把一切发过去，所以不算。
- 规范服务源写在每次构建的 `sw.js` 源码里（`CANONICAL_HUB`），是 Worker 自己的字节，从不在运行时从网络或缓存读取：Worker 信哪些标记，仍只由它自己的字节决定，云构建和普通构建的 `sw.js` 因此逐字节相同。每个构建都接受它，并没有多信任谁：带这个标记的外壳仍须逐字节是这次构建的 `index.html`，这个标记最多只能让页面连到 droppen.app 自己的 Hub，不能连到别人的。
- 离线时交给页面的外壳用 Worker 自己设的响应头，不用缓存里的（页面能连头一起写进缓存）：`Content-Security-Policy` 与 Hub 给外壳的相同——脚本只许本站文件和外壳自己的内联脚本（按 `SHELL_SCRIPTS` 的哈希）——只有一处不同：中继的 origin 由 Hub 在每个响应里列出，离线的 Worker 不知道，所以 `connect-src` 用 `https:` 和 `wss:` 代替，好让离线打开、之后恢复联网的页面还连得上中继；能运行什么（`script-src`）与 Hub 的完全相同。另有 `X-Content-Type-Options: nosniff`、`Referrer-Policy: no-referrer` 和 Hub 的 `Permissions-Policy`。没有标记的外壳（本机服务器的）用同一策略，`connect-src` 只有本站，允许本站框住它。
- 每次发版这张表都变，`sw.js` 的字节（连同 `BUILD`）随之改变，浏览器就会装上新的 Worker：`sw-register.ts` 每次回到前台都调用 `update()`，浏览器自己也至少每 24 小时检查一次 `sw.js`（取它时不经 HTTP 缓存）。

`scripts/web-manifest.mjs` 不为表与文件不符的构建写清单（`--check` 也会报告），`verify-web.mjs` 拿这张表对照证明过的清单。

代价：以前缓存会把旧构建的懒加载块再留一周，好让还开着旧版本的标签页继续用。这些块不在新表里，无法核对，现在新 Worker 备齐、删掉之前的缓存时就不再保留；旧标签页之后要用的块改从网络取，Hub 已不提供时就加载失败，刷新页面即可。

**能力边界。** 已经装好、还没激活的版本，若在离线期间被外部（页面脚本、浏览器清理存储）定向删掉它独有的文件，激活时既无法从旧缓存补（那些文件旧缓存里没有），也无法从网络补：它照样接管页面，离线启动可能失败，要等下次联网导航把自己的缓存补齐。Worker 不为此另存一份备份，那会让每次发版占用的空间翻倍。Cache Storage 也没有原子的「看过就删」：激活删之前最后一次看过名单上某个缓存（没有标记，最后装它的仍是记下的那次安装），到删掉它的那一刻之间，若恰好有安装接手它（重新装回的旧构建），它仍会被删。那次安装回读时发现缺了东西就失败，下次再装，管事的 Worker 不受影响；若删在它回读通过之后，它接管时自己的缓存是空的，要由它的激活或之后的联网导航补齐，在那之前离线启动可能失败。

**紧急开关。** 怀疑缓存被投毒，或缓存逻辑本身出了错：改掉 `web/public/sw.js` 里的 `CACHE`（如 `droppen-sw-v1` → `droppen-sw-v2`）并发版。新 Worker 不从之前的任何缓存拿东西：以前各构建的 `droppen-sw-v1-…`、各构建共用过的 `droppen-sw-v1`、更早的 `rh-sw-v1` 都不碰（`rh-sw-v1` 只在 `CACHE` 还是 `droppen-sw-v1` 时才算上一代）。它安装所需全部从网络取，所以离线时装不上，旧 Worker 继续管事，等联网再装；装好、激活、备齐后删掉所有别的缓存，从干净的缓存开始。它只隔离 Cache Storage，管不到浏览器的 HTTP 缓存：那里的副本照样逐项核对，不对就绕过它从网络再取。它管不到的：已经在运行被篡改代码的页面（要等它关掉或刷新）；还没取到新 `sw.js` 的浏览器（浏览器在页面导航时检查 `sw.js` 有没有变，`sw-register.ts` 每次回到前台也调用 `update()`；没再打开过这个网站的浏览器就一直没换）；恶意代码写进 IndexedDB、localStorage 的东西（那要在浏览器设置里清除这个网站的数据）。

**不放应用的主机上的 Worker。** 应用搬到 `my.droppen.app` 之后，droppen.app 和 `www.droppen.app` 上不再有应用，但浏览器里可能还注册着以前的 `/sw.js`，它会在离线时继续拿出缓存的旧外壳。这两个主机对 `/sw.js`（以及任何 Worker 请求）回一段「退役 Worker」：装上后清空这个源的所有缓存并注销自己。它不碰 IndexedDB 和 localStorage：这台浏览器的设备钥还要从那里搬到 `my.`。`verify-web.mjs` 内置这段代码（`RETIRING_WORKER`），只接受与它逐字节相同的回答。

**别的地址上的 Worker。** 一次恶意投递还可以从别的地址（如 `/x.js`）为 `/` 注册一个 Worker，替掉 `/sw.js` 的注册。以前诚实的 Hub 对那个地址回 HTML 外壳，浏览器的更新检查因 MIME 类型失败，就一直留着旧 Worker，改 `CACHE` 也换不掉它。现在 Droppen Hub 对带 `Service-Worker: script` 请求头、路径不是 `/sw.js` 的请求，回一段小 Worker（`text/javascript`，`no-store`）：它装上后清空本站所有缓存并注销自己，页面下次加载时再注册 `/sw.js`。本机 `droppen` 服务器也这样回答（`crates/droppen-server/src/static_files.rs`）。

## 4. 现状和剩下的风险

- **v0.2.127 之前的发版没有证明。** 它们在发版用的 Mac 上构建，私有仓库也用不了构建证明，所以只附了未证明的 `web-manifest.json`；从 v0.2.127 起，每次发版都由 `release.yml` 构建并证明。对照更早的发版要加 `--allow-unattested`，或者拿自己重建的清单来比（`--manifest`）。
- **Hub 可能跑着没发过版的网页。** Hub 由运营者手动从选定的提交部署，`/.well-known/droppen-build` 报告的就是这个提交；它不一定是发版标签。如果这个提交里 `web/` 有还没发版的改动，站点的摘要就不在任何发版里，验证会失败。这时按站点报告的提交自己重建。只从发版标签部署 Hub 能彻底避免这种情况。
- **`my.` 和 `www.` 通常跑着没发过版的网页。** 它们从 `main` 部署（§1），两次发版之间只能对照自己构建的清单（§2），那份清单没有证明。它们也不说自己跑的是哪个提交，所以对不上时，要先排除部署还没换完，才能说它们给的不是 `main` 的构建。
- **发版不一定与 macOS 上的构建比过。** 清单和二进制内嵌的网页来自 Linux 上的同一次构建。macOS 上能不能构建出同样的字节，由每天的 `web-reproducible-macos` 检查，不是每次发版都查（§3）：发版的提交还没有结果时，由批准的人决定是否继续发；候选版本从来不查。要对某一次发版确认这一点，可以自己在 macOS 上重建来比（§2）。
- **只核对列出的文件。** Hub 可以多放别的路径，但开源代码不会去加载它们，除非外壳或已核对的 JS 引用。外壳只抽查了七个路由；Hub 理论上能在别的路由上给出不同的外壳。站点主机上不存在的地址也只抽查一个随机的，应用的路由只查四个。
- **只核对检查的主机。** 不给 `--site` 时是 droppen.app 的三个主机。别的主机（如中继）不下发这份网页，不在检查之内。
- **CSP 只检查脚本来源、`frame-ancestors` 和 `object-src`（`/plugin-frame.html` 另查沙箱规则）。** 其它指令（`connect-src`、`style-src` 等）和别的响应头不在证明范围内。普通构建的 CSP 是 Hub 在响应头里给的，不在构建产物里（静态下发的云构建把同一份策略写进 `_headers`，但静态托管是否照发、发成什么样，只有站点当场给的响应头能说明）：验证脚本只能说明它拿到的那几次响应带着这样的 CSP。浏览器第一次打开、Service Worker 还没接管页面时，页面的 CSP 就是 Hub 当时给的那一个；之后离线外壳的 CSP 由 Worker 自己设（§3）。
- **刚发版、Hub 还没重新部署时，默认检查会失败。** 发版之后到 Hub 换上新构建之前，`droppen.app` 给的是上一次发版的构建，不是最新发版的，默认检查判失败。这时用 `--allow-older`，或 `--release <上一个标签>` 检查它确实是那次发版的构建。
- **信任链的其余部分：** GitHub Actions、npm 注册表（锁文件带完整性哈希）、Node 镜像。可复现构建让人可以不信 CI，自己重建来比。

## 5. 以后

浏览器扩展在每次加载时核对；独立的静态源加版本化的不可变 URL；把各次检查的结果记到公开日志里；本机界面作为默认入口；签名的手机应用。签名并公证的 macOS 桌面应用与 Linux 桌面应用已经有了（§1）。
