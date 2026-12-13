/**
 * Synthetic voice input providers and their mock `/api/voice/*` routes, kept
 * apart from `mock-transport.ts`. Every value is made up: no provider is ever
 * called, and the keys behind `hasKey` do not exist — the mock, like the real
 * server, never returns one. A recording sent to the mock transcription route
 * is checked as the server checks it and answered with synthetic text, or
 * with the refusal a scenario (or the PreviewBar's "Voice answer") chose.
 */
import type { components, paths } from "@/api/schema";
import type { PaneNode } from "@/app/pane-tree";
import type { Clock } from "./datasets/common";
import type { TypedRouter } from "./typed-router";

type VoiceProviderInfo = components["schemas"]["VoiceProviderInfo"];
type VoiceProviderKind = components["schemas"]["VoiceProviderKind"];
export type VoiceProviderList = components["schemas"]["VoiceProviderList"];

/** The id of the custom (OpenAI-compatible) provider, opened by `settings-voice-edit`. */
export const VOICE_CUSTOM_PROVIDER_ID = "custom";

/** A screen with two sessions side by side, each composer with its own microphone button. */
export function createVoiceSplitScreens(clock: Clock): components["schemas"]["ScreenList"] {
  const layout: PaneNode = {
    type: "split",
    id: "split-voice",
    direction: "row",
    ratio: 0.5,
    children: [
      { type: "leaf", id: "pane-voice-checkout", content: { kind: "session", source: "claude", id: "sess-checkout-retry" } },
      { type: "leaf", id: "pane-voice-search", content: { kind: "session", source: "codex", id: "sess-search-index" } },
    ],
  };
  return {
    listRevision: 1,
    screens: [
      {
        id: "scr-voice-split",
        title: "Checkout and search",
        emoji: "🎙️",
        layout,
        revision: 1,
        createdAt: clock.hoursAgo(2),
        updatedAt: clock.minutesAgo(5),
      },
    ],
  };
}

/** No providers: what a fresh instance shows. */
export function createEmptyVoiceProviders(): VoiceProviderList {
  return { providers: [] };
}

/**
 * Four providers: OpenAI as the default with a key, Gemini without one, a
 * custom OpenAI-compatible address with a language hint, and Fish Audio.
 */
export function createVoiceProviders(clock: Clock): VoiceProviderList {
  return {
    defaultId: "openai",
    providers: [
      {
        id: "openai",
        kind: "openai",
        label: "OpenAI",
        baseUrl: "https://api.openai.com/v1",
        model: "gpt-transcribe",
        hasKey: true,
        createdAt: clock.daysAgo(9),
        updatedAt: clock.daysAgo(9),
      },
      {
        id: "gemini",
        kind: "gemini",
        label: "Gemini",
        baseUrl: "https://generativelanguage.googleapis.com/v1beta",
        model: "gemini-transcribe-1",
        hasKey: false,
        createdAt: clock.daysAgo(6),
        updatedAt: clock.daysAgo(6),
      },
      {
        id: VOICE_CUSTOM_PROVIDER_ID,
        kind: "openai",
        label: "Team speech server",
        baseUrl: "https://stt.example.com/v1",
        model: "whisper-large-v3",
        language: "zh",
        hasKey: true,
        createdAt: clock.daysAgo(3),
        updatedAt: clock.hoursAgo(5),
      },
      {
        id: "fish",
        kind: "fish",
        label: "Fish Audio",
        baseUrl: "https://api.fish.audio",
        model: "transcribe-2-pro",
        language: "en",
        hasKey: true,
        createdAt: clock.daysAgo(1),
        updatedAt: clock.daysAgo(1),
      },
    ],
  };
}

/**
 * Sixteen providers, as many as an instance keeps: the four above and twelve
 * more OpenAI-compatible addresses, so the add button says the limit is
 * reached.
 */
