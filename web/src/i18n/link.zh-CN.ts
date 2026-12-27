// The zh-CN table of `link.ts`, which says what it covers: a file of its
// own, so that it is in the zh-CN chunk alone (`lang-zh-CN.ts`).

import { linkHandoffZhCN } from "./link-handoff.zh-CN";

export const linkZhCN: Record<string, string> = {
  ...linkHandoffZhCN,
  "can run AI (as this device says)": "可运行 AI（由这台设备声明）",
  "yes": "是",
  "this device's Droppen state does not load": "这台设备的 Droppen 状态无法读取",
  "disconnect this device": "断开这台设备",
  "Stops its Droppen link and deletes its Droppen keys here. It keeps working locally exactly as before. Remove it on droppen.app too, if it is still listed there.":
    "停止它与 Droppen 的连接，并删除它在这台设备上的 Droppen 密钥。这台设备照常可用，与之前完全一样。如果 droppen.app 上仍列着它，也在那里把它移除。",
  "Only {{owner}}, who signed this device in, can disconnect it.": "只有让这台设备登录的 {{owner}} 能断开它。",
  "also delete its encrypted copy on droppen.app": "同时删除它在 droppen.app 上的加密副本",
  "disconnecting…": "正在断开…",
  "disconnect": "断开",
  "Create a local account for this device first, in Settings → Access. Once it is signed in to Droppen, your other devices are reachable through it, so it must not be open to anyone.":
    "请先在 设置 → 访问 里为这台设备建一个本地账号。登录 Droppen 后，你的其他设备可经这里到达，所以它不能对任何人敞开。",
  "Sign in to use this device from your phone on droppen.app, and to see your other devices here too. Everything works without signing in as well.":
    "登录后可以在手机上用 droppen.app 访问这台设备，也能在这里一起看你的其他设备。不登录也一样能用。",
  "Only {{owner}} can sign this device in.": "只有 {{owner}} 能让这台设备登录。",
  "hide advanced": "收起高级选项",
  "hub address": "Hub 地址",
  "opening droppen.app…": "正在打开 droppen.app…",
  "The browser blocked the droppen.app window.": "浏览器拦截了 droppen.app 窗口。",
  "The droppen.app window was closed.": "droppen.app 窗口已关闭。",
  "adding this device…": "正在加入这台设备…",
  "waiting for droppen.app to add this device…": "等待 droppen.app 把这台设备加入账号…",
  "Continue in the droppen.app window.": "请在弹出的 droppen.app 窗口里继续。",
  "this device's fingerprint — droppen.app shows the same": "这台设备的指纹，droppen.app 上显示的是同一串",
  "open droppen.app": "打开 droppen.app",
  "open the window again": "重新打开窗口",
  "waiting for another device to add this one": "等待另一台设备把这台设备加入账号",
  "in the account · not running AI in it": "在账号中 · 未在其中运行 AI",
  "not running": "未运行",
  "the hub refuses this device · trying again · {{why}}": "Hub 拒绝了这台设备 · 正在重试 · {{why}}",
  "connected · since {{when}}": "已连接 · {{when}} 起",
  "connected": "已连接",
  "disconnected · since {{when}} · {{why}}": "断开 · {{when}} 起 · {{why}}",
  "disconnected · since {{when}}": "断开 · {{when}} 起",
  "link": "连接",
  "in the account": "账号里",
  "devices that run AI: {{machines}} · other devices: {{devices}}": "可运行 AI 的设备 {{machines}} 台 · 其他设备 {{devices}} 台",
  "aggregator": "聚合器",
  "signed in by": "登录者",
  "This device was removed from the account on droppen.app. It keeps working locally.": "这台设备已在 droppen.app 上被移出账号，在本地照常可用。",
  "join again": "重新加入",
  "Open this from Droppen's local settings on the device that runs it: Settings → Access → Droppen → Sign in to Droppen.":
    "请从运行 Droppen 的设备上的本地设置里打开：设置 → 访问 → Droppen → 登录 Droppen。",
  "This device is already in another Droppen account (account key {{fp}}).": "这台设备已加入另一个 Droppen 账号（账号指纹 {{fp}}）。",
  "This device says it is {{id}} in this account, but the account does not list it with these keys.":
    "这台设备说它是本账号的 {{id}}，但账号里登记的不是这组密钥。",
  "The device could not finish: {{message}}": "那台设备没能完成：{{message}}",
  "waiting for the device's page…": "等待那台设备上的页面…",
  "This request did not come from a device's own page ({{origin}}); nothing was added.": "这个请求不是来自设备自己的页面（{{origin}}），没有加入任何东西。",
  "This device is already in your account.": "这台设备已经在你的账号里了。",
  "device added": "设备已加入",
  "already in your account": "已在你的账号中",
  "This device has joined your account ({{id}}). It comes online in a moment.": "这台设备已加入你的账号（{{id}}），马上就会上线。",
  "On your phone, open {{app}} and sign in with the same account.": "在手机上打开 {{app}}，用同一个账号登录。",
  "1. On your phone, open {{app}} and sign in with the same account.": "1. 在手机上打开 {{app}}，用同一个账号登录。",
  "QR code for {{app}}": "{{app}} 的二维码",
  "open my devices": "打开「我的设备」",
  "Add this device to the Droppen account {{email}}": "把这台设备加入 Droppen 账号 {{email}}",
  "This device is in the Droppen account {{email}}": "这台设备已在 Droppen 账号 {{email}} 里",
  "This device cannot be added to {{email}}": "这台设备不能加入 {{email}}",
  "asked by": "来源",
  "This address does not look like Droppen on a device of your own.": "这个地址不像是你自己设备上的 Droppen。",
  "I confirm {{host}} is my own device": "我确认 {{host}} 是我自己的设备",
  "This is a public address on the internet. A device of your own is rarely there, and a page pretending to be its settings may be: add it only if you set up {{host}} yourself.":
    "这是互联网上的公开地址。你自己的设备很少在这样的地址上，冒充设备设置页的网页却可能在：只有 {{host}} 是你自己搭建的，才添加它。",
  "To confirm, type its host name: {{host}}": "确认请输入它的主机名：{{host}}",
  "host name (as the device says)": "主机名（设备自己报的，仅供参考）",
  "fingerprint — the device's settings show the same": "指纹，设备的设置里显示的是同一串",
  "issuing a one-time code…": "正在生成一次性注册码…",
  "waiting for the device to prove it holds the code…": "等待设备证明它持有这个注册码…",
  "added; handing the device its key…": "已加入，正在同步密钥给设备…",
  "add this device": "加入这台设备",
  "The sign-in ran out of time. Sign in again — if droppen.app asked this browser to wait for approval, once it is approved.": "登录已超时。请再点一次登录；如果 droppen.app 让这个浏览器等待批准，请在批准后再点。",
  "off: this device does not control other devices": "关闭：这台设备不控制其他设备",
  "on · starts once this device is in the account and connected": "开启：这台设备进入账号并连上后开始",
  "on · no device accepts control from this one yet: allow it on droppen.app, in My devices": "开启：还没有设备接受这台设备的控制；可在 droppen.app 的「我的设备」里放行",
  "on · content keys of {{held}} of {{total}} devices that accept its control": "开启：接受它控制的 {{total}} 台设备中，有 {{held}} 台的内容密钥",
  "turn off": "关闭",
  "turn on": "开启",
  "missing: {{ids}}": "缺少：{{ids}}",
  "update Droppen on {{ids}}: until then this device cannot control them": "请先在 {{ids}} 上更新 Droppen：在此之前这台设备不能控制它们",
  "turning it off deletes the other devices' content keys here": "关闭后会删除这里保存的其他设备的内容密钥",
  "handing it the content keys of the devices that accept its control…": "正在把接受它控制的设备的内容密钥交给它…",
  // Who sees the other devices here (S1-7).
  "who sees your other devices here": "谁能在这里看到你的其他设备",
  "This local account sees your other devices here.": "这个本地账号能在这里看到你的其他设备。",
  "This local account does not see your other devices here. {{owner}}, who signed this device in, can allow it here.":
    "这个本地账号在这里看不到你的其他设备。让这台设备登录的 {{owner}} 可以在这里允许它。",
  "Your other devices' sessions show in this device's app only to these local accounts. Anyone using one of them sees what those devices copy here.":
    "你其他设备的会话只在这台设备的应用里显示给下面这些本地账号；用其中任一账号的人，都能看到那些设备复制到这里的内容。",
  "signed this device in: always sees them": "登录了这台设备：总能看到",
  "Nobody sees your other devices here yet: this device joined Droppen without signing in here (or the local account that did is gone). If you added it, say so: then you see them here, and decide who else does.":
    "目前谁也不能在这里看到你的其他设备：这台设备不是在这里登录加入 Droppen 的（或者当初登录的本地账号已删除）。如果是你加入的，点下面的按钮：之后你能在这里看到它们，并决定还有谁能看到。",
  "I added this device": "这是我加入的",
  "Nobody sees your other devices here until whoever added this device says so in these settings.":
    "在加入这台设备的人在这里确认之前，谁也不能在这里看到你的其他设备。",
  "This page is open over the network without encryption (http://): others on the network can read what it shows, your other devices' sessions included.":
    "这个页面是经网络以未加密的 http:// 打开的：同一网络上的人能看到页面上显示的内容，包括你其他设备的会话。",
  "sees your other devices": "能看到你的其他设备",
  "missing: {{ids}} · asked the account's full devices at {{when}}": "缺少：{{ids}}；已在 {{when}} 向账号里的完整设备索取",
  // This device's identity key renewal on its own settings (docs/host-identity-rotation.md §3.7, §3.8; link-settings.tsx `RotationNote`).
  "a device is renewing this device's identity key": "有设备正在更换这台设备的身份密钥",
  "Type this code on the device that asked, to confirm it is renewing this one. Valid until {{time}}.": "在发起请求的设备上输入这串代码，确认它更换的正是这台设备。{{time}} 前有效。",
  "Type this code on the device that asked, to confirm it is renewing this one.": "在发起请求的设备上输入这串代码，确认它更换的正是这台设备。",
  "identity key renewed · {{time}}": "已更换身份密钥 · {{time}}",
  "identity key renewed": "已更换身份密钥",
  "previous fingerprint {{fp}}": "之前的指纹 {{fp}}",
  "making a new identity…": "正在生成新身份…",
  "add this device again with a new identity": "以新身份重新添加这台设备",
  "this device's identity key was replaced elsewhere": "这台设备的身份密钥已在别处更换",
  "This device's identity key was replaced elsewhere (for example, it was restored from a backup made before a renewal, or another copy of its old key renewed it). To keep using it here, add it again under a new identity.": "这台设备的身份密钥已在别处更换（例如它从更换之前的备份恢复，或旧密钥的另一份副本做了更换）。要继续在这里使用，请以新身份重新添加。",
  "Its key here is put aside for good, a new one is made, and you sign it in with a new registration code. Remove its old entry on droppen.app too.": "这里的旧密钥会留档、不再使用，并生成一把新的，你再用新的注册码让它登录。也请在 droppen.app 上移除它的旧条目。",
  "the hub refused this device's sign-in · syncing the account before trying again": "Hub 拒绝了这台设备的登录 · 正在同步账号，之后再试",
  // Clock skew calibration notices (`link-settings.tsx`, `opener.ts`, `link-return.tsx`, and shared span units).
  "{{n}} hours": "{{n}} 小时",
  "{{n}} days": "{{n}} 天",
  "clock is out of sync · trying again": "系统时间有偏差 · 正在重试",
  "This device's clock appears to be about {{span}} ahead of Droppen's servers, so its sign-in was refused. Turn on automatic date and time (NTP) in system settings; it will reconnect automatically once synced.":
    "这台设备的系统时间大约比 Droppen 服务器快 {{span}}，登录已被拒绝。请在系统设置中开启自动日期与时间（NTP），校准后会自动重连。",
  "This device's clock appears to be about {{span}} behind Droppen's servers, so its sign-in was refused. Turn on automatic date and time (NTP) in system settings; it will reconnect automatically once synced.":
    "这台设备的系统时间大约比 Droppen 服务器慢 {{span}}，登录已被拒绝。请在系统设置中开启自动日期与时间（NTP），校准后会自动重连。",
  "This device's clock is too far off from Droppen's servers, so its sign-in was refused. Turn on automatic date and time (NTP) in system settings; it will reconnect automatically once synced.":
    "这台设备的系统时间与 Droppen 服务器相差过大，登录已被拒绝。请在系统设置中开启自动日期与时间（NTP），校准后会自动重连。",
  "Connected to Droppen's hub, but remote relays refused sign-in because this device's clock is about {{span}} ahead (relays allow up to 1 minute). Turn on automatic date and time (NTP) in system settings so remote connections can work.":
    "已连接 Droppen Hub，但远程中继拒绝了登录：这台设备的系统时间大约快了 {{span}}（中继仅允许 ±1 分钟偏差）。请在系统设置中开启自动日期与时间（NTP），以便恢复远程连接。",
  "Connected to Droppen's hub, but remote relays refused sign-in because this device's clock is about {{span}} behind (relays allow up to 1 minute). Turn on automatic date and time (NTP) in system settings so remote connections can work.":
    "已连接 Droppen Hub，但远程中继拒绝了登录：这台设备的系统时间大约慢了 {{span}}（中继仅允许 ±1 分钟偏差）。请在系统设置中开启自动日期与时间（NTP），以便恢复远程连接。",
  "This device's clock is too far off from server time. Turn on automatic date and time (NTP) in system settings, then start again for a new pairing code.":
    "这台设备的系统时间与服务器时间相差过大。请在系统设置中开启自动日期与时间（NTP），然后重新开始并生成新的配对码。",
  "2. Your phone then shows an 8-digit code. Here, open my devices → add a device → a browser or phone, and type it.":
    "2. 手机上会显示一个 8 位数字码。在这里打开 我的设备 → 添加设备 → 浏览器或手机，输入它。",
};
