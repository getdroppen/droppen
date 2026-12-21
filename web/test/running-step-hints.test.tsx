// Live DOM tests for running tool-row elapsed duration (shared 1 Hz ticker,
// clock-skew clamping, monotonicity, terminal replacement) and StepGroup memo
// updates when runningCount changes.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, container } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const { ToolLine } = await import("../src/features/sessions/tool-line.js");
const { ItemBlock, StepGroup } = await import("../src/features/sessions/transcript-rows.js");
const { PairingContext, RunningCallsContext } = await import("../src/features/sessions/transcript-context.js");
const { pairToolResults } = await import("../src/features/sessions/transcript-groups.js");
const { transcriptItem: item } = await import("./session-fixtures.js");
const { makeI18n } = await import("./render.js");

const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } } });
const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });

let root: ReturnType<typeof createRoot> | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
});

function wrap(node: React.ReactNode) {
  return (
    <I18nextProvider i18n={i18n}>
      <QueryClientProvider client={queryClient}>{node}</QueryClientProvider>
    </I18nextProvider>
  );
}

test("running ToolLine ticks live elapsed duration every second and swaps to final duration on completion", async (t) => {
  const startMs = Date.UTC(2026, 11, 1, 10, 0, 0);
  t.mock.timers.enable({ apis: ["setInterval", "Date"], now: startMs + 5_000 });
  t.after(() => t.mock.timers.reset());

  const callItem = item({
    role: "assistant",
    kind: "tool_use",
    toolName: "shell",
    toolUseId: "live-1",
    text: "pnpm test",
    timestamp: new Date(startMs).toISOString(),
  });
  const resultItem = item({
    role: "user",
    kind: "tool_result",
    toolName: "shell",
    resultOf: "live-1",
    text: "All passed",
    timestamp: new Date(startMs + 14_200).toISOString(),
  });

  root = createRoot(container);
  await act(async () => {
    root!.render(wrap(<ToolLine item={callItem} live />));
  });

  const liveSpan = () => container.querySelector<HTMLElement>("[data-live-duration]");
  assert.equal(liveSpan()?.textContent, "5.0s", "initial elapsed formats via formatToolDuration");
  assert.ok(liveSpan()?.className.includes("tabular-nums"), "elapsed span uses tabular-nums");

  await act(async () => {
    t.mock.timers.tick(1_000);
  });
  assert.equal(liveSpan()?.textContent, "6.0s", "advances after 1s tick");

  await act(async () => {
    t.mock.timers.tick(6_000);
  });
  assert.equal(liveSpan()?.textContent, "12s", "formats >=10s in whole seconds");

  await act(async () => {
    t.mock.timers.tick(114_000);
  });
  assert.equal(liveSpan()?.textContent, "2m6s", "formats multi-minute elapsed identically to completed rows");

  // Once the result arrives and live flips false, live duration unmounts and
  // final duration + check mark take its place.
  await act(async () => {
    root!.render(wrap(<ToolLine item={callItem} result={resultItem} live={false} />));
  });
  assert.equal(liveSpan() !== null, false, "completed row removes live duration ticker");
  assert.match(container.textContent ?? "", /14s/, "completed row displays final duration from timestamps");
  assert.ok(container.querySelector('[aria-label="succeeded"]'), "completed row displays check mark");
});

test("non-running and orphaned tool rows do not render live elapsed duration", async (t) => {
  const startMs = Date.UTC(2026, 11, 1, 10, 0, 0);
  t.mock.timers.enable({ apis: ["setInterval", "Date"], now: startMs + 12_000 });
  t.after(() => t.mock.timers.reset());

  const orphan = item({
    role: "assistant",
    kind: "tool_use",
    toolName: "shell",
    toolUseId: "orphan-1",
    text: "stale command",
    timestamp: new Date(startMs).toISOString(),
  });
  const pairing = pairToolResults([orphan]);

  root = createRoot(container);
  await act(async () => {
    root!.render(
      wrap(
        <PairingContext.Provider value={pairing}>
          <RunningCallsContext.Provider value={new Set(["other-active-call"])}>
            <ItemBlock item={orphan} />
          </RunningCallsContext.Provider>
        </PairingContext.Provider>,
      ),
    );
  });
  assert.equal(container.querySelector("[data-live-duration]") !== null, false, "orphan call outside runningCallIds has no live duration");
  assert.equal(container.querySelector("[data-live]") !== null, false, "orphan call has no LiveDot");
});

