// The zh-TW table of `link.ts`, which says what it covers: a file of its
// own, so that it is in the zh-TW chunk alone (`lang-zh-TW.ts`).

import { linkHandoffZhTW } from "./link-handoff.zh-TW";

export const linkZhTW: Record<string, string> = {
  ...linkHandoffZhTW,
  "can run AI (as this device says)": "可執行 AI（由這台裝置聲明）",
  "yes": "是",
  "this device's Droppen state does not load": "無法讀取這台裝置的 Droppen 狀態",
  "disconnect this device": "中斷這台裝置",
  "Stops its Droppen link and deletes its Droppen keys here. It keeps working locally exactly as before. Remove it on droppen.app too, if it is still listed there.":
    "停止它與 Droppen 的連線，並刪除它在這台裝置上的 Droppen 金鑰。這台裝置照常可用，與之前完全相同。若 droppen.app 上仍列著它，也請在那裡將它移除。",
  "Only {{owner}}, who signed this device in, can disconnect it.": "只有讓這台裝置登入的 {{owner}} 能中斷它。",
  "also delete its encrypted copy on droppen.app": "同時刪除它在 droppen.app 上的加密副本",
  "disconnecting…": "正在中斷…",
  "disconnect": "中斷",
  "Create a local account for this device first, in Settings → Access. Once it is signed in to Droppen, your other devices are reachable through it, so it must not be open to anyone.":
    "請先在 設定 → 存取 中為這台裝置建立本地帳號。登入 Droppen 後，你的其他裝置可經由這裡連到，所以它不能對任何人敞開。",
  "Sign in to use this device from your phone on droppen.app, and to see your other devices here too. Everything works without signing in as well.":
    "登入後可以在手機上用 droppen.app 存取這台裝置，也能在這裡一起查看你的其他裝置。不登入也一樣能用。",
  "Only {{owner}} can sign this device in.": "只有 {{owner}} 能讓這台裝置登入。",
  "hide advanced": "收起進階選項",
  "hub address": "Hub 位址",
  "opening droppen.app…": "正在開啟 droppen.app…",
  "The browser blocked the droppen.app window.": "瀏覽器封鎖了 droppen.app 視窗。",
  "The droppen.app window was closed.": "droppen.app 視窗已關閉。",
  "adding this device…": "正在加入這台裝置…",
  "waiting for droppen.app to add this device…": "等待 droppen.app 將這台裝置加入帳號…",
  "Continue in the droppen.app window.": "請在彈出的 droppen.app 視窗中繼續。",
  "this device's fingerprint — droppen.app shows the same": "這台裝置的指紋，droppen.app 上顯示的是同一串",
  "open droppen.app": "開啟 droppen.app",
  "open the window again": "重新開啟視窗",
  "waiting for another device to add this one": "等待另一台裝置將這台裝置加入帳號",
  "in the account · not running AI in it": "在帳號中 · 未在其中執行 AI",
  "not running": "未執行",
  "the hub refuses this device · trying again · {{why}}": "Hub 拒絕了這台裝置 · 正在重試 · {{why}}",
  "connected · since {{when}}": "已連線 · {{when}} 起",
  "connected": "已連線",
  "disconnected · since {{when}} · {{why}}": "已中斷 · {{when}} 起 · {{why}}",
  "disconnected · since {{when}}": "已中斷 · {{when}} 起",
  "link": "連線",
  "in the account": "帳號中",
  "devices that run AI: {{machines}} · other devices: {{devices}}": "可執行 AI 的裝置 {{machines}} 台 · 其他裝置 {{devices}} 台",
  "aggregator": "聚合器",
  "signed in by": "登入者",
  "This device was removed from the account on droppen.app. It keeps working locally.": "這台裝置已在 droppen.app 上被移出帳號，在本地照常可用。",
  "join again": "重新加入",
  "Open this from Droppen's local settings on the device that runs it: Settings → Access → Droppen → Sign in to Droppen.":
    "請從執行 Droppen 的裝置上的本地設定開啟：設定 → 存取 → Droppen → 登入 Droppen。",
  "This device is already in another Droppen account (account key {{fp}}).": "這台裝置已加入另一個 Droppen 帳號（帳號指紋 {{fp}}）。",
  "This device says it is {{id}} in this account, but the account does not list it with these keys.":
    "這台裝置說它是本帳號的 {{id}}，但帳號中登記的不是這組金鑰。",
  "The device could not finish: {{message}}": "那台裝置未能完成：{{message}}",
  "waiting for the device's page…": "等待那台裝置上的頁面…",
  "This request did not come from a device's own page ({{origin}}); nothing was added.": "這個請求不是來自裝置自己的頁面（{{origin}}），沒有加入任何東西。",
  "This device is already in your account.": "這台裝置已經在你的帳號中了。",
  "device added": "裝置已加入",
  "already in your account": "已在你的帳號中",
  "This device has joined your account ({{id}}). It comes online in a moment.": "這台裝置已加入你的帳號（{{id}}），很快就會上線。",
  "On your phone, open {{app}} and sign in with the same account.": "在手機上開啟 {{app}}，用同一個帳號登入。",
  "1. On your phone, open {{app}} and sign in with the same account.": "1. 在手機上開啟 {{app}}，用同一個帳號登入。",
  "QR code for {{app}}": "{{app}} 的 QR 碼",
  "open my devices": "開啟「我的裝置」",
  "Add this device to the Droppen account {{email}}": "將這台裝置加入 Droppen 帳號 {{email}}",
  "This device is in the Droppen account {{email}}": "這台裝置已在 Droppen 帳號 {{email}} 中",
  "This device cannot be added to {{email}}": "這台裝置無法加入 {{email}}",
  "asked by": "來源",
  "This address does not look like Droppen on a device of your own.": "這個位址不像是你自己裝置上的 Droppen。",
  "I confirm {{host}} is my own device": "我確認 {{host}} 是我自己的裝置",
  "This is a public address on the internet. A device of your own is rarely there, and a page pretending to be its settings may be: add it only if you set up {{host}} yourself.":
    "這是網際網路上的公開位址。你自己的裝置很少在這樣的位址上，冒充裝置設定頁的網頁卻可能在：只有 {{host}} 是你自己架設的，才加入它。",
  "To confirm, type its host name: {{host}}": "確認請輸入它的主機名稱：{{host}}",
  "host name (as the device says)": "主機名稱（裝置自己回報，僅供參考）",
  "fingerprint — the device's settings show the same": "指紋，裝置的設定中顯示的是同一串",
  "issuing a one-time code…": "正在產生一次性註冊碼…",
  "waiting for the device to prove it holds the code…": "等待裝置證明它持有這個註冊碼…",
  "added; handing the device its key…": "已加入，正在將金鑰交給裝置…",
  "add this device": "加入這台裝置",
  "The sign-in ran out of time. Sign in again — if droppen.app asked this browser to wait for approval, once it is approved.": "登入已逾時。請再點一次登入；若 droppen.app 要求這個瀏覽器等待批准，請在批准後再點。",
  "off: this device does not control other devices": "關閉：這台裝置不控制其他裝置",
  "on · starts once this device is in the account and connected": "開啟：這台裝置加入帳號並連上後開始",
  "on · no device accepts control from this one yet: allow it on droppen.app, in My devices": "開啟：還沒有裝置接受這台裝置的控制；可在 droppen.app 的「我的裝置」裡放行",
  "on · content keys of {{held}} of {{total}} devices that accept its control": "開啟：接受它控制的 {{total}} 台裝置中，有 {{held}} 台的內容金鑰",
  "turn off": "關閉",
  "turn on": "開啟",
  "missing: {{ids}}": "缺少：{{ids}}",
  "update Droppen on {{ids}}: until then this device cannot control them": "請先在 {{ids}} 上更新 Droppen：在此之前這台裝置不能控制它們",
  "turning it off deletes the other devices' content keys here": "關閉後會刪除這裡保存的其他裝置的內容金鑰",
  "handing it the content keys of the devices that accept its control…": "正在把接受它控制的裝置的內容金鑰交給它…",
  // Who sees the other devices here (S1-7).
  "who sees your other devices here": "誰能在這裡看到你的其他裝置",
  "This local account sees your other devices here.": "這個本地帳號能在這裡看到你的其他裝置。",
  "This local account does not see your other devices here. {{owner}}, who signed this device in, can allow it here.":
    "這個本地帳號在這裡看不到你的其他裝置。讓這台裝置登入的 {{owner}} 可以在這裡允許它。",
  "Your other devices' sessions show in this device's app only to these local accounts. Anyone using one of them sees what those devices copy here.":
    "你其他裝置的工作階段只在這台裝置的應用程式裡顯示給下面這些本地帳號；使用其中任一帳號的人，都能看到那些裝置複製到這裡的內容。",
  "signed this device in: always sees them": "登入了這台裝置：一律看得到",
  "Nobody sees your other devices here yet: this device joined Droppen without signing in here (or the local account that did is gone). If you added it, say so: then you see them here, and decide who else does.":
    "目前誰也不能在這裡看到你的其他裝置：這台裝置不是在這裡登入加入 Droppen 的（或者當初登入的本地帳號已刪除）。如果是你加入的，按下面的按鈕：之後你能在這裡看到它們，並決定還有誰能看到。",
  "I added this device": "這是我加入的",
  "Nobody sees your other devices here until whoever added this device says so in these settings.":
    "在加入這台裝置的人在這裡確認之前，誰也不能在這裡看到你的其他裝置。",
  "This page is open over the network without encryption (http://): others on the network can read what it shows, your other devices' sessions included.":
    "這個頁面是經網路以未加密的 http:// 開啟的：同一網路上的人能看到頁面上顯示的內容，包括你其他裝置的工作階段。",
  "sees your other devices": "能看到你的其他裝置",
  "missing: {{ids}} · asked the account's full devices at {{when}}": "缺少：{{ids}}；已在 {{when}} 向帳號裡的完整裝置索取",
  // This device's identity key renewal on its own settings (docs/host-identity-rotation.md §3.7, §3.8; link-settings.tsx `RotationNote`).
  "a device is renewing this device's identity key": "有裝置正在更換這台裝置的身分金鑰",
  "Type this code on the device that asked, to confirm it is renewing this one. Valid until {{time}}.": "在發起請求的裝置上輸入這串代碼，確認它更換的正是這台裝置。{{time}} 前有效。",
  "Type this code on the device that asked, to confirm it is renewing this one.": "在發起請求的裝置上輸入這串代碼，確認它更換的正是這台裝置。",
  "identity key renewed · {{time}}": "已更換身分金鑰 · {{time}}",
  "identity key renewed": "已更換身分金鑰",
  "previous fingerprint {{fp}}": "之前的指紋 {{fp}}",
  "making a new identity…": "正在產生新身分…",
  "add this device again with a new identity": "以新身分重新新增這台裝置",
  "this device's identity key was replaced elsewhere": "這台裝置的身分金鑰已在別處更換",
  "This device's identity key was replaced elsewhere (for example, it was restored from a backup made before a renewal, or another copy of its old key renewed it). To keep using it here, add it again under a new identity.": "這台裝置的身分金鑰已在別處更換（例如它從更換之前的備份還原，或舊金鑰的另一份副本做了更換）。要繼續在這裡使用，請以新身分重新新增。",
  "Its key here is put aside for good, a new one is made, and you sign it in with a new registration code. Remove its old entry on droppen.app too.": "這裡的舊金鑰會留檔、不再使用，並產生一把新的，你再用新的註冊碼讓它登入。也請在 droppen.app 上移除它的舊項目。",
  "the hub refused this device's sign-in · syncing the account before trying again": "Hub 拒絕了這台裝置的登入 · 正在同步帳號，之後再試",
  // Clock skew calibration notices (`link-settings.tsx`, `opener.ts`, `link-return.tsx`, and shared span units).
  "{{n}} hours": "{{n}} 小時",
  "{{n}} days": "{{n}} 天",
  "clock is out of sync · trying again": "系統時間有偏差 · 正在重試",
  "This device's clock appears to be about {{span}} ahead of Droppen's servers, so its sign-in was refused. Turn on automatic date and time (NTP) in system settings; it will reconnect automatically once synced.":
    "這台裝置的系統時間大約比 Droppen 伺服器快 {{span}}，登入已被拒絕。請在系統設定中開啟自動日期與時間（NTP），校準後會自動重新連線。",
  "This device's clock appears to be about {{span}} behind Droppen's servers, so its sign-in was refused. Turn on automatic date and time (NTP) in system settings; it will reconnect automatically once synced.":
    "這台裝置的系統時間大約比 Droppen 伺服器慢 {{span}}，登入已被拒絕。請在系統設定中開啟自動日期與時間（NTP），校準後會自動重新連線。",
  "This device's clock is too far off from Droppen's servers, so its sign-in was refused. Turn on automatic date and time (NTP) in system settings; it will reconnect automatically once synced.":
    "這台裝置的系統時間與 Droppen 伺服器相差過大，登入已被拒絕。請在系統設定中開啟自動日期與時間（NTP），校準後會自動重新連線。",
  "Connected to Droppen's hub, but remote relays refused sign-in because this device's clock is about {{span}} ahead (relays allow up to 1 minute). Turn on automatic date and time (NTP) in system settings so remote connections can work.":
    "已連線到 Droppen Hub，但遠端中繼拒絕了登入：這台裝置的系統時間大約快了 {{span}}（中繼僅允許 ±1 分鐘偏差）。請在系統設定中開啟自動日期與時間（NTP），以便恢復遠端連線。",
  "Connected to Droppen's hub, but remote relays refused sign-in because this device's clock is about {{span}} behind (relays allow up to 1 minute). Turn on automatic date and time (NTP) in system settings so remote connections can work.":
    "已連線到 Droppen Hub，但遠端中繼拒絕了登入：這台裝置的系統時間大約慢了 {{span}}（中繼僅允許 ±1 分鐘偏差）。請在系統設定中開啟自動日期與時間（NTP），以便恢復遠端連線。",
  "This device's clock is too far off from server time. Turn on automatic date and time (NTP) in system settings, then start again for a new pairing code.":
    "這台裝置的系統時間與伺服器時間相差過大。請在系統設定中開啟自動日期與時間（NTP），然後重新開始並產生新的配對碼。",
  "2. Your phone then shows an 8-digit code. Here, open my devices → add a device → a browser or phone, and type it.":
    "2. 手機上會顯示一個 8 位數字碼。在這裡開啟 我的裝置 → 新增裝置 → 瀏覽器或手機，輸入它。",
};