export function createFullVoiceProviders(clock: Clock): VoiceProviderList {
  const four = createVoiceProviders(clock);
  const more = Array.from({ length: MAX_PROVIDERS - four.providers.length }, (_, i): VoiceProviderInfo => {
    const n = i + 2;
    return {
      id: `custom-${n}`,
      kind: "openai",
      label: `Speech server ${n}`,
      baseUrl: `https://stt-${n}.example.com/v1`,
      model: "whisper-large-v3",
      hasKey: true,
      createdAt: clock.hoursAgo(20 - i),
      updatedAt: clock.hoursAgo(20 - i),
    };
  });
  return { ...four, providers: [...four.providers, ...more] };
}

/** As many providers as the server keeps. */
const MAX_PROVIDERS = 16;

/** What the mock transcription route answers: the synthetic text, or one of the device's refusals. */
export type VoiceAnswerPreset =
  | "text"
  | "invalid_key"
  | "missing_key"
  | "out_of_credit"
  | "rate_limited"
  | "unsupported_audio"
  | "too_long"
  | "upstream_rejected"
  | "upstream_unavailable"
  | "network"
  | "voice_base_url_not_public";

export const VOICE_ANSWER_PRESETS: readonly VoiceAnswerPreset[] = [
  "text",
  "invalid_key",
  "missing_key",
  "out_of_credit",
  "rate_limited",
  "unsupported_audio",
  "too_long",
  "upstream_rejected",
  "upstream_unavailable",
  "network",
  "voice_base_url_not_public",
];

/** How `POST /api/voice/transcribe` answers: after `holdMs` (`Infinity`: it never does), with `answer`. */
export interface VoiceTranscribeMock {
  answer: VoiceAnswerPreset;
  holdMs: number;
  /** Recordings that reached the route. */
  received: number;
  /** Of those, the ones whose request was aborted while the route held its answer. */
  aborted: number;
}

export function createVoiceTranscribeMock(): VoiceTranscribeMock {
  return { answer: "text", holdMs: 900, received: 0, aborted: 0 };
}

/** The synthetic transcript every recording comes back as. */
export const VOICE_PREVIEW_TRANSCRIPT = "check why the login page answers 500 after the session expires";

/** Each refusal as the device sends it: status, and a provider's own (synthetic) words where it has some. */
const REFUSALS: Record<
  Exclude<VoiceAnswerPreset, "text">,
  { status: 400 | 409 | 413 | 429 | 502 | 503; code?: string; detail?: string; hint?: string }
> = {
  invalid_key: { status: 502, detail: "Incorrect API key provided: sk-…[redacted]" },
  // The device's own refusal: no key saved for the provider, nothing sent.
  missing_key: { status: 409, code: "invalid_key", hint: "no API key is saved for this provider" },
  out_of_credit: { status: 502, detail: "You exceeded your current quota, please check your plan and billing details." },
  rate_limited: { status: 429, detail: "Rate limit reached for requests" },
  unsupported_audio: { status: 400, detail: "Audio file might be corrupted or unsupported" },
  too_long: { status: 413, hint: "the recording must be at most 120 seconds long" },
  upstream_rejected: { status: 502, detail: "Request blocked in this region" },
  upstream_unavailable: { status: 503, detail: "The server is overloaded" },
  network: { status: 502 },
  voice_base_url_not_public: { status: 409, hint: "the provider's address resolves to an address that is not public" },
};

/** Whether `wav` is what the route takes: 16 kHz mono 16-bit PCM, the RIFF size the file's, one data chunk after fmt. */
function acceptableWav(wav: Uint8Array): boolean {
  if (wav.length < 44) return false;
  const view = new DataView(wav.buffer, wav.byteOffset, wav.byteLength);
  const word = (at: number) => String.fromCharCode(...wav.subarray(at, at + 4));
  return (
    word(0) === "RIFF" &&
    view.getUint32(4, true) === wav.length - 8 &&
    word(8) === "WAVE" &&
    word(12) === "fmt " &&
    view.getUint16(20, true) === 1 &&
    view.getUint16(22, true) === 1 &&
    view.getUint32(24, true) === 16_000 &&
    view.getUint16(34, true) === 16 &&
    word(36) === "data" &&
    view.getUint32(40, true) === wav.length - 44
  );
}

