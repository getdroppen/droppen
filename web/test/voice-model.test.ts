// The pure rules of Settings › Voice input (`features/settings/voice/voice-model.ts`):
// presets, ids, validation and the patch a save sends — above all that the
// key goes only when typed.
import assert from "node:assert/strict";
import test from "node:test";
import {
  buildVoicePatch,
  hasVoiceDraftErrors,
  initialVoiceDraft,
  needsKeyAgain,
  normalizeBaseUrl,
  presetOf,
  switchVoicePreset,
  validateVoiceBaseUrl,
  validVoiceKey,
  validVoiceLabel,
  validVoiceLanguage,
  validVoiceModel,
  voiceDraftErrors,
  voiceHost,
  voiceIdFor,
  type VoiceProviderInfo,
} from "../src/features/settings/voice/voice-model.js";

const CUSTOM: VoiceProviderInfo = {
  id: "custom",
  kind: "openai",
  label: "Team speech server",
  baseUrl: "https://stt.example.com/v1",
  model: "whisper-large-v3",
  language: "zh",
  hasKey: true,
  createdAt: "2026-12-01T00:00:00Z",
  updatedAt: "2026-12-01T00:00:00Z",
};

test("presets are recognised from the API and, for OpenAI's, the address", () => {
  assert.equal(presetOf({ kind: "openai", baseUrl: "https://api.openai.com/v1/" }), "openai");
  assert.equal(presetOf({ kind: "openai", baseUrl: "https://openrouter.ai/api/v1" }), "openrouter");
  assert.equal(presetOf({ kind: "openai", baseUrl: "https://stt.example.com/v1" }), "custom");
  assert.equal(presetOf({ kind: "gemini", baseUrl: "https://proxy.example.com" }), "gemini");
  assert.equal(presetOf({ kind: "fish", baseUrl: "https://api.fish.audio" }), "fish");
});

test("a new provider gets a free id from its preset", () => {
  assert.equal(voiceIdFor("openai", new Set()), "openai");
  assert.equal(voiceIdFor("openai", new Set(["openai", "openai-2"])), "openai-3");
  assert.equal(voiceIdFor("custom", new Set(["openai"])), "custom");
});

test("the add form opens on OpenAI gpt-transcribe, detecting the language, with no key", () => {
  const draft = initialVoiceDraft(null);
  assert.deepEqual(draft, {
    preset: "openai",
    label: "OpenAI",
    baseUrl: "https://api.openai.com/v1",
    apiKey: "",
    model: "gpt-transcribe",
    language: "",
  });
  const gemini = switchVoicePreset(draft, "gemini");
  assert.equal(gemini.model, "gemini-transcribe-1");
  assert.equal(gemini.label, "Gemini", "an untouched name follows the preset");
  const fish = switchVoicePreset({ ...gemini, label: "My Fish" }, "fish");
  assert.equal(fish.model, "transcribe-2-pro");
  assert.equal(fish.label, "My Fish", "a typed name stays");
  const custom = switchVoicePreset(draft, "custom");
  assert.deepEqual([custom.baseUrl, custom.model, custom.label], ["", "", ""]);
});

test("a create sends everything but an empty key; OpenRouter sends its own address", () => {
  const draft = switchVoicePreset(initialVoiceDraft(null), "openrouter");
  assert.deepEqual(buildVoicePatch(draft, null), {
    kind: "openai",
    label: "OpenRouter",
    baseUrl: "https://openrouter.ai/api/v1",
    model: "openai/gpt-transcribe",
  });
  const withKey = buildVoicePatch({ ...draft, apiKey: "  sk-or-test-placeholder  ", language: " zh " }, null);
  assert.equal(withKey.apiKey, "sk-or-test-placeholder");
  assert.equal(withKey.language, "zh");
});

test("an edit sends only what changed, and the key only when typed", () => {
  const draft = initialVoiceDraft(CUSTOM);
  assert.equal(draft.apiKey, "", "the key field never opens filled");
  assert.deepEqual(buildVoicePatch(draft, CUSTOM), {});

  assert.deepEqual(buildVoicePatch({ ...draft, model: "whisper-1" }, CUSTOM), { model: "whisper-1" });
  assert.deepEqual(buildVoicePatch({ ...draft, language: "" }, CUSTOM), { language: "" }, "empty detects again");
  assert.deepEqual(buildVoicePatch({ ...draft, apiKey: "sk-test-placeholder" }, CUSTOM), { apiKey: "sk-test-placeholder" });
  assert.deepEqual(
    buildVoicePatch({ ...draft, baseUrl: "https://stt.example.com/v2/", apiKey: "sk-test-placeholder" }, CUSTOM),
    { baseUrl: "https://stt.example.com/v2", apiKey: "sk-test-placeholder" },
  );
});

