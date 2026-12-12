// The ja table of `voice.ts`, which says what it covers: a file of its own,
// so that it is in the ja chunk alone (`lang-ja.ts`).

export const voiceJa: Record<string, string> = {
  "voice input": "音声入力",
  "Voice input turns what you say into text with a speech-to-text provider; the default one is used. API keys are kept on this device and never shown again.":
    "音声入力は、話した内容を音声認識プロバイダーでテキストにします。既定のプロバイダーが使われます。API キーはこのデバイスに保存され、二度と表示されません。",
  "This device’s Droppen version does not support voice input yet. Update Droppen on the device to set it up.":
    "このデバイスの Droppen はまだ音声入力に対応していません。デバイスの Droppen を更新してから設定してください。",
  "Voice input settings need a primary account login on a full device.":
    "音声入力の設定には、フル機能のデバイスでのメインアカウントのログインが必要です。",
  "No voice providers yet. Add OpenAI, OpenRouter, Gemini, Fish Audio or an OpenAI-compatible address to use voice input.":
    "音声プロバイダーはまだありません。OpenAI、OpenRouter、Gemini、Fish Audio、または OpenAI 互換のアドレスを追加すると音声入力を使えます。",
  "add provider": "プロバイダーを追加",
  "limit reached ({{n}} providers)": "上限に達しました（{{n}} 件）",
  "API key saved": "API キー設定済み",
  "No API key: add one to use this provider": "API キーがありません：追加するとこのプロバイダーを使えます",
  "language: auto": "言語：自動検出",
  "make default": "既定にする",
  "Delete voice provider": "音声プロバイダーを削除",
  "Delete {{name}}? Its API key is removed from this device at once.":
    "{{name}} を削除しますか？ API キーはすぐにこのデバイスから消去されます。",
  "The oldest provider left becomes the default.": "残っている中で最も古いプロバイダーが既定になります。",
  "Add voice provider": "音声プロバイダーを追加",
  "Edit voice provider · {{name}}": "音声プロバイダーを編集 · {{name}}",
  "Custom (OpenAI-compatible)": "カスタム（OpenAI 互換）",
  provider: "プロバイダー",
  "My speech server": "自分の音声サーバー",
  "enter a name of at most 64 bytes, on one line": "1 行、64 バイト以内の名前を入力してください",
  "base URL (OpenAI-compatible)": "base URL（OpenAI 互換）",
  "· https:// and a public address": "· https:// の公開アドレス",
  "enter the provider's base URL": "プロバイダーの base URL を入力してください",
  "enter a URL such as https://stt.example.com/v1": "https://stt.example.com/v1 のような URL を入力してください",
  "the base URL must start with https://": "base URL は https:// で始めてください",
  "put the key in the API key field, not in the URL": "キーは URL ではなく API キー欄に入力してください",
  "leave out the query string and fragment": "クエリ文字列とフラグメントは含めないでください",
  "enter the API key again: a saved key is only sent to the address it was saved for":
    "API キーをもう一度入力してください：保存済みのキーは保存時のアドレスにしか送られません",
  "an API key is one word without spaces": "API キーは空白を含まない文字列です",
  "without a key this provider cannot transcribe; you can add it later": "キーがないと文字起こしできません。後から追加できます",
  "language hint": "言語ヒント",
  "· optional": "· 任意",
  "detect automatically": "自動検出",
  "use a language code such as zh or en-US, or leave it empty": "zh や en-US のような言語コードを入力するか、空欄にしてください",
  "a code such as zh or en-US": "例：zh、en-US",
  "enter the model name: letters, digits and . _ : / - only": "モデル名を入力してください（英数字と . _ : / - のみ）",
  "the base URL must reach a public address, not a local or private one": "base URL はローカルやプライベートではなく、公開されたアドレスを指定してください",
  "this provider could not be saved: reload the page and try again": "このプロバイダーを保存できませんでした。ページを再読み込みしてからもう一度お試しください",
  "a provider was just added on another device: the list is up to date now, save again":
    "別のデバイスでプロバイダーが追加されました。一覧を更新したので、もう一度保存してください",
  "this provider was removed on another device: the list is up to date now": "このプロバイダーは別のデバイスで削除されました。一覧を更新しました",
  "this provider was saved by a newer Droppen version: update Droppen on the device to change it":
    "このプロバイダーは新しいバージョンの Droppen で保存されています。変更するにはデバイスの Droppen を更新してください",
  "Recordings go from this device to the provider. The key is kept on this device and never shown again.":
    "録音はこのデバイスからプロバイダーに送られます。キーはこのデバイスに保存され、二度と表示されません。",
};
