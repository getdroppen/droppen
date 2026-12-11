/**
 * Synthetic voice input providers and their mock `/api/voice/*` routes, kept
 * apart from `mock-transport.ts`. Every value is made up: no provider is ever
 * called, and the keys behind `hasKey` do not exist — the mock, like the real
 * server, never returns one.
 */
import type { components, paths } from "@/api/schema";
import type { Clock } from "./datasets/common";
import type { TypedRouter } from "./typed-router";

type VoiceProviderInfo = components["schemas"]["VoiceProviderInfo"];
type VoiceProviderKind = components["schemas"]["VoiceProviderKind"];
export type VoiceProviderList = components["schemas"]["VoiceProviderList"];

/** The id of the custom (OpenAI-compatible) provider, opened by `settings-voice-edit`. */
export const VOICE_CUSTOM_PROVIDER_ID = "custom";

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

const KIND_DEFAULTS: Record<VoiceProviderKind, { baseUrl: string; model: string; label: string }> = {
  openai: { baseUrl: "https://api.openai.com/v1", model: "gpt-transcribe", label: "OpenAI" },
  gemini: { baseUrl: "https://generativelanguage.googleapis.com/v1beta", model: "gemini-transcribe-1", label: "Gemini" },
  fish: { baseUrl: "https://api.fish.audio", model: "transcribe-2-pro", label: "Fish Audio" },
};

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

/** Register the voice routes on the mock server's router, over `state.voiceProviders`. */
export function registerVoiceRoutes(
  router: TypedRouter<paths>,
  state: { voiceProviders: VoiceProviderList },
): void {
  router.on("get", "/api/voice/providers", () => state.voiceProviders);

  router.on("put", "/api/voice/providers/{id}", ({ params, body, reply }) => {
    const list = state.voiceProviders;
    const existing = list.providers.find((provider) => provider.id === params.id);
    const kind = body.kind ?? existing?.kind;
    if (!kind) return reply(400, { error: "kind is required when adding a voice provider" });
    const defaults = KIND_DEFAULTS[kind];
    const kindChanged = existing !== undefined && kind !== existing.kind;
    const baseUrl = (body.baseUrl ?? (kindChanged || !existing ? defaults.baseUrl : existing.baseUrl)).trim().replace(/\/+$/, "");
    if (!acceptableBaseUrl(baseUrl)) {
      return reply(400, { error: "the base URL must use https:// and a public host name" });
    }
    const moved = existing !== undefined && (kindChanged || baseUrl !== existing.baseUrl);
    if (moved && existing.hasKey && body.apiKey === undefined) {
      return reply(400, {
        error: "enter the API key again: a stored key is only sent to the provider and address it was saved for",
      });
    }
    const now = new Date().toISOString();
    const language = body.language !== undefined ? body.language.trim() : (existing?.language ?? "");
    const saved: VoiceProviderInfo = {
      id: params.id,
      kind,
      label: body.label !== undefined ? body.label.trim() || defaults.label : (existing?.label ?? defaults.label),
      baseUrl,
      model: body.model?.trim() || (kindChanged || !existing ? defaults.model : existing.model),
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
      return reply(404, { error: "no such voice provider" });
    }
    const providers = list.providers.filter((provider) => provider.id !== params.id);
    const defaultId = list.defaultId === params.id ? providers[0]?.id : list.defaultId;
    state.voiceProviders = { providers, ...(defaultId ? { defaultId } : {}) };
    return { accepted: true };
  });

  router.on("put", "/api/voice/default", ({ body, reply }) => {
    if (!state.voiceProviders.providers.some((provider) => provider.id === body.id)) {
      return reply(404, { error: "no such voice provider" });
    }
    state.voiceProviders = { ...state.voiceProviders, defaultId: body.id };
    return state.voiceProviders;
  });
}