test("clock skew never displays negative duration and backwards clock steps never jump backwards", async (t) => {
  const startMs = Date.UTC(2026, 11, 1, 10, 0, 10);
  // Browser clock is 5s behind the device's timestamp.
  let fakeNow = startMs - 5_000;
  t.mock.method(Date, "now", () => fakeNow);
  t.mock.timers.enable({ apis: ["setInterval"] });
  t.after(() => t.mock.timers.reset());

  const callItem = item({
    role: "assistant",
    kind: "tool_use",
    toolName: "shell",
    toolUseId: "skew-1",
    text: "pnpm build",
    timestamp: new Date(startMs).toISOString(),
  });

  root = createRoot(container);
  await act(async () => {
    root!.render(wrap(<ToolLine item={callItem} live />));
  });

  const liveSpan = () => container.querySelector<HTMLElement>("[data-live-duration]");
  assert.equal(liveSpan() !== null, false, "negative skew clamps to 0 (no negative text shown)");
  assert.doesNotMatch(container.textContent ?? "", /-\d/, "no negative duration anywhere in the row");

  // Advance browser clock past startMs so elapsed reaches 8s.
  fakeNow = startMs + 8_000;
  await act(async () => {
    t.mock.timers.tick(1_000);
  });
  assert.equal(liveSpan()?.textContent, "8.0s", "displays positive duration once browser clock passes startMs");

  // Simulate browser clock stepping backwards by 4s (e.g. NTP adjustment) on the next 1 Hz tick.
  fakeNow = startMs + 4_000;
  await act(async () => {
    t.mock.timers.tick(1_000);
  });
  assert.equal(liveSpan()?.textContent, "8.0s", "monotonic latch prevents elapsed duration from jumping backwards");

  // Once the clock moves ahead of the latched value again, elapsed resumes advancing.
  fakeNow = startMs + 10_000;
  await act(async () => {
    t.mock.timers.tick(1_000);
  });
  assert.equal(liveSpan()?.textContent, "10s", "resumes advancing once elapsed passes the high-water mark");
});

test("memoized StepGroup re-renders when runningCount changes", async () => {
  const steps = [
    item({ role: "assistant", kind: "tool_use", toolName: "read", toolUseId: "m-1", text: "a.ts", timestamp: "2026-12-01T10:00:00Z" }),
    item({ role: "user", kind: "tool_result", resultOf: "m-1", text: "ok", timestamp: "2026-12-01T10:00:01Z" }),
    item({ role: "assistant", kind: "tool_use", toolName: "shell", toolUseId: "m-2", text: "pnpm test", timestamp: "2026-12-01T10:00:02Z" }),
    item({ role: "assistant", kind: "tool_use", toolName: "shell", toolUseId: "m-3", text: "pnpm lint", timestamp: "2026-12-01T10:00:03Z" }),
  ];
  const pairing = pairToolResults(steps);

  root = createRoot(container);
  const renderCount = async (runningCount: number, live: boolean) => {
    await act(async () => {
      root!.render(
        wrap(
          <PairingContext.Provider value={pairing}>
            <StepGroup items={steps} base={0} live={live} runningCount={runningCount} />
          </PairingContext.Provider>,
        ),
      );
    });
  };

  await renderCount(2, true);
  assert.match(container.querySelector("[data-step-running]")?.textContent ?? "", /2 running/);

  await renderCount(1, true);
  assert.match(container.querySelector("[data-step-running]")?.textContent ?? "", /1 running/);

  await renderCount(0, true);
  assert.equal(container.querySelector("[data-step-running]") !== null, false);
  assert.ok(container.querySelector("[data-live]"), "falls back to single LiveDot when live with N=0");

  await renderCount(0, false);
  assert.equal(container.querySelector("[data-live]") !== null, false, "clears completely once idle");
});
