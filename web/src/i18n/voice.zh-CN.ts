// The zh-CN table of `voice.ts`, which says what it covers: a file of its
// own, so that it is in the zh-CN chunk alone (`lang-zh-CN.ts`).

export const voiceZhCN: Record<string, string> = {
  "voice input": "语音输入",
  "Voice input turns what you say into text with a speech-to-text provider; the default one is used. API keys are kept on this device and never shown again.":
    "语音输入用语音转文字服务商把你说的话转成文字，使用默认的那一个。API 密钥保存在这台设备上，不会再显示出来。",
  "This device’s Droppen version does not support voice input yet. Update Droppen on the device to set it up.":
    "这台设备上的 Droppen 版本还不支持语音输入。请先更新这台设备上的 Droppen 再设置。",
  "Voice input settings need a primary account login on a full device.": "语音输入设置需要在完整设备上用主账号登录。",
  "No voice providers yet. Add OpenAI, OpenRouter, Gemini, Fish Audio or an OpenAI-compatible address to use voice input.":
    "还没有语音服务商。添加 OpenAI、OpenRouter、Gemini、Fish Audio 或兼容 OpenAI 的地址后即可使用语音输入。",
  "add provider": "添加服务商",
  "limit reached ({{n}} providers)": "已达上限（{{n}} 个服务商）",
  "API key saved": "API 密钥已设置",
  "No API key: add one to use this provider": "缺少 API 密钥：添加后才能使用这个服务商",
  "language: auto": "语言：自动检测",
  "make default": "设为默认",
  "Delete voice provider": "删除语音服务商",
  "Delete {{name}}? Its API key is removed from this device at once.": "删除 {{name}}？它的 API 密钥会立即从这台设备上移除。",
  "The oldest provider left becomes the default.": "剩下最早添加的服务商会成为默认。",
  "Add voice provider": "添加语音服务商",
  "Edit voice provider · {{name}}": "编辑语音服务商 · {{name}}",
  "Custom (OpenAI-compatible)": "自定义（兼容 OpenAI）",
  provider: "服务商",
  "My speech server": "我的语音服务",
  "enter a name of at most 64 bytes, on one line": "请输入一行名称，最多 64 字节",
  "base URL (OpenAI-compatible)": "base URL（兼容 OpenAI）",
  "· https:// and a public address": "· 须为 https:// 公网地址",
  "enter the provider's base URL": "请输入服务商的 base URL",
  "enter a URL such as https://stt.example.com/v1": "请输入形如 https://stt.example.com/v1 的地址",
  "the base URL must start with https://": "base URL 必须以 https:// 开头",
  "put the key in the API key field, not in the URL": "请把密钥填在 API 密钥一栏，不要写进地址",
  "leave out the query string and fragment": "请去掉地址里的查询参数和 # 片段",
  "enter the API key again: a saved key is only sent to the address it was saved for":
    "请重新输入 API 密钥：已保存的密钥只会发往保存时的地址",
  "an API key is one word without spaces": "API 密钥应为不含空格的一串字符",
  "without a key this provider cannot transcribe; you can add it later": "没有密钥就无法转写，可以稍后再添加",
  "language hint": "语言提示",
  "· optional": "· 可选",
  "detect automatically": "自动检测",
  "use a language code such as zh or en-US, or leave it empty": "请填 zh、en-US 这样的语言代码，或留空",
  "a code such as zh or en-US": "例如 zh 或 en-US",
  "enter the model name: letters, digits and . _ : / - only": "请输入模型名，只能包含字母、数字和 . _ : / -",
  "the base URL must reach a public address, not a local or private one": "base URL 必须指向公网地址，不能是本地或内网地址",
  "this provider could not be saved: reload the page and try again": "无法保存这个服务商：请刷新页面后重试",
  "a provider was just added on another device: the list is up to date now, save again": "另一台设备刚刚添加了服务商，列表已更新，请再保存一次",
  "this provider was removed on another device: the list is up to date now": "这个服务商已在另一台设备上删除，列表已更新",
  "this provider was saved by a newer Droppen version: update Droppen on the device to change it":
    "这个服务商是由更新版本的 Droppen 保存的：请先更新这台设备上的 Droppen 再修改",
  "Recordings go from this device to the provider. The key is kept on this device and never shown again.":
    "录音会从这台设备发送给服务商。密钥保存在这台设备上，之后不会再显示。",
};
