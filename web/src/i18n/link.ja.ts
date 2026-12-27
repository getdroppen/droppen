// The ja table of `link.ts`, which says what it covers: a file of its
// own, so that it is in the ja chunk alone (`lang-ja.ts`).

import { linkHandoffJa } from "./link-handoff.ja";

export const linkJa: Record<string, string> = {
  ...linkHandoffJa,
  "can run AI (as this device says)": "AI を実行できる（このデバイスの申告）",
  "yes": "はい",
  "this device's Droppen state does not load": "このデバイスの Droppen の状態を読み込めません",
  "disconnect this device": "このデバイスの接続を解除",
  "Stops its Droppen link and deletes its Droppen keys here. It keeps working locally exactly as before. Remove it on droppen.app too, if it is still listed there.":
    "Droppen との接続を止め、このデバイス上の Droppen の鍵を削除します。ローカルではこれまでどおり使えます。droppen.app にまだ表示されている場合は、そちらでも削除してください。",
  "Only {{owner}}, who signed this device in, can disconnect it.": "接続を解除できるのは、このデバイスでサインインした {{owner}} だけです。",
  "also delete its encrypted copy on droppen.app": "droppen.app 上の暗号化コピーも削除する",
  "disconnecting…": "解除しています…",
  "disconnect": "解除",
  "Create a local account for this device first, in Settings → Access. Once it is signed in to Droppen, your other devices are reachable through it, so it must not be open to anyone.":
    "先に 設定 → アクセス でこのデバイスのローカルアカウントを作成してください。Droppen にサインインすると他のデバイスにもここから届くため、誰でも使える状態にしておくことはできません。",
  "Sign in to use this device from your phone on droppen.app, and to see your other devices here too. Everything works without signing in as well.":
    "サインインすると、スマートフォンの droppen.app からこのデバイスを使え、ここで他のデバイスもまとめて見られます。サインインしなくてもすべて使えます。",
  "Only {{owner}} can sign this device in.": "このデバイスでサインインできるのは {{owner}} だけです。",
  "hide advanced": "詳細設定を閉じる",
  "hub address": "Hub のアドレス",
  "opening droppen.app…": "droppen.app を開いています…",
  "The browser blocked the droppen.app window.": "ブラウザが droppen.app のウィンドウをブロックしました。",
  "The droppen.app window was closed.": "droppen.app のウィンドウが閉じられました。",
  "adding this device…": "このデバイスを追加しています…",
  "waiting for droppen.app to add this device…": "droppen.app がこのデバイスを追加するのを待っています…",
  "Continue in the droppen.app window.": "開いた droppen.app のウィンドウで続けてください。",
  "this device's fingerprint — droppen.app shows the same": "このデバイスのフィンガープリント（droppen.app にも同じものが表示されます）",
  "open droppen.app": "droppen.app を開く",
  "open the window again": "ウィンドウをもう一度開く",
  "waiting for another device to add this one": "別のデバイスがこのデバイスを追加するのを待っています",
  "in the account · not running AI in it": "アカウント内 · AI は実行していません",
  "not running": "停止中",
  "the hub refuses this device · trying again · {{why}}": "Hub がこのデバイスを拒否しています · 再試行中 · {{why}}",
  "connected · since {{when}}": "接続中 · {{when}} から",
  "connected": "接続中",
  "disconnected · since {{when}} · {{why}}": "切断 · {{when}} から · {{why}}",
  "disconnected · since {{when}}": "切断 · {{when}} から",
  "link": "接続",
  "in the account": "アカウント内",
  "devices that run AI: {{machines}} · other devices: {{devices}}": "AI を実行できるデバイス {{machines}} 台 · その他のデバイス {{devices}} 台",
  "aggregator": "アグリゲーター",
  "signed in by": "サインインしたユーザー",
  "This device was removed from the account on droppen.app. It keeps working locally.": "このデバイスは droppen.app でアカウントから削除されました。ローカルではそのまま使えます。",
  "join again": "もう一度追加",
  "Open this from Droppen's local settings on the device that runs it: Settings → Access → Droppen → Sign in to Droppen.":
    "Droppen を動かしているデバイスのローカル設定から開いてください：設定 → アクセス → Droppen → Droppen にサインイン。",
  "This device is already in another Droppen account (account key {{fp}}).": "このデバイスはすでに別の Droppen アカウントに追加されています（アカウントキー {{fp}}）。",
  "This device says it is {{id}} in this account, but the account does not list it with these keys.":
    "このデバイスはこのアカウントの {{id}} だと名乗っていますが、アカウントに登録された鍵と一致しません。",
  "The device could not finish: {{message}}": "デバイス側で完了できませんでした：{{message}}",
  "waiting for the device's page…": "デバイスのページを待っています…",
  "This request did not come from a device's own page ({{origin}}); nothing was added.": "このリクエストはデバイス自身のページから来ていません（{{origin}}）。何も追加していません。",
  "This device is already in your account.": "このデバイスはすでにアカウントに追加されています。",
  "device added": "デバイスを追加しました",
  "already in your account": "すでにアカウントに追加済みです",
  "This device has joined your account ({{id}}). It comes online in a moment.": "このデバイスをアカウントに追加しました（{{id}}）。まもなくオンラインになります。",
  "On your phone, open {{app}} and sign in with the same account.": "スマートフォンで {{app}} を開き、同じアカウントでサインインしてください。",
  "1. On your phone, open {{app}} and sign in with the same account.": "1. スマートフォンで {{app}} を開き、同じアカウントでサインインします。",
  "QR code for {{app}}": "{{app}} の QR コード",
  "open my devices": "マイデバイスを開く",
  "Add this device to the Droppen account {{email}}": "このデバイスを Droppen アカウント {{email}} に追加",
  "This device is in the Droppen account {{email}}": "このデバイスは Droppen アカウント {{email}} に追加済みです",
  "This device cannot be added to {{email}}": "このデバイスは {{email}} に追加できません",
  "asked by": "依頼元",
  "This address does not look like Droppen on a device of your own.": "このアドレスはあなた自身のデバイス上の Droppen には見えません。",
  "I confirm {{host}} is my own device": "{{host}} は自分のデバイスであることを確認しました",
  "This is a public address on the internet. A device of your own is rarely there, and a page pretending to be its settings may be: add it only if you set up {{host}} yourself.":
    "これはインターネット上の公開アドレスです。自分のデバイスがここにあることはまれですが、設定ページを装ったページはあり得ます。{{host}} を自分で用意した場合にだけ追加してください。",
  "To confirm, type its host name: {{host}}": "確認のため、ホスト名を入力してください：{{host}}",
  "host name (as the device says)": "ホスト名（デバイスの申告。参考用）",
  "fingerprint — the device's settings show the same": "フィンガープリント（デバイスの設定にも同じものが表示されます）",
  "issuing a one-time code…": "ワンタイムコードを発行しています…",
  "waiting for the device to prove it holds the code…": "デバイスがコードを持っていることの証明を待っています…",
  "added; handing the device its key…": "追加しました。デバイスに鍵を渡しています…",
  "add this device": "このデバイスを追加",
  "The sign-in ran out of time. Sign in again — if droppen.app asked this browser to wait for approval, once it is approved.": "サインインの時間切れです。もう一度サインインしてください。droppen.app でこのブラウザの承認待ちになった場合は、承認後に行ってください。",
  "off: this device does not control other devices": "オフ：このデバイスは他のデバイスを操作しません",
  "on · starts once this device is in the account and connected": "オン：このデバイスがアカウントに加わり接続されると始まります",
  "on · no device accepts control from this one yet: allow it on droppen.app, in My devices": "オン：このデバイスからの操作を受け付けるデバイスはまだありません。droppen.app の「マイデバイス」で許可してください",
  "on · content keys of {{held}} of {{total}} devices that accept its control": "オン：操作を受け付ける {{total}} 台のうち {{held}} 台のコンテンツ鍵があります",
  "turn off": "オフにする",
  "turn on": "オンにする",
  "missing: {{ids}}": "不足：{{ids}}",
  "update Droppen on {{ids}}: until then this device cannot control them": "{{ids}} の Droppen を更新してください：それまでこのデバイスはそれらを操作できません",
  "turning it off deletes the other devices' content keys here": "オフにすると、ここにある他のデバイスのコンテンツ鍵は削除されます",
  "handing it the content keys of the devices that accept its control…": "操作を受け付けるデバイスのコンテンツ鍵を渡しています…",
  // Who sees the other devices here (S1-7).
  "who sees your other devices here": "ここで他のデバイスを見られるアカウント",
  "This local account sees your other devices here.": "このローカルアカウントは、ここで他のデバイスを見られます。",
  "This local account does not see your other devices here. {{owner}}, who signed this device in, can allow it here.":
    "このローカルアカウントは、ここでは他のデバイスを見られません。このデバイスでサインインした {{owner}} がここで許可できます。",
  "Your other devices' sessions show in this device's app only to these local accounts. Anyone using one of them sees what those devices copy here.":
    "他のデバイスのセッションは、このデバイスのアプリでは以下のローカルアカウントにだけ表示されます。いずれかのアカウントを使う人は、それらのデバイスがここにコピーした内容を見られます。",
  "signed this device in: always sees them": "このデバイスでサインイン：常に見られます",
  "Nobody sees your other devices here yet: this device joined Droppen without signing in here (or the local account that did is gone). If you added it, say so: then you see them here, and decide who else does.":
    "いまは誰もここで他のデバイスを見られません。このデバイスはここでサインインせずに Droppen に加わりました（またはサインインしたローカルアカウントが削除されました）。追加したのがあなたなら、下のボタンを押してください。以後ここで見られ、ほかに誰が見られるかを決められます。",
  "I added this device": "このデバイスは私が追加しました",
  "Nobody sees your other devices here until whoever added this device says so in these settings.":
    "このデバイスを追加した人がここで確認するまで、誰もここで他のデバイスを見られません。",
  "This page is open over the network without encryption (http://): others on the network can read what it shows, your other devices' sessions included.":
    "このページはネットワーク越しに暗号化なし（http://）で開かれています。同じネットワーク上の人は、他のデバイスのセッションを含め、表示内容を読み取れます。",
  "sees your other devices": "他のデバイスを見られる",
  "missing: {{ids}} · asked the account's full devices at {{when}}": "不足：{{ids}}・{{when}} にアカウントのフルデバイスへ要求しました",
  // This device's identity key renewal on its own settings (docs/host-identity-rotation.md §3.7, §3.8; link-settings.tsx `RotationNote`).
  "a device is renewing this device's identity key": "別のデバイスがこのデバイスの ID 鍵を更新しています",
  "Type this code on the device that asked, to confirm it is renewing this one. Valid until {{time}}.": "依頼したデバイスでこのコードを入力し、更新しているのがこのデバイスだと確認してください。{{time}} まで有効です。",
  "Type this code on the device that asked, to confirm it is renewing this one.": "依頼したデバイスでこのコードを入力し、更新しているのがこのデバイスだと確認してください。",
  "identity key renewed · {{time}}": "ID 鍵を更新済み · {{time}}",
  "identity key renewed": "ID 鍵を更新済み",
  "previous fingerprint {{fp}}": "以前のフィンガープリント {{fp}}",
  "making a new identity…": "新しい ID を作成しています…",
  "add this device again with a new identity": "新しい ID でこのデバイスを追加し直す",
  "this device's identity key was replaced elsewhere": "このデバイスの ID 鍵は別の場所で置き換えられました",
  "This device's identity key was replaced elsewhere (for example, it was restored from a backup made before a renewal, or another copy of its old key renewed it). To keep using it here, add it again under a new identity.": "このデバイスの ID 鍵は別の場所で置き換えられました（たとえば更新前のバックアップから復元された、または古い鍵の別のコピーが更新した）。ここで使い続けるには、新しい ID で追加し直してください。",
  "Its key here is put aside for good, a new one is made, and you sign it in with a new registration code. Remove its old entry on droppen.app too.": "ここの鍵は保管されて二度と使われず、新しい鍵が作られます。新しい登録コードでサインインしてください。droppen.app 上の古い項目も削除してください。",
  "the hub refused this device's sign-in · syncing the account before trying again": "Hub がこのデバイスのサインインを拒否しました · アカウントを同期してから再試行します",
  // Clock skew calibration notices (`link-settings.tsx`, `opener.ts`, `link-return.tsx`, and shared span units).
  "{{n}} hours": "{{n}}時間",
  "{{n}} days": "{{n}}日",
  "clock is out of sync · trying again": "システム時刻にずれ · 再試行中",
  "This device's clock appears to be about {{span}} ahead of Droppen's servers, so its sign-in was refused. Turn on automatic date and time (NTP) in system settings; it will reconnect automatically once synced.":
    "このデバイスのシステム時刻が Droppen サーバーより約{{span}}進んでいるため、サインインが拒否されました。システム設定で自動日時設定（NTP）を有効にすると、同期後に自動で再接続します。",
  "This device's clock appears to be about {{span}} behind Droppen's servers, so its sign-in was refused. Turn on automatic date and time (NTP) in system settings; it will reconnect automatically once synced.":
    "このデバイスのシステム時刻が Droppen サーバーより約{{span}}遅れているため、サインインが拒否されました。システム設定で自動日時設定（NTP）を有効にすると、同期後に自動で再接続します。",
  "This device's clock is too far off from Droppen's servers, so its sign-in was refused. Turn on automatic date and time (NTP) in system settings; it will reconnect automatically once synced.":
    "このデバイスのシステム時刻が Droppen サーバーと大きくずれているため、サインインが拒否されました。システム設定で自動日時設定（NTP）を有効にすると、同期後に自動で再接続します。",
  "Connected to Droppen's hub, but remote relays refused sign-in because this device's clock is about {{span}} ahead (relays allow up to 1 minute). Turn on automatic date and time (NTP) in system settings so remote connections can work.":
    "Droppen Hub には接続していますが、このデバイスの時刻が約{{span}}進んでいるため（中継の許容範囲は ±1 分）、リモート中継へのサインインが拒否されました。リモート接続を利用できるよう、システム設定で自動日時設定（NTP）を有効にしてください。",
  "Connected to Droppen's hub, but remote relays refused sign-in because this device's clock is about {{span}} behind (relays allow up to 1 minute). Turn on automatic date and time (NTP) in system settings so remote connections can work.":
    "Droppen Hub には接続していますが、このデバイスの時刻が約{{span}}遅れているため（中継の許容範囲は ±1 分）、リモート中継へのサインインが拒否されました。リモート接続を利用できるよう、システム設定で自動日時設定（NTP）を有効にしてください。",
  "This device's clock is too far off from server time. Turn on automatic date and time (NTP) in system settings, then start again for a new pairing code.":
    "このデバイスのシステム時刻がサーバー時刻と大きくずれています。システム設定で自動日時設定（NTP）を有効にしてから、最初からやり直して新しいペアリングコードを生成してください。",
  "2. Your phone then shows an 8-digit code. Here, open my devices → add a device → a browser or phone, and type it.":
    "2. スマートフォンに 8 桁のコードが表示されます。ここで マイデバイス → デバイスを追加 → ブラウザかスマートフォン を開き、入力します。",
};
