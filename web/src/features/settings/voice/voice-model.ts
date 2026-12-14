/*
 * Pure domain helpers for Settings › Voice input: the provider presets, the
 * form draft, validation, and the `PUT /api/voice/providers/{id}` patch. No
 * DOM or React, so every rule is tested directly.
 *
 * The API key is write-only: the server says `hasKey` and never the key, so a
 * draft starts with an empty key and a patch carries `apiKey` only when the
 * user typed one.
 */
import type { components } from "@/api/schema";

export type VoiceProviderInfo = components["schemas"]["VoiceProviderInfo"];
export type VoiceProviderList = components["schemas"]["VoiceProviderList"];
export type VoiceProviderUpdate = components["schemas"]["VoiceProviderUpdate"];
export type VoiceProviderKind = components["schemas"]["VoiceProviderKind"];

/** As many providers as the server keeps per instance. */
export const MAX_VOICE_PROVIDERS = 16;
export const MAX_VOICE_LABEL = 64;
export const MAX_VOICE_MODEL = 128;

export type VoicePresetId = "openai" | "openrouter" | "gemini" | "fish" | "custom";

export interface VoicePreset {
  id: VoicePresetId;
  kind: VoiceProviderKind;
  /** The provider's own name; the custom preset's is a translation key. */
  label: string;
  /** Empty for the custom preset: the user gives the address. */
  baseUrl: string;
  /** Empty for the custom preset: the user names the model. */
  model: string;
  keyPlaceholder: string;
}

/** The presets the add form offers, OpenAI first (the default pick). */
export const VOICE_PRESETS: readonly VoicePreset[] = [
  {
    id: "openai",
    kind: "openai",
    label: "OpenAI",
    baseUrl: "https://api.openai.com/v1",
    model: "gpt-transcribe",
    keyPlaceholder: "sk-…",
  },
  {
    id: "openrouter",
    kind: "openai",
    label: "OpenRouter",
    baseUrl: "https://openrouter.ai/api/v1",
    model: "openai/gpt-transcribe",
    keyPlaceholder: "sk-or-…",
  },
  {
    id: "gemini",
    kind: "gemini",
    label: "Gemini",
    baseUrl: "https://generativelanguage.googleapis.com/v1beta",
    model: "gemini-transcribe-1",
    keyPlaceholder: "AIza…",
  },
  {
    id: "fish",
    kind: "fish",
    label: "Fish Audio",
    baseUrl: "https://api.fish.audio",
    model: "transcribe-2-pro",
    keyPlaceholder: "",
  },
  {
    id: "custom",
    kind: "openai",
    label: "Custom (OpenAI-compatible)",
    baseUrl: "",
    model: "",
    keyPlaceholder: "",
  },
];

export const DEFAULT_VOICE_PRESET: VoicePresetId = "openai";

export function voicePreset(id: VoicePresetId): VoicePreset {
  return VOICE_PRESETS.find((preset) => preset.id === id) ?? VOICE_PRESETS[0]!;
}

/**
 * The base URL as the server stores it: parsed (host lower-cased, a default
 * port dropped, a backslash read as `/`) and without trailing slashes, so
 * the form shows the address a request really goes to. Text that does not
 * parse is only trimmed; validation says what is wrong with it.
 */
export function normalizeBaseUrl(raw: string): string {
  const trimmed = raw.trim();
  let url = trimmed;
  try {
    url = new URL(trimmed).href;
  } catch {
    // Not a URL yet: keep what was typed.
  }
  return url.replace(/\/+$/, "");
}

/** Which preset a saved provider is: by its API, and for OpenAI's by its address. */
export function presetOf(provider: Pick<VoiceProviderInfo, "kind" | "baseUrl">): VoicePresetId {
  if (provider.kind === "gemini") return "gemini";
  if (provider.kind === "fish") return "fish";
  const base = normalizeBaseUrl(provider.baseUrl);
  if (base === voicePreset("openai").baseUrl) return "openai";
  if (base === voicePreset("openrouter").baseUrl) return "openrouter";
  return "custom";
}

/** A free id for a new provider of `preset`: `openai`, then `openai-2`, … */
export function voiceIdFor(preset: VoicePresetId, takenIds: ReadonlySet<string>): string {
  if (!takenIds.has(preset)) return preset;
  for (let n = 2; ; n++) {
    const id = `${preset}-${n}`;
    if (!takenIds.has(id)) return id;
  }
}

