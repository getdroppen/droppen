// The zh-TW table of `email-sign-in.ts`, which says what it covers: a file of its
// own, so that it is in the zh-TW chunk alone (`lang-cloud-zh-TW.ts`).

export const emailSignInZhTW: Record<string, string> = {
  // The way in (`auth-screen.tsx`)
  "Droppen can e-mail you a link that signs you in. It does not change your password. Signing in alone does not open your sessions in a new browser: a browser or phone already in your account has to let it in, or your recovery words can, after 24 hours.":
    "Droppen 可以寄一封郵件給你，點裡面的連結就能登入。這不會更動你的密碼。在新的瀏覽器上，光登入還看不到工作階段：要由已在帳號裡的瀏覽器或手機放它進來，或者用復原詞，等 24 小時。",
  "send a sign-in link": "寄送登入連結",
  "Signing in by e-mail is switched off for now. Sign in another way.": "用郵件登入暫時關閉了。請換一種方式登入。",
  // Asking for a link (`email-sign-in.tsx`)
  "sign in with a link": "用連結登入",
  "Type your account's e-mail address: the link goes there.": "輸入你帳號的電子郵件地址，連結會寄到那裡。",
  "send the link": "寄送連結",
  "send the link in {{n}} s": "{{n}} 秒後可寄送連結",
  "send the link in {{n}} min": "{{n}} 分鐘後可寄送連結",
  "back to sign in": "返回登入",
  "If this address has a Droppen account, a link is on its way. It works once, for 15 minutes. Open it on the device you want to sign in on.":
    "如果這個信箱有 Droppen 帳號，連結已經在路上了。它只能用一次，15 分鐘內有效。請在你想登入的那台裝置上開啟它。",
  "sent again": "已再次寄出",
  "Nothing after a few minutes? Look in the spam folder, and check the address. A link goes only to an address that was confirmed after signing up, and only a few times an hour.":
    "幾分鐘後還沒收到？看看垃圾郵件，再核對一下地址。只有註冊後驗證過的信箱才會收到連結，而且每小時只寄幾次。",
  "send another link": "再寄一個連結",
  "send another link in {{n}} s": "{{n}} 秒後可再寄一個連結",
  "send another link in {{n}} min": "{{n}} 分鐘後可再寄一個連結",
  "The one before keeps working.": "之前那個仍然有效。",
  "use another address": "換一個信箱",
  "This window closes after 15 minutes. Then start again on the device that opened it: once you have signed in here, you stay signed in.":
    "這個視窗 15 分鐘後會關閉。到時回開啟它的那台裝置上重新開始：在這裡登入過，就不用再登入一次。",
  "Mail open somewhere else?": "郵件是在別處開啟的？",
  "Copy the link there and paste it here, to sign in in this window.": "在那邊複製連結，貼到這裡，就能登入這個視窗。",
  "The link opens in your browser, not in this app. To sign in here, copy the link and paste it below.": "連結會在你的瀏覽器裡開啟，不在這個應用程式裡。要在這裡登入，請複製連結，貼到下面。",
  "link from the e-mail": "郵件裡的連結",
  "That is not the link from the e-mail: copy all of it and paste it again.": "這不是郵件裡的連結：請完整複製，再貼一次。",
  "you signed in in another tab": "你已在另一個分頁登入",
  "Go on there. This page follows by itself as soon as this browser is in your account.": "請到那邊繼續。這個瀏覽器一進入你的帳號，這個頁面就會自動跟上。",
  "Closed that tab?": "那個分頁關掉了？",
  "go on here": "在這裡繼續",
  // Refusals, on either page (`email-sign-in-parts.tsx`)
  "Too many tries from this network. Try again in {{n}} s.": "這個網路嘗試的次數太多了。請 {{n}} 秒後再試。",
  "Too many tries from this network. Try again in {{n}} min.": "這個網路嘗試的次數太多了。請 {{n}} 分鐘後再試。",
  "Droppen asks for a human check that this page cannot show. Sign in another way.": "Droppen 要求先做人機驗證，但這個頁面顯示不了。請換一種方式登入。",
  "this link does not work any more": "這個連結已經失效",
  "this link was used to add a browser already": "這個連結已經用來新增過一個瀏覽器",
  // Opening one (`sign-in-link.tsx`)
  "your sign-in link": "你的登入連結",
  "sign in to this account?": "要登入這個帳號嗎？",
  "This signs in the browser you are looking at: {{browser}}.": "登入的是你眼前這個瀏覽器：{{browser}}。",
  "This signs in the browser you are looking at.": "登入的是你眼前這個瀏覽器。",
  "Unless it was in your account before, it cannot show your sessions yet: next, a browser or phone already in your account lets it in, or you enter your recovery words and wait 24 hours.":
    "如果它以前不在你的帳號裡，登入後還看不到工作階段：下一步，由已在帳號裡的瀏覽器或手機放它進來，或者輸入復原詞並等 24 小時。",
  "You are in an app's own window, not in your browser.": "你現在在某個應用程式自己的視窗裡，不在你的瀏覽器裡。",
  "Want another browser? Do not sign in here. Go back to the e-mail, press and hold the link, and open it in the browser you use: it works until it is used.":
    "想用別的瀏覽器？先別在這裡登入。回到郵件，長按連結，在你常用的瀏覽器裡開啟：沒用過之前它一直有效。",
  "sign in here anyway": "仍在這裡登入",
  "Not your request? Close this page. Nothing has happened, and the link may be someone else's.": "不是你要的？關掉這個頁面就好。什麼都沒有發生，這個連結可能是別人的。",
  "sign in another way": "換一種方式登入",
  "you are already signed in": "你已經登入了",
  "this browser already waits to be let in": "這個瀏覽器已經在等待加入帳號",
  "The link was not used.": "連結沒有被用掉。",
  "open Droppen": "開啟 Droppen",
  "go on": "繼續",
  "this browser is signed in to another account": "這個瀏覽器登入著另一個帳號",
  "Signed in as": "現在登入的是",
  "The link is for": "連結對應的是",
  "A browser is in one account at a time. Signing out clears its offline copies and stops its notifications; signing in to that account again later opens it as before.":
    "一個瀏覽器同一時間只能在一個帳號裡。登出會清除它的離線副本，並停止通知；以後再登入那個帳號，一切照舊。",
  "sign out, then continue": "登出，然後繼續",
  "this browser is signed in already": "這個瀏覽器已經登入了",
  "This browser is signed in already.": "這個瀏覽器已經登入了。",
  "Droppen could not check to which account, so the link was not used.": "沒能查到登入的是哪個帳號，所以沒有用掉這個連結。",
  "open the link in the e-mail again": "請再次開啟郵件裡的連結",
  "This page no longer has it. If you had not signed in with it yet, it still works.": "這個頁面已經沒有它了。如果你還沒用它登入過，它仍然有效。",
  "send a new link": "寄送新連結",
  "It ran out, was used, or ended when the way you sign in changed.": "它可能過期了、用過了，或者因為登入方式有變而作廢了。",
  "If that was just now, the connection dropped before it finished.": "如果就是剛才，表示連線在完成之前中斷了。",
  "this link cannot be used now": "這個連結現在不能用",
  "the link could not be checked": "沒能檢查這個連結",
  // After it: waiting to be let in (`pairing-screen.tsx`), the password (`password-settings.tsx`), the notice (`plan.tsx`)
  "No other browser or phone, and no recovery words?": "沒有別的瀏覽器或手機，也沒有復原詞？",
  "Then nobody can open the sessions stored in this account, not even Droppen, and the account cannot be started over yet. A device that runs AI cannot let this browser in, but its own sessions are still on it: open Droppen there.":
    "那就沒有人能開啟存在這個帳號裡的工作階段，Droppen 也不能，而且目前還不能把帳號清空重來。可執行 AI 的裝置不能放這個瀏覽器進來，但它自己的工作階段還在那台裝置上：在那裡開啟 Droppen 就行。",
  "Don't know it?": "不記得了？",
  "Droppen cannot change it yet without the current password or one of your passkeys, and adding a passkey asks for the same. You can keep signing in with a link sent to your e-mail.":
    "沒有現在的密碼，也沒有通行金鑰，Droppen 暫時還改不了它；新增通行金鑰也要先驗證其中一樣。你可以繼續用寄到信箱的連結登入。",
  "Someone signed in to your account with a link sent to your e-mail, {{time}}.": "有人用寄到你信箱的連結登入了你的帳號，{{time}}。",
  "If it was not you, look in my devices for one you do not know, and secure your mailbox: change its password.": "如果不是你，請到「我的裝置」裡看看有沒有不認識的裝置，並保護好你的信箱：改掉信箱的密碼。",
};