/** Wait `ms` (`Infinity`: for ever), or until the request is aborted. */
function hold(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    if (signal.aborted) return reject(new DOMException("aborted", "AbortError"));
    if (Number.isFinite(ms)) setTimeout(resolve, ms);
    signal.addEventListener("abort", () => reject(new DOMException("aborted", "AbortError")), { once: true });
  });
}

const KIND_DEFAULTS: Record<VoiceProviderKind, { baseUrl: string; model: string; label: string }> = {
  openai: { baseUrl: "https://api.openai.com/v1", model: "gpt-transcribe", label: "OpenAI" },
  gemini: { baseUrl: "https://generativelanguage.googleapis.com/v1beta", model: "gemini-transcribe-1", label: "Gemini" },
  fish: { baseUrl: "https://api.fish.audio", model: "transcribe-2-pro", label: "Fish Audio" },
};

/** The base URL as the server stores it: parsed and without trailing slashes. */
function normalizeBaseUrl(raw: string): string {
  const trimmed = raw.trim();
  try {
    return new URL(trimmed).href.replace(/\/+$/, "");
  } catch {
    return trimmed.replace(/\/+$/, "");
  }
}

/** The shape of the server's base URL rule: `https://` to a host that is not local or private. */
function acceptableBaseUrl(raw: string): boolean {
  try {
    const url = new URL(raw);
    const host = url.hostname.toLowerCase();
    const local =
      host === "localhost" ||
      host.endsWith(".local") ||
      host.endsWith(".internal") ||
      /^\d+\.\d+\.\d+\.\d+$/.test(host) ||
      host.startsWith("[");
    return url.protocol === "https:" && !local && !url.username && !url.password && !url.search && !url.hash;
  } catch {
    return false;
  }
}

/** The server's model rule: `[A-Za-z0-9._:/-]`, at most 128, no empty, `.` or `..` part. */
function acceptableModel(model: string): boolean {
  return (
    model.length <= 128 &&
    /^[A-Za-z0-9._:/-]+$/.test(model) &&
    model.split("/").every((part) => part !== "" && part !== "." && part !== "..")
  );
}

/**
 * Register the voice routes on the mock server's router, over
 * `state.voiceProviders`. Refusals carry the server's `voice_*` codes, which
 * the client words in the reader's language.
 */
