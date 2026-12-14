/*
 * The recording modal (`features/voice-input/voice-modal.tsx`) in each of its
 * states, with no microphone: `?fixture=voice-recording&state=starting|
 * recording|ending|transcribing|failed|denied&lang=<lang>`. `recording` is
 * 12 s in, `ending` 1:50 in (the last 15 s say how long is left), `failed` a
 * rejected key (the way to Settings shows). The waveform takes a fixed 4 s of
 * a synthetic voice: three phrases with breaths between them, quiet and
 * stressed syllables in each.
 */
import { createMemoryHistory, createRootRoute, createRouter, RouterProvider } from "@tanstack/react-router";
import { VoiceLevels } from "@/features/voice-input/levels";
import type { VoiceState } from "@/features/voice-input/recorder";
import type { VoiceInput } from "@/features/voice-input/use-voice-input";
import { VoiceModal } from "@/features/voice-input/voice-modal";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { mountMockMachine, noop, renderAuditApp } from "./harness";

const RATE = 8_000;
/** Where each phrase starts and ends (in 50 ms bars), and how loud it gets at most (RMS). */
const PHRASES: readonly (readonly [number, number, number])[] = [
  [3, 25, 0.15],
  [31, 55, 0.3],
  [61, 78, 0.1],
];

/** How loud the voice is in `bar`: a breath between phrases, three syllables a phrase-swell apart within one. */
function loudness(bar: number): number {
  const phrase = PHRASES.find(([start, end]) => bar >= start && bar < end);
  if (!phrase) return 0.0008;
  const [start, end, loudest] = phrase;
  const syllable = Math.sin((Math.PI * (bar - start)) / 3) ** 2;
  const swell = Math.sin((Math.PI * (bar - start)) / (end - start));
  return 0.004 + loudest * swell * syllable;
}

/** 80 bars of it, each a square wave whose RMS is its height; the bars dated 0, so the waveform stands where it is. */
function heard(): VoiceLevels {
  const levels = new VoiceLevels(() => 0);
  const per = (RATE * 50) / 1000;
  const samples = new Float32Array(80 * per);
  for (let bar = 0; bar < 80; bar++) {
    const rms = loudness(bar);
    for (let i = 0; i < per; i++) samples[bar * per + i] = i % 2 ? rms : -rms;
  }
  levels.push(samples, RATE);
  return levels;
}

function stateOf(name: string | null): Exclude<VoiceState, { kind: "idle" }> {
  switch (name) {
    case "starting":
      return { kind: "starting" };
    case "ending":
      return { kind: "recording", since: Date.now() - 110_000 };
    case "transcribing":
      return { kind: "transcribing" };
    case "failed":
      return { kind: "error", failure: { code: "invalid_key" } };
    case "denied":
      return { kind: "denied" };
    default:
      return { kind: "recording", since: Date.now() - 12_000 };
  }
}

export async function mountVoiceRecording(query: URLSearchParams): Promise<void> {
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  mountMockMachine();
  const state = stateOf(query.get("state"));
  const voice: VoiceInput = {
    state,
    visible: true,
    unavailable: null,
    explaining: false,
    ready: true,
    // Nothing heard yet while the microphone is asked for.
    levels: state.kind === "starting" ? new VoiceLevels() : heard(),
    here: true,
    dialogId: "voice-recording-audit",
    press: noop,
    cancel: noop,
    dropHeld: noop,
    compositionEnded: noop,
  };
  // The failure's way to Settings navigates.
  const rootRoute = createRootRoute({
    component: () => (
      <div data-fixture-root="" className="h-full w-full bg-bg">
        <VoiceModal voice={voice} finalFocus={() => false} />
      </div>
    ),
  });
  const router = createRouter({ routeTree: rootRoute, history: createMemoryHistory({ initialEntries: ["/"] }) });
  await router.load();
  renderAuditApp(<RouterProvider router={router} />, { icons: true });
}
