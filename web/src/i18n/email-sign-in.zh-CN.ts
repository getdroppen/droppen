// The zh-CN table of `email-sign-in.ts`, which says what it covers: a file of its
// own, so that it is in the zh-CN chunk alone (`lang-cloud-zh-CN.ts`).

export const emailSignInZhCN: Record<string, string> = {
  // The way in (`auth-screen.tsx`)
  "Droppen can e-mail you a link that signs you in. It does not change your password. Signing in alone does not open your sessions in a new browser: a browser or phone already in your account has to let it in, or your recovery words can, after 24 hours.":
    "Droppen 可以给你发一封邮件，点里面的链接就能登录。这不会改动你的密码。在新的浏览器上，光登录还看不到会话：要由已在账号里的浏览器或手机放它进来，或者用恢复词，等 24 小时。",
  "send a sign-in link": "发送登录链接",
  "Signing in by e-mail is switched off for now. Sign in another way.": "用邮件登录暂时关闭了。请换一种方式登录。",
  // Asking for a link (`email-sign-in.tsx`)
  "sign in with a link": "用链接登录",
  "Type your account's e-mail address: the link goes there.": "输入你账号的邮箱地址，链接会发到那里。",
  "send the link": "发送链接",
  "send the link in {{n}} s": "{{n}} 秒后可发送链接",
  "send the link in {{n}} min": "{{n}} 分钟后可发送链接",
  "back to sign in": "返回登录",
  "If this address has a Droppen account, a link is on its way. It works once, for 15 minutes. Open it on the device you want to sign in on.":
    "如果这个邮箱有 Droppen 账号，链接已经在路上了。它只能用一次，15 分钟内有效。请在你想登录的那台设备上打开它。",
  "sent again": "已再次发送",
  "Nothing after a few minutes? Look in the spam folder, and check the address. A link goes only to an address that was confirmed after signing up, and only a few times an hour.":
    "几分钟后还没收到？看看垃圾邮件，再核对一下地址。只有注册后验证过的邮箱才会收到链接，而且每小时只发几次。",
  "send another link": "再发一个链接",
  "send another link in {{n}} s": "{{n}} 秒后可再发一个链接",
  "send another link in {{n}} min": "{{n}} 分钟后可再发一个链接",
  "The one before keeps working.": "之前那个仍然有效。",
  "use another address": "换一个邮箱",
  "This window closes after 15 minutes. Then start again on the device that opened it: once you have signed in here, you stay signed in.":
    "这个窗口 15 分钟后会关闭。到时回打开它的那台设备上重新开始：在这里登录过，就不用再登录一次。",
  "Mail open somewhere else?": "邮件是在别处打开的？",
  "Copy the link there and paste it here, to sign in in this window.": "在那边复制链接，粘贴到这里，就能登录这个窗口。",
  "The link opens in your browser, not in this app. To sign in here, copy the link and paste it below.": "链接会在你的浏览器里打开，不在这个应用里。要在这里登录，请复制链接，粘贴到下面。",
  "link from the e-mail": "邮件里的链接",
  "That is not the link from the e-mail: copy all of it and paste it again.": "这不是邮件里的链接：请完整复制，再粘贴一次。",
  "you signed in in another tab": "你已在另一个标签页登录",
  "Go on there. This page follows by itself as soon as this browser is in your account.": "请到那边继续。这个浏览器一进入你的账号，这个页面就会自动跟上。",
  "Closed that tab?": "那个标签页关掉了？",
  "go on here": "在这里继续",
  // Refusals, on either page (`email-sign-in-parts.tsx`)
  "Too many tries from this network. Try again in {{n}} s.": "这个网络尝试的次数太多了。请 {{n}} 秒后再试。",
  "Too many tries from this network. Try again in {{n}} min.": "这个网络尝试的次数太多了。请 {{n}} 分钟后再试。",
  "Droppen asks for a human check that this page cannot show. Sign in another way.": "Droppen 要求先做人机验证，但这个页面显示不了。请换一种方式登录。",
  "this link does not work any more": "这个链接已经失效",
  "this link was used to add a browser already": "这个链接已经用来添加过一个浏览器",
  // Opening one (`sign-in-link.tsx`)
  "your sign-in link": "你的登录链接",
  "sign in to this account?": "要登录这个账号吗？",
  "This signs in the browser you are looking at: {{browser}}.": "登录的是你眼前这个浏览器：{{browser}}。",
  "This signs in the browser you are looking at.": "登录的是你眼前这个浏览器。",
  "Unless it was in your account before, it cannot show your sessions yet: next, a browser or phone already in your account lets it in, or you enter your recovery words and wait 24 hours.":
    "如果它以前不在你的账号里，登录后还看不到会话：下一步，由已在账号里的浏览器或手机放它进来，或者输入恢复词并等 24 小时。",
  "You are in an app's own window, not in your browser.": "你现在在某个应用自己的窗口里，不在你的浏览器里。",
  "Want another browser? Do not sign in here. Go back to the e-mail, press and hold the link, and open it in the browser you use: it works until it is used.":
    "想用别的浏览器？先别在这里登录。回到邮件，长按链接，在你常用的浏览器里打开：没用过之前它一直有效。",
  "sign in here anyway": "仍在这里登录",
  "Not your request? Close this page. Nothing has happened, and the link may be someone else's.": "不是你要的？关掉这个页面就好。什么都没有发生，这个链接可能是别人的。",
  "sign in another way": "换一种方式登录",
  "you are already signed in": "你已经登录了",
  "this browser already waits to be let in": "这个浏览器已经在等待加入账号",
  "The link was not used.": "链接没有被用掉。",
  "open Droppen": "打开 Droppen",
  "go on": "继续",
  "this browser is signed in to another account": "这个浏览器登录着另一个账号",
  "Signed in as": "现在登录的是",
  "The link is for": "链接对应的是",
  "A browser is in one account at a time. Signing out clears its offline copies and stops its notifications; signing in to that account again later opens it as before.":
    "一个浏览器同一时间只能在一个账号里。退出登录会清除它的离线副本，并停止通知；以后再登录那个账号，一切照旧。",
  "sign out, then continue": "退出登录，然后继续",
  "this browser is signed in already": "这个浏览器已经登录了",
  "This browser is signed in already.": "这个浏览器已经登录了。",
  "Droppen could not check to which account, so the link was not used.": "没能查到登录的是哪个账号，所以没有用掉这个链接。",
  "open the link in the e-mail again": "请再次打开邮件里的链接",
  "This page no longer has it. If you had not signed in with it yet, it still works.": "这个页面已经没有它了。如果你还没用它登录过，它仍然有效。",
  "send a new link": "发送新链接",
  "It ran out, was used, or ended when the way you sign in changed.": "它可能过期了、用过了，或者因为登录方式有变而作废了。",
  "If that was just now, the connection dropped before it finished.": "如果就是刚才，说明连接在完成之前断开了。",
  "this link cannot be used now": "这个链接现在不能用",
  "the link could not be checked": "没能检查这个链接",
  // After it: waiting to be let in (`pairing-screen.tsx`), the password (`password-settings.tsx`), the notice (`plan.tsx`)
  "No other browser or phone, and no recovery words?": "没有别的浏览器或手机，也没有恢复词？",
  "Then nobody can open the sessions stored in this account, not even Droppen, and the account cannot be started over yet. A device that runs AI cannot let this browser in, but its own sessions are still on it: open Droppen there.":
    "那就没有人能打开存在这个账号里的会话，Droppen 也不能，而且目前还不能把账号清空重来。可运行 AI 的设备不能放这个浏览器进来，但它自己的会话还在那台设备上：在那里打开 Droppen 就行。",
  "Don't know it?": "不记得了？",
  "Droppen cannot change it yet without the current password or one of your passkeys, and adding a passkey asks for the same. You can keep signing in with a link sent to your e-mail.":
    "没有现在的密码，也没有通行密钥，Droppen 暂时还改不了它；添加通行密钥也要先验证其中一样。你可以继续用发到邮箱的链接登录。",
  "Someone signed in to your account with a link sent to your e-mail, {{time}}.": "有人用发到你邮箱的链接登录了你的账号，{{time}}。",
  "If it was not you, look in my devices for one you do not know, and secure your mailbox: change its password.": "如果不是你，请到「我的设备」里看看有没有不认识的设备，并保护好你的邮箱：改掉邮箱的密码。",
};
