// The zh-TW table of `voice.ts`, which says what it covers: a file of its
// own, so that it is in the zh-TW chunk alone (`lang-zh-TW.ts`).

export const voiceZhTW: Record<string, string> = {
  "voice input": "語音輸入",
  "Voice input turns what you say into text with a speech-to-text provider; the default one is used. API keys are kept on this device and never shown again.":
    "語音輸入用語音轉文字服務商把你說的話轉成文字，使用預設的那一個。API 金鑰保存在這台裝置上，不會再顯示出來。",
  "This device’s Droppen version does not support voice input yet. Update Droppen on the device to set it up.":
    "這台裝置上的 Droppen 版本還不支援語音輸入。請先更新這台裝置上的 Droppen 再設定。",
  "Voice input settings need a primary account login on a full device.": "語音輸入設定需要在完整裝置上用主帳號登入。",
  "No voice providers yet. Add OpenAI, OpenRouter, Gemini, Fish Audio or an OpenAI-compatible address to use voice input.":
    "還沒有語音服務商。新增 OpenAI、OpenRouter、Gemini、Fish Audio 或相容 OpenAI 的位址後即可使用語音輸入。",
  "add provider": "新增服務商",
  "limit reached ({{n}} providers)": "已達上限（{{n}} 個服務商）",
  "API key saved": "API 金鑰已設定",
  "No API key: add one to use this provider": "缺少 API 金鑰：新增後才能使用這個服務商",
  "language: auto": "語言：自動偵測",
  "make default": "設為預設",
  "Delete voice provider": "刪除語音服務商",
  "Delete {{name}}? Its API key is removed from this device at once.": "刪除 {{name}}？它的 API 金鑰會立即從這台裝置上移除。",
  "The oldest provider left becomes the default.": "剩下最早新增的服務商會成為預設。",
  "Add voice provider": "新增語音服務商",
  "Edit voice provider · {{name}}": "編輯語音服務商 · {{name}}",
  "Custom (OpenAI-compatible)": "自訂（相容 OpenAI）",
  provider: "服務商",
  "My speech server": "我的語音服務",
  "enter a name of at most 64 bytes, on one line": "請輸入一行名稱，最多 64 位元組",
  "base URL (OpenAI-compatible)": "base URL（相容 OpenAI）",
  "· https:// and a public address": "· 須為 https:// 公開位址",
  "enter the provider's base URL": "請輸入服務商的 base URL",
  "enter a URL such as https://stt.example.com/v1": "請輸入形如 https://stt.example.com/v1 的位址",
  "the base URL must start with https://": "base URL 必須以 https:// 開頭",
  "put the key in the API key field, not in the URL": "請把金鑰填在 API 金鑰一欄，不要寫進位址",
  "leave out the query string and fragment": "請去掉位址裡的查詢參數和 # 片段",
  "enter the API key again: a saved key is only sent to the address it was saved for":
    "請重新輸入 API 金鑰：已儲存的金鑰只會送往儲存時的位址",
  "an API key is one word without spaces": "API 金鑰應為不含空格的一串字元",
  "without a key this provider cannot transcribe; you can add it later": "沒有金鑰就無法轉寫，可以稍後再新增",
  "language hint": "語言提示",
  "· optional": "· 選填",
  "detect automatically": "自動偵測",
  "use a language code such as zh or en-US, or leave it empty": "請填 zh、en-US 這樣的語言代碼，或留空",
  "a code such as zh or en-US": "例如 zh 或 en-US",
  "enter the model name: letters, digits and . _ : / - only": "請輸入模型名稱，只能包含字母、數字和 . _ : / -",
  "the base URL must reach a public address, not a local or private one": "base URL 必須指向公開網路位址，不能是本地或內部網路位址",
  "this provider could not be saved: reload the page and try again": "無法儲存這個服務商：請重新整理頁面後再試",
  "a provider was just added on another device: the list is up to date now, save again": "另一台裝置剛剛新增了服務商，列表已更新，請再儲存一次",
  "this provider was removed on another device: the list is up to date now": "這個服務商已在另一台裝置上刪除，列表已更新",
  "this provider was saved by a newer Droppen version: update Droppen on the device to change it":
    "這個服務商是由較新版本的 Droppen 儲存的：請先更新這台裝置上的 Droppen 再修改",
  "Recordings go from this device to the provider. The key is kept on this device and never shown again.":
    "錄音會從這台裝置傳送給服務商。金鑰保存在這台裝置上，之後不會再顯示。",
};