test("moving a provider that has a key asks for the key again", () => {
  const moved = { ...initialVoiceDraft(CUSTOM), baseUrl: "https://other.example.com/v1" };
  assert.equal(needsKeyAgain(moved, CUSTOM), true);
  assert.equal(hasVoiceDraftErrors(voiceDraftErrors(moved, CUSTOM)), true);
  assert.equal(needsKeyAgain({ ...moved, apiKey: "sk-test-placeholder" }, CUSTOM), false);
  assert.equal(needsKeyAgain({ ...moved, baseUrl: "https://stt.example.com/v1/" }, CUSTOM), false, "same address");
  assert.equal(needsKeyAgain(moved, { ...CUSTOM, hasKey: false }), false, "no key to protect");
});

test("field rules match the server's", () => {
  assert.equal(validateVoiceBaseUrl("https://stt.example.com/v1"), null);
  assert.equal(validateVoiceBaseUrl(""), "empty");
  assert.equal(validateVoiceBaseUrl("stt.example.com"), "invalid");
  assert.equal(validateVoiceBaseUrl("http://stt.example.com"), "https");
  assert.equal(validateVoiceBaseUrl("https://user:pw@stt.example.com"), "credentials");
  assert.equal(validateVoiceBaseUrl("https://stt.example.com/v1?key=x"), "query");
  assert.equal(validateVoiceBaseUrl("https://stt.example.com/v1#x"), "query");

  for (const ok of ["", "zh", "en-US", "zh-Hant-TW", "yue"]) assert.ok(validVoiceLanguage(ok), ok);
  for (const bad of ["z", "zh-", "chinese please", "zh_CN"]) assert.ok(!validVoiceLanguage(bad), bad);

  assert.ok(validVoiceKey(""));
  assert.ok(validVoiceKey("sk-test-placeholder"));
  assert.ok(!validVoiceKey("sk-test placeholder"));

  assert.ok(validVoiceLabel("OpenAI"));
  assert.ok(!validVoiceLabel(""));
  assert.ok(!validVoiceLabel("line\nbreak"));
  assert.ok(!validVoiceLabel("长".repeat(22)), "64 bytes, not 64 characters");

  assert.equal(voiceHost("https://stt.example.com/v1"), "stt.example.com");
});

test("a base URL is kept as the request will read it, as the server stores it", () => {
  assert.equal(normalizeBaseUrl("  https://STT.Example.com:443/v1/  "), "https://stt.example.com/v1");
  assert.equal(normalizeBaseUrl("https://stt.example.com/"), "https://stt.example.com");
  // A backslash is a slash to a URL parser: the host is the part before it,
  // and that is what the form shows and sends.
  assert.equal(normalizeBaseUrl("https://evil.example\\@stt.example.com/v1"), "https://evil.example/@stt.example.com/v1");
  assert.equal(voiceHost(normalizeBaseUrl("https://evil.example\\@stt.example.com/v1")), "evil.example");
  assert.equal(normalizeBaseUrl("stt.example.com/"), "stt.example.com", "text that does not parse is only trimmed");

  const draft = { ...initialVoiceDraft(null, "custom"), label: "Speech", model: "whisper-1", baseUrl: "https://STT.example.com/v1/" };
  assert.equal(buildVoicePatch(draft, null).baseUrl, "https://stt.example.com/v1");
  assert.equal(buildVoicePatch(draft, CUSTOM).baseUrl, undefined, "the same address in another spelling is no change");
});

test("a model name is safe in a request path or header", () => {
  for (const ok of ["whisper-1", "openai/gpt-transcribe", "models/gemini-transcribe-1", "org:model_v1.5", "a".repeat(128)]) {
    assert.ok(validVoiceModel(ok), ok);
  }
  for (const bad of ["", "whisper 1", "a".repeat(129), "x/../../files", "./x", "a//b", "/a", "a/", "a?b", "a#b", "a%2Fb", "模型", "a\nb"]) {
    assert.ok(!validVoiceModel(bad), JSON.stringify(bad));
  }
});