export function registerVoiceRoutes(
  router: TypedRouter<paths>,
  state: { voiceProviders: VoiceProviderList; voiceProvidersDown?: boolean; voiceTranscribe: VoiceTranscribeMock },
): void {
  // Raw: a 503 is no answer the route documents, but one a device behind a broken channel gives.
  router.onRaw("get", "/api/voice/providers", () =>
    state.voiceProvidersDown
      ? Response.json({ error: "unavailable", hint: "the device could not be reached" }, { status: 503 })
      : Response.json(state.voiceProviders satisfies VoiceProviderList),
  );

  router.on("post", "/api/voice/transcribe", async ({ request, reply }) => {
    const list = state.voiceProviders;
    if (list.providers.length === 0) {
      return reply(409, { error: "voice_no_provider", hint: "no voice input provider is configured" } as { error: string });
    }
    state.voiceTranscribe.received++;
    const audio = (await request.formData()).get("audio");
    const wav = audio instanceof Blob ? new Uint8Array(await audio.arrayBuffer()) : new Uint8Array();
    if (!acceptableWav(wav)) {
      return reply(400, { error: "unsupported_audio", hint: "the recording must be a WAV file of 16 kHz mono 16-bit PCM" } as { error: string });
    }
    const { answer, holdMs } = state.voiceTranscribe;
    try {
      await hold(holdMs, request.signal);
    } catch (error) {
      state.voiceTranscribe.aborted++;
      throw error;
    }
    if (answer === "text") return { text: VOICE_PREVIEW_TRANSCRIPT, providerId: list.defaultId ?? list.providers[0]?.id ?? "openai" };
    const refusal = REFUSALS[answer];
    const body = { error: refusal.code ?? answer, ...(refusal.detail ? { detail: refusal.detail } : {}), ...(refusal.hint ? { hint: refusal.hint } : {}) };
    return reply(refusal.status, body as { error: string });
  });

  router.on("put", "/api/voice/providers/{id}", ({ params, query, body, reply }) => {
    const list = state.voiceProviders;
    const existing = list.providers.find((provider) => provider.id === params.id);
    const create = query.create === "true";
    if (create && existing) return reply(409, { error: "voice_provider_exists" });
    if (!create && !existing) return reply(404, { error: "voice_provider_not_found" });
    if (!existing && list.providers.length >= MAX_PROVIDERS) return reply(400, { error: "voice_too_many_providers" });
    const kind = body.kind ?? existing?.kind;
    if (!kind) return reply(400, { error: "voice_kind_required" });
    const defaults = KIND_DEFAULTS[kind];
    const kindChanged = existing !== undefined && kind !== existing.kind;
    const baseUrl = normalizeBaseUrl(body.baseUrl ?? (kindChanged || !existing ? defaults.baseUrl : existing.baseUrl));
    if (!acceptableBaseUrl(baseUrl)) return reply(400, { error: "voice_base_url_not_public" });
    const model = body.model?.trim() || (kindChanged || !existing ? defaults.model : existing.model);
    if (!acceptableModel(model)) return reply(400, { error: "voice_invalid_model" });
    const moved = existing !== undefined && (kindChanged || baseUrl !== existing.baseUrl);
    if (moved && existing.hasKey && body.apiKey === undefined) return reply(400, { error: "voice_key_required" });
    const now = new Date().toISOString();
    const language = body.language !== undefined ? body.language.trim() : (existing?.language ?? "");
    const saved: VoiceProviderInfo = {
      id: params.id,
      kind,
      label: body.label !== undefined ? body.label.trim() || defaults.label : (existing?.label ?? defaults.label),
      baseUrl,
      model,
      ...(language ? { language } : {}),
      hasKey: body.apiKey !== undefined ? body.apiKey.trim() !== "" : (existing?.hasKey ?? false),
      createdAt: existing?.createdAt ?? now,
      updatedAt: now,
    };
    const providers = existing
      ? list.providers.map((provider) => (provider.id === params.id ? saved : provider))
      : [...list.providers, saved];
    const defaultValid = list.defaultId !== undefined && list.providers.some((p) => p.id === list.defaultId);
    state.voiceProviders = {
      providers,
      ...(defaultValid ? { defaultId: list.defaultId } : existing ? {} : { defaultId: saved.id }),
    };
    return saved;
  });

  router.on("delete", "/api/voice/providers/{id}", ({ params, reply }) => {
    const list = state.voiceProviders;
    if (!list.providers.some((provider) => provider.id === params.id)) {
      return reply(404, { error: "voice_provider_not_found" });
    }
    const providers = list.providers.filter((provider) => provider.id !== params.id);
    const defaultId = list.defaultId === params.id ? providers[0]?.id : list.defaultId;
    state.voiceProviders = { providers, ...(defaultId ? { defaultId } : {}) };
    return { accepted: true };
  });

  router.on("put", "/api/voice/default", ({ body, reply }) => {
    if (!state.voiceProviders.providers.some((provider) => provider.id === body.id)) {
      return reply(404, { error: "voice_provider_not_found" });
    }
    state.voiceProviders = { ...state.voiceProviders, defaultId: body.id };
    return state.voiceProviders;
  });
}
