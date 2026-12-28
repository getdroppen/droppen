// The ja table of `email-sign-in.ts`, which says what it covers: a file of its
// own, so that it is in the ja chunk alone (`lang-cloud-ja.ts`).

export const emailSignInJa: Record<string, string> = {
  // The way in (`auth-screen.tsx`)
  "Droppen can e-mail you a link that signs you in. It does not change your password. Signing in alone does not open your sessions in a new browser: a browser or phone already in your account has to let it in, or your recovery words can, after 24 hours.":
    "Droppen からログイン用のリンクをメールで送れます。パスワードは変わりません。新しいブラウザでは、ログインしただけではセッションは見られません：すでにアカウントにあるブラウザかスマートフォンで許可するか、リカバリーワードを使って 24 時間待つ必要があります。",
  "send a sign-in link": "ログイン用のリンクを送る",
  "Signing in by e-mail is switched off for now. Sign in another way.": "メールでのログインは現在停止しています。別の方法でログインしてください。",
  // Asking for a link (`email-sign-in.tsx`)
  "sign in with a link": "リンクでログイン",
  "Type your account's e-mail address: the link goes there.": "アカウントのメールアドレスを入力してください。そこにリンクを送ります。",
  "send the link": "リンクを送る",
  "send the link in {{n}} s": "{{n}} 秒後にリンクを送れます",
  "send the link in {{n}} min": "{{n}} 分後にリンクを送れます",
  "back to sign in": "ログインに戻る",
  "If this address has a Droppen account, a link is on its way. It works once, for 15 minutes. Open it on the device you want to sign in on.":
    "このアドレスに Droppen のアカウントがあれば、リンクをお送りしています。使えるのは 1 回だけで、有効期限は 15 分です。ログインしたいデバイスで開いてください。",
  "sent again": "もう一度送りました",
  "Nothing after a few minutes? Look in the spam folder, and check the address. A link goes only to an address that was confirmed after signing up, and only a few times an hour.":
    "数分たっても届きませんか？迷惑メールフォルダとアドレスを確認してください。リンクが届くのは、登録後に確認を済ませたアドレスだけで、1 時間に数回までです。",
  "send another link": "もう一度リンクを送る",
  "send another link in {{n}} s": "{{n}} 秒後にもう一度送れます",
  "send another link in {{n}} min": "{{n}} 分後にもう一度送れます",
  "The one before keeps working.": "前のリンクも引き続き使えます。",
  "use another address": "別のアドレスを使う",
  "This window closes after 15 minutes. Then start again on the device that opened it: once you have signed in here, you stay signed in.":
    "このウィンドウは 15 分で閉じます。そのときは、開いた元のデバイスでもう一度始めてください。ここで一度ログインしていれば、ログインしたままです。",
  "Mail open somewhere else?": "メールを別の場所で開いていますか？",
  "Copy the link there and paste it here, to sign in in this window.": "そちらでリンクをコピーし、ここに貼り付けると、このウィンドウでログインできます。",
  "The link opens in your browser, not in this app. To sign in here, copy the link and paste it below.": "リンクはこのアプリではなくブラウザで開きます。ここでログインするには、リンクをコピーして下に貼り付けてください。",
  "link from the e-mail": "メールのリンク",
  "That is not the link from the e-mail: copy all of it and paste it again.": "メールのリンクではないようです：全体をコピーして、もう一度貼り付けてください。",
  "you signed in in another tab": "別のタブでログインしました",
  "Go on there. This page follows by itself as soon as this browser is in your account.": "続きはそちらで行ってください。このブラウザがアカウントに入ると、このページも自動で進みます。",
  "Closed that tab?": "そのタブを閉じましたか？",
  "go on here": "ここで続ける",
  // Refusals, on either page (`email-sign-in-parts.tsx`)
  "Too many tries from this network. Try again in {{n}} s.": "このネットワークからの試行が多すぎます。{{n}} 秒後にもう一度お試しください。",
  "Too many tries from this network. Try again in {{n}} min.": "このネットワークからの試行が多すぎます。{{n}} 分後にもう一度お試しください。",
  "Droppen asks for a human check that this page cannot show. Sign in another way.": "Droppen が人による操作かどうかの確認を求めていますが、このページでは表示できません。別の方法でログインしてください。",
  "this link does not work any more": "このリンクはもう使えません",
  "this link was used to add a browser already": "このリンクはすでにブラウザの追加に使われています",
  // Opening one (`sign-in-link.tsx`)
  "your sign-in link": "ログイン用のリンク",
  "sign in to this account?": "このアカウントにログインしますか？",
  "This signs in the browser you are looking at: {{browser}}.": "ログインするのは、いま見ているこのブラウザです：{{browser}}。",
  "This signs in the browser you are looking at.": "ログインするのは、いま見ているこのブラウザです。",
  "Unless it was in your account before, it cannot show your sessions yet: next, a browser or phone already in your account lets it in, or you enter your recovery words and wait 24 hours.":
    "以前アカウントに入っていたブラウザでなければ、ログインしてもまだセッションは見られません：次に、すでにアカウントにあるブラウザかスマートフォンで許可するか、リカバリーワードを入力して 24 時間待ちます。",
  "You are in an app's own window, not in your browser.": "いま開いているのは、ブラウザではなくアプリ内のウィンドウです。",
  "Want another browser? Do not sign in here. Go back to the e-mail, press and hold the link, and open it in the browser you use: it works until it is used.":
    "別のブラウザを使いたい場合は、ここでログインしないでください。メールに戻ってリンクを長押しし、いつものブラウザで開いてください：使うまでは有効です。",
  "sign in here anyway": "それでもここでログイン",
  "Not your request? Close this page. Nothing has happened, and the link may be someone else's.": "心当たりがありませんか？このページを閉じてください。まだ何も起きていません。このリンクは他の人のものかもしれません。",
  "sign in another way": "別の方法でログイン",
  "you are already signed in": "すでにログインしています",
  "this browser already waits to be let in": "このブラウザはすでに許可を待っています",
  "The link was not used.": "リンクは使っていません。",
  "open Droppen": "Droppen を開く",
  "go on": "続ける",
  "this browser is signed in to another account": "このブラウザは別のアカウントにログインしています",
  "Signed in as": "ログイン中のアカウント",
  "The link is for": "リンクのアカウント",
  "A browser is in one account at a time. Signing out clears its offline copies and stops its notifications; signing in to that account again later opens it as before.":
    "1 つのブラウザで同時に使えるアカウントは 1 つです。ログアウトすると、オフラインコピーが消去され、通知も止まります。あとでそのアカウントにもう一度ログインすれば、元どおり使えます。",
  "sign out, then continue": "ログアウトして続ける",
  "this browser is signed in already": "このブラウザはすでにログインしています",
  "This browser is signed in already.": "このブラウザはすでにログインしています。",
  "Droppen could not check to which account, so the link was not used.": "どのアカウントか確認できなかったため、リンクは使っていません。",
  "open the link in the e-mail again": "メールのリンクをもう一度開いてください",
  "This page no longer has it. If you had not signed in with it yet, it still works.": "このページにはもう残っていません。まだログインに使っていなければ、引き続き有効です。",
  "send a new link": "新しいリンクを送る",
  "It ran out, was used, or ended when the way you sign in changed.": "期限切れか、使用済みか、ログイン方法の変更により無効になっています。",
  "If that was just now, the connection dropped before it finished.": "たった今のことであれば、完了する前に接続が切れました。",
  "this link cannot be used now": "このリンクはいま使えません",
  "the link could not be checked": "リンクを確認できませんでした",
  // After it: waiting to be let in (`pairing-screen.tsx`), the password (`password-settings.tsx`), the notice (`plan.tsx`)
  "No other browser or phone, and no recovery words?": "ほかのブラウザやスマートフォンも、リカバリーワードもない場合",
  "Then nobody can open the sessions stored in this account, not even Droppen, and the account cannot be started over yet. A device that runs AI cannot let this browser in, but its own sessions are still on it: open Droppen there.":
    "その場合、このアカウントに保存されたセッションは、Droppen を含め誰にも開けません。アカウントを初めからやり直すことも、まだできません。AI を実行できるデバイスでは、このブラウザを許可できませんが、そのデバイスのセッションはそこに残っています：そのデバイスで Droppen を開いてください。",
  "Don't know it?": "わからない場合",
  "Droppen cannot change it yet without the current password or one of your passkeys, and adding a passkey asks for the same. You can keep signing in with a link sent to your e-mail.":
    "現在のパスワードかパスキーがないと、まだ変更できません。パスキーの追加にも同じ確認が必要です。メールで届くリンクでのログインは、これからも使えます。",
  "Someone signed in to your account with a link sent to your e-mail, {{time}}.": "メールで届いたリンクを使って、あなたのアカウントへのログインがありました（{{time}}）。",
  "If it was not you, look in my devices for one you do not know, and secure your mailbox: change its password.": "心当たりがなければ、「マイデバイス」に見覚えのないデバイスがないか確認し、メールアカウントのパスワードを変更してください。",
};
