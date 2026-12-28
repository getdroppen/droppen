import { columnOf, registerCopy, type CopyBundle, type CopyRow } from "./copy-table";
import { downloadJa, downloadZhCN, downloadZhTW } from "./download-copy";
import { pricingJa, pricingZhCN, pricingZhTW } from "./pricing-copy";

/**
 * The public pages' base table: the header, the footer, the shared links, the words
 * two pages both draw, and the landing page's own selling copy. Every public page
 * imports this module for those words, and the render tests read `landingBundles` as
 * all of them, so it carries the download and pricing tables too (they do not
 * register themselves).
 */
const LINES: readonly CopyRow[] = [
  ["Droppen relay", "Droppen 中继", "Droppen 中繼", "Droppen 中継"],
  ["Computer", "电脑", "電腦", "コンピュータ"],
  ["Phone", "手机", "手機", "スマートフォン"],

  ["Linux server", "Linux 服务器", "Linux 伺服器", "Linux サーバー"],

  [
    "Droppen — Drive Claude Code, Codex, and other coding agents from your phone",
    "Droppen — 用手机控制 Claude Code、Codex 和其他编程 Agent",
    "Droppen — 用手機控制 Claude Code、Codex 和其他程式開發 Agent",
    "Droppen — スマホから Claude Code や Codex などのコーディング Agent を動かす",
  ],
  [
    "Your agents keep running on your own Mac or Linux machine, headless servers included. Works in any browser, with API keys and custom gateways. End-to-end encrypted, with an open-source client.",
    "你的 Agent 仍在你自己的 Mac 或 Linux 电脑上运行，包括无界面的服务器。任何浏览器都能用，支持 API key 和自定义网关。端到端加密，客户端开源。",
    "你的 Agent 仍在你自己的 Mac 或 Linux 電腦上執行，包括無介面的伺服器。任何瀏覽器都能用，支援 API key 與自訂閘道。端對端加密，客戶端開源。",
    "あなたの Agent は自分の Mac や Linux マシン（画面のないサーバーを含む）上で動き続けます。どのブラウザからも使え、API キーやカスタムゲートウェイにも対応。エンドツーエンド暗号化、クライアントはオープンソース。",
  ],
  ["Site navigation", "网站导航", "網站導覽", "サイトナビゲーション"],
  ["Security", "安全", "安全", "セキュリティ"],
  ["Docs", "文档", "文件", "ドキュメント"],
  ["Client source code", "客户端源代码", "客戶端原始碼", "クライアントのソースコード"],
  ["Third-party notices", "第三方软件声明", "第三方軟體聲明", "サードパーティ通知"],
  ["How it works", "工作原理", "運作方式", "しくみ"],
  ["Open app", "打开应用", "打開應用", "アプリを開く"],
  ["Sign in", "登录", "登入", "ログイン"],
  ["Sign up", "注册", "註冊", "登録"],

  [
    "Drive Claude Code, Codex, and other coding agents from your phone.",
    "用手机控制 Claude Code、Codex 和其他编程 Agent。",
    "用手機控制 Claude Code、Codex 和其他程式開發 Agent。",
    "スマホから、Claude Code や Codex などのコーディング Agent を動かす。",
  ],
  [
    "Your agents keep running on your own Mac or Linux machine, headless servers included. Works in any browser, with API keys and custom gateways. End-to-end encrypted.",
    "你的 Agent 仍在你自己的 Mac 或 Linux 电脑上运行，包括无界面的服务器。任何浏览器都能用，支持 API key 和自定义网关。端到端加密。",
    "你的 Agent 仍在你自己的 Mac 或 Linux 電腦上執行，包括無介面的伺服器。任何瀏覽器都能用，支援 API key 與自訂閘道。端對端加密。",
    "あなたの Agent は自分の Mac や Linux マシン（画面のないサーバーを含む）上で動き続けます。どのブラウザからも使え、API キーやカスタムゲートウェイにも対応。エンドツーエンド暗号化。",
  ],
  ["and agents that speak ACP", "以及支持 ACP 的 Agent", "以及支援 ACP 的 Agent", "および ACP 対応の Agent"],
  ["Start free", "免费开始", "免費開始", "無料で始める"],
  ["Sign up on the web", "在网页上注册", "在網頁上註冊", "Web で登録"],
  ["Open web app", "打开网页版", "開啟網頁版", "Web アプリを開く"],
  ["Join the waitlist", "加入等候名单", "加入等候名單", "ウェイトリストに登録"],
  ["Run Droppen on a Linux server", "Linux 服务器上运行 Droppen", "在 Linux 伺服器上執行 Droppen", "Linux サーバーで Droppen を実行"],
  [
    "The install script asks you to set a local password for this computer's page (separate from a Droppen account).",
    "安装脚本会让你为这台电脑的本地页面设一个密码（只保护这台电脑上的 Droppen，和 Droppen 账号是两回事）。",
    "安裝腳本會讓你為這台電腦的本地頁面設一個密碼（只保護這台電腦上的 Droppen，和 Droppen 帳號是兩回事）。",
    "インストールスクリプトはこのコンピュータのローカルページ用パスワードの設定を求めます（Droppen アカウントとは別です）。",
  ],
  [
    "Linux desktop (AppImage and .deb):",
    "Linux 桌面版（AppImage 和 .deb）：",
    "Linux 桌面版（AppImage 與 .deb）：",
    "Linux デスクトップ版（AppImage・.deb）：",
  ],
  [
    "download from the latest release",
    "下载最新版本",
    "下載最新版本",
    "最新リリースをダウンロード",
  ],
  ["Invite-only for now: sign-up needs an invite code.", "目前邀请制，注册需要邀请码。", "目前採邀請制，註冊需要邀請碼。", "いまは招待制です。登録には招待コードが必要です。"],
  ["Sign-up is closed for now.", "目前暂停注册。", "目前暫停註冊。", "現在、新規登録を停止しています。"],
  [
    "Droppen on a Mac: a list of Claude Code and Codex sessions, and a session waiting for an answer",
    "Mac 上的 Droppen：Claude Code 和 Codex 的会话列表，以及一个等你回答的会话",
    "Mac 上的 Droppen：Claude Code 和 Codex 的工作階段清單，以及一個等你回答的工作階段",
    "Mac の Droppen：Claude Code と Codex のセッション一覧と、回答を待つセッション",
  ],
  [
    "Droppen with three panes: two sessions and a terminal",
    "Mac 上的 Droppen 分成三栏：两个会话和一个终端",
    "Mac 上的 Droppen 分成三欄：兩個工作階段和一個終端機",
    "Mac の Droppen を 3 ペインに：2 つのセッションとターミナル",
  ],
  [
    "Droppen on a phone: what needs you, and a session's question",
    "手机上的 Droppen：「需要你」清单，以及一个会话的提问",
    "手機上的 Droppen：「需要你」清單，以及一個工作階段的提問",
    "スマホの Droppen：「対応待ち」リストとセッションの質問",
  ],

  ["End-to-end encrypted", "端到端加密", "端對端加密", "エンドツーエンド暗号化"],
  ["Security and encryption", "安全与端到端加密", "安全與端對端加密", "セキュリティとエンドツーエンド暗号化"],
  [
    "Encrypted on your computer and decrypted only on your devices. Droppen Hub stores only encrypted copies. Droppen relays forward only encrypted data. Neither holds a key that can decrypt them.",
    "内容在你的电脑上加密，只在你的设备上解密。Droppen Hub 保存的只是加密副本，Droppen 中继转发的只是加密数据，两者都没有解密所需的密钥。",
    "內容在你的電腦上加密，只在你的裝置上解密。Droppen Hub 儲存的只是加密副本，Droppen 中繼轉送的只是加密資料，兩者都沒有解密所需的金鑰。",
    "暗号化はあなたのコンピュータで、復号はあなたのデバイスでだけ。Droppen Hub が保存するのは暗号化コピーだけ、Droppen 中継が転送するのは暗号化データだけで、どちらも復号に必要な鍵を持っていません。",
  ],
  ["Only devices you approve can join", "只有你批准的设备才能加入", "只有你核准的裝置才能加入", "加われるのは、承認したデバイスだけ"],
  [
    "A new phone or browser joins only when a device you already trust approves it, or with your recovery words, which take effect after 24 hours unless a trusted device approves or blocks them. Remove a lost device from another one: the keys it held are replaced, and it cannot read anything written once your computers have seen the removal.",
    "新手机或浏览器只能由已信任的设备批准加入，或使用你的恢复词加入（除非已信任的设备提前批准或阻止，否则恢复词会在 24 小时后生效）。设备丢失时，从另一台设备移除它：它拿到过的密钥都会换新，你的电脑看到这次移除后新写入的内容，它都无法读取。",
    "新手機或瀏覽器只能由已信任的裝置核准加入，或使用你的復原詞加入（除非已信任的裝置提前核准或阻擋，否則復原詞會在 24 小時後生效）。裝置遺失時，從另一台裝置移除它：它拿到過的金鑰都會換新，你的電腦看到這次移除後新寫入的內容，它都無法讀取。",
    "新しいスマホやブラウザは、信頼済みのデバイスが承認した場合か、リカバリーワードを使った場合にだけ参加できます（リカバリーワードは、信頼済みデバイスが承認または拒否しない限り 24 時間後に有効になります）。デバイスを紛失したら別のデバイスから削除してください。そのデバイスが持っていた鍵はすべて入れ替えられ、コンピュータがこの削除を確認したあとに書かれた内容は読めなくなります。",
  ],
  ["Open-source client", "客户端开源", "客戶端開源", "クライアントはオープンソース"],
  ["How the encryption works", "加密实现原理", "加密實現原理", "暗号化のしくみ"],
  [
    "The droppen command-line program, the desktop app and the web app are open source under AGPL-3.0. Droppen Hub is not open source.",
    "droppen 命令行程序、桌面应用和网页应用都是开源的，许可证是 AGPL-3.0。Droppen Hub 不开源。",
    "droppen 命令列程式、桌面應用程式和網頁應用程式都是開源的，授權條款是 AGPL-3.0。Droppen Hub 不開源。",
    "droppen コマンドラインプログラム、デスクトップアプリ、Web アプリは AGPL-3.0 のオープンソースです。Droppen Hub はオープンソースではありません。",
  ],


  ["How it connects", "连接方式", "連線方式", "接続方法"],
  ["Direct · {{ms}}", "直连 · {{ms}}", "直連 · {{ms}}", "直結 · {{ms}}"],
  ["Relay · {{ms}}", "中继 · {{ms}}", "中繼 · {{ms}}", "中継 · {{ms}}"],

  ["One list of what needs you", "需要你的会话汇总", "需要你的工作階段彙總", "対応待ちをひとつのリストに"],
  [
    "Sessions that are asking, unread or still running, from every computer, in one list. Open a computer to see all of its sessions.",
    "每台电脑上等你回应、未读或仍在运行的会话都会汇总到一张列表。点进一台电脑，可以查看它的全部会话。",
    "每台電腦上正在提問、未讀或仍在執行的工作階段都會彙總到同一份清單。點進一台電腦，可以查看它的全部工作階段。",
    "確認待ち、未読、実行中のセッションが、すべてのコンピュータからひとつのリストに集まります。コンピュータを開くと、その全セッションを確認できます。",
  ],
  ["Answer questions and approve actions", "实时审批与交互", "即時審批與互動", "リアルタイム承認と指示送信"],
  [
    "Add instructions while an agent works, or stop it. Claude Code asks before most commands, and can ask you questions; by default (acceptEdits), project file edits apply without asking — pick “default” to approve those too. Codex runs commands and edits in its workspace sandbox without asking, and only asks for some MCP tools. Other agents ask when they choose to.",
    "运行中随时补充指令或停止任务。Claude Code 在执行大多数命令前会询问，也会向你提问；默认模式（acceptEdits）下项目内改文件直接执行，改选「default」模式则会逐次询问。Codex 在工作区沙箱内直接执行命令和改文件，只对部分 MCP 工具询问。其他 Agent 按各自规则询问。",
    "執行中隨時補充指令或停止任務。Claude Code 在執行大多數指令前會詢問，也會向你提問；預設模式（acceptEdits）下專案內修改檔案直接套用，改選「default」模式則會逐次詢問。Codex 在工作區沙箱內直接執行指令與修改檔案，只對部分 MCP 工具詢問。其他 Agent 按各自規則詢問。",
    "作業中に追加指示を出したり停止したりできます。Claude Code はほとんどのコマンドの前に許可を求め、質問することもあります。既定（acceptEdits）ではプロジェクト内のファイル編集は確認なしで進み、「default」を選ぶと編集も確認します。Codex はワークスペースのサンドボックス内で確認せずに実行し、一部の MCP ツールだけ確認します。その他の Agent はそれぞれの判断で確認を求めます。",
  ],
  ["Start a session from your phone", "在手机上新建会话", "在手機上新增工作階段", "スマホからセッションを開始"],
  [
    "Pick an agent, choose a computer and a folder, attach screenshots, and start a task from your phone.",
    "选择 Agent、电脑和文件夹，附上截图，在手机上直接开始任务。",
    "選擇 Agent、電腦和資料夾，附上螢幕截圖，在手機上直接開始任務。",
    "Agent、コンピュータ、フォルダを選び、スクリーンショットを添付してスマホからタスクを始められます。",
  ],
  ["Browse files and terminals", "浏览文件与终端", "遠端檔案與終端機", "リモートファイルとターミナル"],
  [
    "Browse project folders on your computers, inspect code changes, and open a terminal on the computer, all from your phone's browser.",
    "在手机浏览器中浏览电脑上的项目文件夹、查看代码改动，并打开电脑上的终端。",
    "在手機瀏覽器中瀏覽電腦上的專案資料夾、查看程式碼變更，並開啟電腦上的終端機。",
    "スマホのブラウザから、コンピュータ上のプロジェクトフォルダを閲覧し、コード変更を確認し、コンピュータのターミナルを開けます。",
  ],
  ["Scheduled tasks", "定时任务", "排程任務", "定時実行"],
  [
    "Set a schedule on a computer to run agent workflows, tests, or daily maintenance.",
    "在电脑上设置定时任务，按计划运行 Agent 工作流、测试或日常维护。",
    "在電腦上設定排程任務，按計畫執行 Agent 工作流程、測試或日常維護。",
    "コンピュータにスケジュールを設定し、Agent ワークフロー、テスト、日常メンテナンスを定期的に実行できます。",
  ],

  [
    "Droppen is in beta. Its encryption design has had internal security reviews, not an external audit. In a browser you trust the page code as it was loaded that time: that code can use your private keys, and could copy them out.",
    "Droppen 目前是测试版。加密设计经过了内部安全评审，还没有做过外部审计。在浏览器里使用时，你需要信任当次加载的页面代码：这份代码能使用你的私钥，也能把它们复制出去。",
    "Droppen 目前是測試版。加密設計經過內部安全審查，還沒有做過外部稽核。在瀏覽器裡使用時，你需要信任當次載入的頁面程式碼：這份程式碼能使用你的私密金鑰，也能把它們複製出去。",
    "Droppen はベータ版です。暗号設計は社内のセキュリティレビューを受けていますが、外部監査はまだです。ブラウザで使う場合は、そのとき読み込んだページのコードを信頼することになります。そのコードは秘密鍵を使えるうえ、持ち出すこともできます。",
  ],

  [
    "Start free. Then install Droppen on your computer.",
    "免费开始，再在电脑上安装 Droppen。",
    "免費開始，再在電腦上安裝 Droppen。",
    "まず無料で始めて、コンピュータに Droppen をインストールします。",
  ],
  [
    "The desktop app creates its own local login automatically and does not ask you to set a local password. A command-line install asks you to set a local password for that computer's page, separate from your Droppen account.",
    "桌面应用会自动创建本地登录，不会让你设本地密码。命令行安装会让你为那台电脑的本地页面设一个密码，它只保护那台电脑上的 Droppen，和 Droppen 账号是两回事。",
    "桌面應用程式會自動建立本地登入，不會讓你設本地密碼。指令行安裝會讓你為那台電腦的本地頁面設一個密碼，它只保護那台電腦上的 Droppen，和 Droppen 帳號是兩回事。",
    "デスクトップアプリは独自のローカルログインを自動作成するため、ローカルパスワードの設定は求めません。コマンドラインでのインストールではそのコンピュータのローカルページ用パスワードの設定を求められますが、Droppen アカウントとは別です。",
  ],

  ["Choose a screen", "选择界面", "選擇介面", "画面を選ぶ"],
  ["Screen {{n}} of {{total}}", "第 {{n}} 个界面，共 {{total}} 个", "第 {{n}} 個介面，共 {{total}} 個", "{{total}} 画面中 {{n}} 画面目"],
  [
    "Screen {{n}} of {{total}}: {{title}}",
    "第 {{n}} 个界面，共 {{total}} 个：{{title}}",
    "第 {{n}} 個介面，共 {{total}} 個：{{title}}",
    "{{total}} 画面中 {{n}} 画面目：{{title}}",
  ],
  ["See what needs you, across computers.", "需要你的会话，跨电脑汇总。", "需要你的工作階段，跨電腦彙總。", "対応が必要なセッションを、すべてのコンピュータから一覧で。"],
  [
    "Connect Mac and Linux computers to one account. Sessions that are asking, unread, or still running appear together in one list. Open a computer to see all of its sessions.",
    "把多台 Mac 和 Linux 电脑接入同一个账号。等你回应、未读或仍在运行的会话会汇总在一张列表里；点进某台电脑可查看它的全部会话。",
    "將多台 Mac 與 Linux 電腦接入同一個帳號。正在提問、未讀或仍在執行的工作階段會彙總在同一份清單；點進某台電腦可查看它的全部工作階段。",
    "Mac や Linux コンピュータをひとつのアカウントに接続。確認待ち、未読、実行中のセッションがひとつのリストに集まります。各コンピュータを開くと、その全セッションを見られます。",
  ],
  ["Code on the left, terminal on the right.", "左边代码，右边终端。", "左邊程式碼，右邊終端機。", "左にコード、右にターミナル。"],
  [
    "Run an AI session and a terminal side by side. See code changes, test logs, and command output in one window. You do not have to switch applications.",
    "AI 会话与终端并排运行。在同一窗口查看代码改动、测试日志和命令输出，不必切换应用。",
    "AI 工作階段與終端機並排執行。在同一視窗查看程式碼變更、測試記錄與指令輸出，不必切換應用程式。",
    "AI セッションとターミナルを並べて実行。コード変更、テストログ、コマンド出力をひとつのウィンドウで確認でき、アプリを切り替える必要はありません。",
  ],
  ["Leave the computer, take over on your phone.", "离开电脑，在手机上接手。", "離開電腦，在手機上接手。", "コンピュータを離れて、スマホで引き継ぐ。"],
  [
    "Open {{app}} in a mobile browser. Sessions sync at once, and the ones waiting for you come first under “needs you”.",
    "在手机浏览器里打开 {{app}}。会话即时同步，等你处理的排在「需要你」的最前面。",
    "在手機瀏覽器裡開啟 {{app}}。工作階段即時同步，等你處理的排在「需要你」的最前面。",
    "スマホのブラウザで {{app}} を開くと、セッションがすぐに同期されます。あなたを待っているものは「対応待ち」の先頭に並びます。",
  ],
  ["What you can do from your phone.", "在手机上能做什么", "在手機上能做什麼", "スマートフォンでできること"],
  ["Read offline", "离线也能读", "離線也能讀", "オフラインでも読めます"],
  [
    "While your computer is online, it saves an encrypted copy of the recent sessions you started through Droppen to Droppen Hub, which has no key to open it. When the computer is off or offline, you can still read the last {{free}} days ({{pro}} on Pro) on your phone.",
    "电脑在线时，会把你最近通过 Droppen 开的会话加密后存一份到 Droppen Hub，Hub 没有打开它的钥匙。电脑关机或离线后，你仍可在手机上阅读最近 {{free}} 天（Pro 为 {{pro}} 天）的内容。",
    "電腦在線時，會把你最近透過 Droppen 開啟的工作階段加密後存一份到 Droppen Hub，Hub 沒有打開它的金鑰。電腦關機或離線後，你仍可在手機上閱讀最近 {{free}} 天（Pro 為 {{pro}} 天）的內容。",
    "コンピュータがオンラインの間、最近 Droppen から開始したセッションの暗号化コピーが Droppen Hub に保存されます。Hub はそれを開く鍵を持ちません。コンピュータの電源が切れたりオフラインになっても、直近 {{free}} 日間（Pro は {{pro}} 日間）の内容をスマホで読めます。",
  ],
  [
    "Connects through a relay at once, and switches to a direct path when your network allows.",
    "先通过中继立即连接，网络允许时自动切到直连。",
    "先透過中繼立即連線，網路允許時自動切到直連。",
    "まず中継ですぐに接続し、ネットワークが許せば直結に切り替えます。",
  ],
  ["End-to-end encryption", "端到端加密", "端對端加密", "エンドツーエンド暗号化"],
  ["Encryption", "加密", "加密", "暗号化"],
  ["Keys", "密钥", "金鑰", "鍵"],
  ["Local only", "仅本地", "僅本地", "ローカルのみ"],
  ["{{n}} devices that run AI", "{{n}} 台运行 AI 的设备", "{{n}} 台執行 AI 的裝置", "AI を動かすデバイス {{n}} 台"],
  [
    "{{devices}} devices, phones and browsers included",
    "共 {{devices}} 台设备（含手机和浏览器）",
    "共 {{devices}} 台裝置（含手機和瀏覽器）",
    "デバイス {{devices}} 台（スマホ・ブラウザを含む）",
  ],
  [
    "{{free}} days of offline access · {{gb}} GB relay",
    "{{free}} 天离线查看 · {{gb}} GB 中继流量",
    "{{free}} 天離線查看 · {{gb}} GB 中繼流量",
    "オフライン閲覧 {{free}} 日 · 中継 {{gb}} GB",
  ],
  [
    "{{pro}} devices that run AI · {{devices}} devices",
    "{{pro}} 台运行 AI 的设备 · 共 {{devices}} 台设备",
    "{{pro}} 台執行 AI 的裝置 · 共 {{devices}} 台裝置",
    "AI を動かすデバイス {{pro}} 台 · デバイス {{devices}} 台",
  ],
  [
    "{{pro}} days of offline access · {{gb}} GB relay",
    "{{pro}} 天离线查看 · {{gb}} GB 中继流量",
    "{{pro}} 天離線查看 · {{gb}} GB 中繼流量",
    "オフライン閲覧 {{pro}} 日 · 中継 {{gb}} GB",
  ],
  ["Compare all plans", "比较所有套餐", "比較所有套餐", "すべてのプランを比較"],
  ["USD / month", "美元 / 月", "美元 / 月", "USD / 月"],
  ["Not on sale yet", "尚未开售", "尚未開售", "まだ販売していません"],
  [
    "Extra relay traffic billed by use once Pro opens",
    "Pro 开放后，超出部分按用量计费",
    "Pro 開放後，超出部分按用量計費",
    "Pro の販売開始後、超過分は従量課金",
  ],
  ["Join the Pro waitlist", "加入 Pro 等候名单", "加入 Pro 等候名單", "Pro のウェイトリストに登録"],
  [
    "Planned yearly rate: ${{yearly}} a year, about {{saving}}% off · prices in US dollars",
    "计划年付价：${{yearly}} / 年，约省 {{saving}}% · 价格以美元计",
    "計畫年付價：${{yearly}} / 年，約省 {{saving}}% · 價格以美元計",
    "年額予定価格：${{yearly}} / 年（約 {{saving}}% お得）· 価格は米ドル",
  ],
  ["Do I have to keep my computer on?", "电脑需要一直开着吗？", "電腦需要一直開著嗎？", "コンピュータはつけっぱなしにする必要がありますか？"],
  [
    "The computer must stay on to run tasks. You do not need to stay at your desk: while the computer is offline, your phone can still read the last {{free}} days ({{pro}} on Pro) of synced sessions. Sending prompts and using the terminal resume when it reconnects.",
    "电脑需要保持开机才能运行任务。你不必守在电脑前：电脑离线时，手机仍可阅读最近 {{free}} 天（Pro 为 {{pro}} 天）已同步的会话。电脑重新联网后，可以继续发送指令和使用终端。",
    "電腦需要保持開機才能執行任務。你不必守在電腦前：電腦離線時，手機仍可閱讀最近 {{free}} 天（Pro 為 {{pro}} 天）已同步的工作階段。電腦重新連線後，可以繼續傳送指令和使用終端機。",
    "タスクを実行するには、コンピュータの電源を入れておく必要があります。デスクにいる必要はありません。コンピュータがオフラインでも、直近 {{free}} 日間（Pro は {{pro}} 日間）の同期済みセッションをスマホで読めます。プロンプトの送信とターミナルは、再接続すると再開できます。",
  ],
  ["Is there a Windows client?", "有 Windows 客户端吗？", "有 Windows 客戶端嗎？", "Windows クライアントはありますか？"],
  [
    "Droppen's web app runs in any Windows browser, but the AI must run on a Mac, Linux, or WSL 2 machine. A native Windows host client is planned.",
    "Droppen 网页端可在 Windows 浏览器中完整使用，但运行 AI 的电脑须为 Mac、Linux 或 WSL 2 环境。Windows 原生宿主客户端仍在规划中。",
    "Droppen 網頁端可在 Windows 瀏覽器中完整使用，但執行 AI 的電腦須為 Mac、Linux 或 WSL 2 環境。Windows 原生宿主客戶端仍在規劃中。",
    "Windows のブラウザから Droppen の Web アプリを利用できますが、AI は Mac、Linux、または WSL 2 上で動作する必要があります。Windows ネイティブホストは計画中です。",
  ],
  ["Will my code be uploaded?", "我的代码会上传吗？", "我的程式碼會上傳嗎？", "コードはアップロードされますか？"],
  [
    "Your repository is not uploaded. Your sessions are: once you sign in, the ones you started through Droppen, including recent ones from before you signed in, are encrypted on your computer and copied to Droppen Hub (along with your session list and device status, such as the device's name, system and versions, some settings, and your AI accounts' names, e-mail addresses and quotas) so your phone can read them while the computer is off. A copy holds your prompts, the agent's replies, command output, any file contents or diffs that appear, and the session's title and folder; interactive terminals are end-to-end encrypted too, but no copy of them is kept. It is kept for the last {{free}} days on Free, {{pro}} on Pro. Neither Droppen Hub nor the relays hold a key. There is currently no switch to turn this off: if you do not want a computer's sessions copied, do not add it to an account. To stop, open Settings → Access → Droppen → Disconnect this device on that computer, where you can also delete its encrypted copy on Droppen Hub. Without an account, Droppen contacts no Droppen service — though the desktop app checks GitHub for updates, and your agents still talk to their own providers.",
    "你的代码仓库不会被上传。你的会话记录会上传：登录后，经由 Droppen 启动的会话（包括登录前最近一段时间的会话）会在你的电脑上加密并复制到 Droppen Hub（连同会话列表和设备状态，例如设备名、系统和版本、部分设置，以及 AI 账号的名称、邮箱和额度），方便电脑离线时用手机阅读。副本包含你的提问、Agent 的回复、命令输出、会话中出现的文件内容和改动，以及会话标题和文件夹；交互式终端同样端到端加密，但不留副本。免费版保留最近 {{free}} 天，Pro 保留 {{pro}} 天。Droppen Hub 和中继都没有解密密钥。目前没有开关可以关闭这项上传：如果不想上传某台电脑的会话，请不要把这台电脑加入账号。想停止上传，请在那台电脑上打开「设置 → 访问 → Droppen → 断开这台设备」，并可同时删除它在 Droppen Hub 上的加密副本。不登录账号时，Droppen 不联系任何 Droppen 服务；但桌面应用会向 GitHub 检查更新，你的 Agent 也会连接各自的服务商。",
    "你的程式碼儲存庫不會被上傳。你的工作階段紀錄會上傳：登入後，經由 Droppen 啟動的工作階段（包括登入前最近一段時間的工作階段）會在你的電腦上加密並複製到 Droppen Hub（連同工作階段清單和裝置狀態，例如裝置名稱、系統和版本、部分設定，以及 AI 帳號的名稱、電子郵件地址和額度），方便電腦離線時用手機閱讀。副本包含你的提問、Agent 的回覆、指令輸出、工作階段中出現的檔案內容與變更，以及工作階段標題和資料夾；互動式終端機同樣端對端加密，但不留副本。免費版保留最近 {{free}} 天，Pro 保留 {{pro}} 天。Droppen Hub 與中繼都沒有解密金鑰。目前沒有開關可以關閉這項上傳：如果不想上傳某台電腦的工作階段，請不要把這台電腦加入帳號。想停止上傳，請在那台電腦上開啟「設定 → 存取 → Droppen → 中斷這台裝置」，並可同時刪除它在 Droppen Hub 上的加密副本。不登入帳號時，Droppen 不聯繫任何 Droppen 服務；但桌面應用程式會向 GitHub 檢查更新，你的 Agent 也會連線至各自服務商。",
    "リポジトリ自体はアップロードされません。アップロードされるのはセッションです。サインインすると、Droppen から開始したセッション（サインイン前の直近のものも含む）がコンピュータ上で暗号化されて Droppen Hub にコピーされ（セッション一覧や、デバイス名・OS やバージョン・一部の設定・AI アカウントの名前・メールアドレス・使用枠などのデバイスの状態を含む）、コンピュータがオフラインでもスマホから読めます。コピーにはプロンプト、Agent の返答、コマンド出力、セッション内に現れたファイル内容や差分、セッションのタイトルとフォルダが含まれます。対話型ターミナルもエンドツーエンドで暗号化されますが、コピーは保存されません。無料プランは直近 {{free}} 日間、Pro は {{pro}} 日間保管されます。Droppen Hub も中継サーバーも鍵を持ちません。現在これをオフにするスイッチはありません。コンピュータのセッションを保存したくない場合は、そのコンピュータをアカウントに追加しないでください。コピーを止めるには、そのコンピュータで「設定 → アクセス → Droppen → このデバイスの接続を解除」を開いてください。そこで Droppen Hub 上の暗号化コピーも削除できます。アカウントなしでは Droppen のサービスには接続しませんが、デスクトップアプリは GitHub に更新を確認し、各 Agent はそれぞれのプロバイダと通信します。",
  ],
  ["Is the free plan enough?", "免费版够用吗？", "免費版夠用嗎？", "無料プランで足りますか？"],
  [
    "If you have up to {{hosts}} computers that run AI and need {{free}} days of offline access, the free plan covers it. Pro is not on sale yet — join the waitlist if you will need more devices, {{pro}} days of offline access, or more relay traffic.",
    "如果你管理不超过 {{hosts}} 台运行 AI 的电脑，{{free}} 天离线查看也够用，免费版就能满足需要。Pro 尚未开售；如果需要更多设备、{{pro}} 天离线查看或更多中继流量，可以先加入等候名单。",
    "如果你管理不超過 {{hosts}} 台執行 AI 的電腦，{{free}} 天離線查看也夠用，免費版就能滿足需要。Pro 尚未開售；如果需要更多裝置、{{pro}} 天離線查看或更多中繼流量，可以先加入等候名單。",
    "AI を動かすコンピュータが {{hosts}} 台までで、{{free}} 日間のオフライン閲覧で足りるなら、無料プランで十分です。Pro はまだ販売していないため、さらに多くのデバイスや {{pro}} 日間のオフライン閲覧、追加の中継トラフィックが必要な場合はウェイトリストにご登録ください。",
  ],
  ["Product", "产品", "產品", "製品"],
  ["Resources", "资源", "資源", "リソース"],
  ["Legal", "法律", "法律", "法務"],
  ["Interface", "界面", "介面", "画面"],
  ["Encryption design", "加密原理", "加密原理", "暗号化の仕組み"],
  ["Back to top", "回到顶部", "回到頂部", "ページ上部へ"],
  [
    "Drive Claude Code, Codex, and other coding agents from your phone. End-to-end encrypted, open-source client.",
    "用手机控制 Claude Code、Codex 和其他编程 Agent。端到端加密，客户端开源。",
    "用手機控制 Claude Code、Codex 和其他程式開發 Agent。端對端加密，客戶端開源。",
    "スマホから Claude Code や Codex などのコーディング Agent を動かす。エンドツーエンド暗号化、クライアントはオープンソース。",
  ],
  [
    "Droppen is an independent project, not affiliated with or endorsed by Anthropic, OpenAI or Google. Claude Code, Codex, Antigravity, OpenCode and other names are trademarks of their respective owners.",
    "Droppen 是独立项目，与 Anthropic、OpenAI 或 Google 没有关联，也未获其背书。Claude Code、Codex、Antigravity、OpenCode 等名称的商标归各自所有者所有。",
    "Droppen 是獨立專案，與 Anthropic、OpenAI 或 Google 沒有關聯，也未獲其背書。Claude Code、Codex、Antigravity、OpenCode 等名稱的商標歸各自所有者所有。",
    "Droppen は独立したプロジェクトであり、Anthropic、OpenAI、Google とは提携しておらず、推奨も受けていません。Claude Code、Codex、Antigravity、OpenCode などの名称は、それぞれの所有者の商標です。",
  ],
];

export const landingBundles: Record<"zh-CN" | "zh-TW" | "ja", CopyBundle> = {
  "zh-CN": { ...columnOf(LINES, 1), ...downloadZhCN, ...pricingZhCN },
  "zh-TW": { ...columnOf(LINES, 2), ...downloadZhTW, ...pricingZhTW },
  ja: { ...columnOf(LINES, 3), ...downloadJa, ...pricingJa },
};

registerCopy(landingBundles);
