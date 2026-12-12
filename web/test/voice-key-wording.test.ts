// The device's 409 `invalid_key` (no key saved, nothing sent) and the
// provider's 502 `invalid_key` (it refused the key) are worded apart in every
// language the app speaks, each in that language's own words.
import assert from "node:assert/strict";
import test from "node:test";

const { default: i18n } = await import("./i18n-all.js");
const { voiceFailureText } = await import("../src/features/voice-input/voice-text.js");

test("no key saved and a refused key are two sentences, in every language", async () => {
  try {
    for (const lang of ["en", "zh-CN", "zh-TW", "ja"]) {
      await i18n.changeLanguage(lang);
      const missing = voiceFailureText({ code: "missing_key" }, i18n.t);
      const refused = voiceFailureText({ code: "invalid_key" }, i18n.t);
      assert.notEqual(missing, refused, lang);
      if (lang !== "en") {
        assert.notEqual(missing, "No API key is saved for the voice provider.", `${lang} has its own words`);
        assert.notEqual(refused, "The voice provider refused its API key.", `${lang} has its own words`);
      }
    }
  } finally {
    await i18n.changeLanguage("en");
  }
});