/** The address a provider sends to, without the path: what the list shows. */
export function voiceHost(baseUrl: string): string {
  try {
    return new URL(baseUrl).host;
  } catch {
    return baseUrl;
  }
}

export interface VoiceFormDraft {
  preset: VoicePresetId;
  label: string;
  baseUrl: string;
  /** What the user typed; empty keeps the stored key. Never prefilled. */
  apiKey: string;
  model: string;
  /** BCP 47 hint; empty detects the language. */
  language: string;
}

/** The form as it opens: a preset's defaults, or the provider as saved (key empty). */
export function initialVoiceDraft(existing: VoiceProviderInfo | null, preset: VoicePresetId = DEFAULT_VOICE_PRESET): VoiceFormDraft {
  if (existing) {
    return {
      preset: presetOf(existing),
      label: existing.label,
      baseUrl: existing.baseUrl,
      apiKey: "",
      model: existing.model,
      language: existing.language ?? "",
    };
  }
  const picked = voicePreset(preset);
  return {
    preset: picked.id,
    label: picked.id === "custom" ? "" : picked.label,
    baseUrl: picked.baseUrl,
    apiKey: "",
    model: picked.model,
    language: "",
  };
}

/** Another preset picked on the add form: its address and model, and its name unless one was typed. */
export function switchVoicePreset(draft: VoiceFormDraft, next: VoicePresetId): VoiceFormDraft {
  const from = voicePreset(draft.preset);
  const to = voicePreset(next);
  const typedLabel = draft.label.trim() !== "" && draft.label !== (from.id === "custom" ? "" : from.label);
  return {
    ...draft,
    preset: to.id,
    label: typedLabel ? draft.label : to.id === "custom" ? "" : to.label,
    baseUrl: to.baseUrl,
    model: to.model,
  };
}

export type VoiceBaseUrlError = "empty" | "invalid" | "https" | "credentials" | "query";

/** The base URL's shape; the server also refuses private and local hosts. */
export function validateVoiceBaseUrl(raw: string): VoiceBaseUrlError | null {
  const url = normalizeBaseUrl(raw);
  if (!url) return "empty";
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return "invalid";
  }
  if (parsed.protocol !== "https:" || !parsed.hostname) return "https";
  if (parsed.username || parsed.password) return "credentials";
  if (parsed.search || parsed.hash || url.includes("?") || url.includes("#")) return "query";
  return null;
}

const LANGUAGE_RE = /^[A-Za-z]{2,3}(-[A-Za-z0-9]{1,8})*$/;

/** A language hint: empty (detect) or a code such as `zh` or `en-US`. */
export function validVoiceLanguage(raw: string): boolean {
  const tag = raw.trim();
  return tag === "" || (tag.length <= 35 && LANGUAGE_RE.test(tag));
}

const MODEL_RE = /^[A-Za-z0-9._:/-]+$/;

/**
 * A model name as the server takes it: letters, digits and `. _ : / -`, at
 * most 128 characters, and no empty, `.` or `..` part between slashes (it
 * goes into a request path or header).
 */
export function validVoiceModel(raw: string): boolean {
  const model = raw.trim();
  return (
    model.length <= MAX_VOICE_MODEL &&
    MODEL_RE.test(model) &&
    model.split("/").every((part) => part !== "" && part !== "." && part !== "..")
  );
}

/** An API key as typed: empty (keep) or one word of printable ASCII. */
export function validVoiceKey(raw: string): boolean {
  const key = raw.trim();
  return /^[\x21-\x7e]*$/.test(key) && key.length <= 4096;
}

/** A display name: one line, not empty (the list shows it), at most 64 bytes. */
export function validVoiceLabel(raw: string): boolean {
  const label = raw.trim();
  const control = [...label].some((char) => {
    const code = char.codePointAt(0) ?? 0;
    return code < 0x20 || (code >= 0x7f && code <= 0x9f);
  });
  return label !== "" && !control && new TextEncoder().encode(label).length <= MAX_VOICE_LABEL;
}

/**
 * Whether the edit moves a provider that has a key to another address: the
 * server then needs the key again, so the form asks for it first.
 */
export function needsKeyAgain(draft: VoiceFormDraft, existing: VoiceProviderInfo | null): boolean {
  if (!existing?.hasKey || draft.apiKey.trim() !== "") return false;
  return normalizeBaseUrl(draft.baseUrl) !== normalizeBaseUrl(existing.baseUrl);
}

