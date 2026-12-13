// How the device's answer to a recording is read. Its body is read to the
// end: a channel that drops after the headers is the device not answering
// (`unreachable`), and an answer that is not the route's JSON is one that
// could not be read (`bad_response`). Only a well-formed answer with empty
// text means no words were heard. Every failure leaves the composer's text
// as it was. The microphone and the device are fakes.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest } from "./voice-harness.js";

const voice = await bootVoiceTest();

/** A 200 whose body breaks after the headers, as a dropped channel does. */
function droppedAfterHeaders(): Response {
  const body = new ReadableStream<Uint8Array>({
    start(controller) {
      controller.enqueue(new TextEncoder().encode('{"te'));
      controller.error(new TypeError("network connection lost"));
    },
  });
  return new Response(body, { status: 200, headers: { "content-type": "application/json" } });
}

for (const [name, answer, code] of [
  ["the channel drops after the headers", droppedAfterHeaders, "unreachable"],
  ["an answer that is not JSON", () => new Response("<html>gateway</html>", { status: 200 }), "bad_response"],
  ["JSON without the text", () => Response.json({ providerId: "openai" }), "bad_response"],
  ["text that is not a string", () => Response.json({ text: 42, providerId: "openai" }), "bad_response"],
  ["a well-formed answer with no words", () => Response.json({ text: "  ", providerId: "openai" }), "nothing_heard"],
] as const) {
  test(`${name}: ${code}, and the message kept`, async (t) => {
    const mic = voice.microphone();
    const page = await voice.mount(voice.device([], answer), <voice.Composer name="a" initial="keep this" />);
    t.after(() => page.unmount());
    await voice.record(mic, 1);
    await until(code, () => voice.notice()?.getAttribute("data-voice-notice") === code);
    assert.equal(voice.field()?.value, "keep this");
    assert.notEqual(voice.notice()?.textContent?.trim(), code, "said in words, not as the code");
  });
}