export interface VoiceDraftErrors {
  label: boolean;
  baseUrl: VoiceBaseUrlError | null;
  apiKey: boolean;
  keyAgain: boolean;
  model: boolean;
  language: boolean;
}

export function voiceDraftErrors(draft: VoiceFormDraft, existing: VoiceProviderInfo | null): VoiceDraftErrors {
  return {
    label: !validVoiceLabel(draft.label),
    baseUrl: draft.preset === "custom" ? validateVoiceBaseUrl(draft.baseUrl) : null,
    apiKey: !validVoiceKey(draft.apiKey),
    keyAgain: needsKeyAgain(draft, existing),
    model: !validVoiceModel(draft.model),
    language: !validVoiceLanguage(draft.language),
  };
}

export function hasVoiceDraftErrors(errors: VoiceDraftErrors): boolean {
  return errors.label || errors.baseUrl !== null || errors.apiKey || errors.keyAgain || errors.model || errors.language;
}

/**
 * The request body: everything on create, only what changed on edit. The key
 * goes only when typed; an empty language goes as `""` to detect it again.
 */
export function buildVoicePatch(draft: VoiceFormDraft, existing: VoiceProviderInfo | null): VoiceProviderUpdate {
  const preset = voicePreset(draft.preset);
  const label = draft.label.trim();
  const baseUrl = draft.preset === "custom" ? normalizeBaseUrl(draft.baseUrl) : preset.baseUrl;
  const model = draft.model.trim();
  const language = draft.language.trim();
  const apiKey = draft.apiKey.trim();
  const patch: VoiceProviderUpdate = {};
  if (!existing) {
    patch.kind = preset.kind;
    patch.label = label;
    patch.baseUrl = baseUrl;
    patch.model = model;
    if (language) patch.language = language;
  } else {
    if (label !== existing.label) patch.label = label;
    if (draft.preset === "custom" && baseUrl !== normalizeBaseUrl(existing.baseUrl)) patch.baseUrl = baseUrl;
    if (model !== existing.model) patch.model = model;
    if (language !== (existing.language ?? "")) patch.language = language;
  }
  if (apiKey) patch.apiKey = apiKey;
  return patch;
}

export function hasVoicePatchChanges(patch: VoiceProviderUpdate): boolean {
  return Object.keys(patch).length > 0;
}

/**
 * Mirrors `PROVIDER_HOSTS` in `crates/droppen-drive/src/voice/transcribe.rs`:
 * the four official provider hosts that always refuse transcription requests
 * without an API key. Custom / self-hosted endpoints outside this set may
 * transcribe without a stored key.
 */
const VOICE_KEY_REQUIRED_HOSTS: ReadonlySet<string> = new Set([
  "api.openai.com",
  "openrouter.ai",
  "generativelanguage.googleapis.com",
  "api.fish.audio",
]);

/**
 * Mirrors `host_of` in `crates/droppen-drive/src/voice/transcribe.rs`:
 * lower-cased hostname without port or trailing root dot(s).
 */
function voiceProviderHostname(baseUrl: string): string | null {
  try {
    return new URL(baseUrl).hostname.replace(/\.+$/, "").toLowerCase();
  } catch {
    return null;
  }
}

/**
 * Mirrors `needs_key` in `crates/droppen-drive/src/voice/transcribe.rs`:
 * whether `baseUrl` targets one of the four official hosts in `PROVIDER_HOSTS`
 * that require an API key. Unparseable or empty URLs fail closed.
 */
export function voiceProviderNeedsKey(baseUrl: string): boolean {
  const host = voiceProviderHostname(baseUrl);
  if (!host) return true;
  return VOICE_KEY_REQUIRED_HOSTS.has(host);
}

/**
 * Whether the provider list has an active default provider ready for
 * transcription: `POST /api/voice/transcribe` (without `?provider=`) uses
 * `defaultId`, and accepts a provider without an API key when its host is not
 * in `PROVIDER_HOSTS` (`crates/droppen-drive/src/voice/transcribe.rs`).
 */
export function hasAvailableVoiceProvider(list: VoiceProviderList | null | undefined): boolean {
  if (!list?.defaultId) return false;
  const provider = list.providers.find((item) => item.id === list.defaultId);
  if (!provider) return false;
  return provider.hasKey || !voiceProviderNeedsKey(provider.baseUrl);
}
