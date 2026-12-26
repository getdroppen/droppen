import { expect, test, type Page } from "@playwright/test";

declare global {
  interface Window {
    __previewTerminalFirstFrame?: {
      hold(): void;
      release(): void;
      waitingCount(): number;
    };
    __previewTerminalCreate?: {
      hold(): void;
      release(): void;
      waitingCount(): number;
      receivedInput(): string;
      clearReceivedInput(): void;
      dropConnections(): void;
    };
  }
}

// Real-browser verification of terminal focus behavior over the preview fixture:
// - Clicking "+" focuses xterm as soon as it mounts (including slow lazy load of
//   `xterm-kit`), so typing a command with spaces + Enter enters the terminal
//   and creates only 1 terminal.
// - Clicking a terminal row in the list focuses that terminal.
// - Creating a terminal in a split pane focuses that terminal.
// - Bare F6 and Shift+F6 pass through to xterm untouched, while Cmd/Ctrl+Shift+F6
//   moves keyboard focus between the active terminal and the list.
// - Reloading `/terminals?id=...` does not steal focus.
// - Mobile (390px + touch) and touch tablets (820px + pointer: coarse) never
//   auto-focus the terminal (no soft keyboard popup).

/**
 * Force xterm's built-in DOM renderer so `.xterm-rows` mirrors the live screen
 * buffer in headless browsers (where WebGL draws onto an opaque canvas).
 */
async function useDomTerminalRenderer(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const orig = HTMLCanvasElement.prototype.getContext;
    HTMLCanvasElement.prototype.getContext = function (type: string, ...args: unknown[]) {
      if (type === "webgl" || type === "webgl2" || type === "experimental-webgl") return null;
      return orig.call(this, type as never, ...(args as []));
    } as typeof HTMLCanvasElement.prototype.getContext;
  });
}

const plusButton = (page: Page) => page.getByRole("button", { name: "new terminal" });

async function openTerminals(page: Page, scenario = "empty-fresh", query = ""): Promise<void> {
  const extra = query ? `&${query}` : "";
  await page.goto(`/terminals?scenario=${scenario}&theme=dark&lang=en&chrome=0${extra}`);
  await expect(plusButton(page)).toBeVisible();
  await expect(page.locator("html")).not.toHaveAttribute("data-preview-busy", /.*/, { timeout: 15_000 });
}

test("clicking + focuses the new terminal so typing spaces and Enter goes into the single shell", async ({ page, isMobile }) => {
  test.skip(isMobile, "desktop auto-focus behavior");
  await useDomTerminalRenderer(page);
  await openTerminals(page, "empty-fresh");

  await plusButton(page).click();

  const pane = page.locator('[data-terminal-pane][data-visible="true"]');
  const textarea = pane.locator(".xterm-helper-textarea");
  await expect(textarea).toBeFocused({ timeout: 15_000 });
  await expect(pane.locator(".xterm-rows")).toContainText("$ ", { timeout: 15_000 });

  // Type a command containing spaces and Enter without clicking inside xterm.
  await page.keyboard.type("echo hello world");
  await page.keyboard.press("Enter");

  await expect(page.locator("[data-terminal-row]")).toHaveCount(1);
  await expect(pane.locator(".xterm-rows")).toContainText('preview-shell: echoed "echo hello world"');
});

test("typing a full command before the first frame is released executes whole once attached", async ({ page, isMobile }) => {
  test.skip(isMobile, "desktop auto-focus behavior");
  await useDomTerminalRenderer(page);
  await openTerminals(page, "empty-fresh");

  await page.evaluate(() => window.__previewTerminalFirstFrame?.hold());
  await plusButton(page).click();

  const pane = page.locator('[data-terminal-pane][data-visible="true"]');
  const textarea = pane.locator(".xterm-helper-textarea");
  await expect(textarea).toBeFocused({ timeout: 15_000 });
  await expect.poll(() => page.evaluate(() => window.__previewTerminalFirstFrame?.waitingCount() ?? 0)).toBe(1);
  await expect(pane.locator(".xterm-rows")).not.toContainText("$ ");

  await page.keyboard.type("echo one two three > out.txt");
  await page.keyboard.press("Enter");

  await page.evaluate(() => window.__previewTerminalFirstFrame?.release());

  await expect(pane.locator(".xterm-rows")).toContainText(
    'preview-shell: echoed "echo one two three > out.txt"',
    { timeout: 15_000 },
  );
  await expect(page.locator("[data-terminal-row]")).toHaveCount(1);
});

test("typing continuously while terminal creation is held delivers either the full command or nothing", async ({ page, isMobile }) => {
  test.skip(isMobile, "desktop auto-focus behavior");
  await useDomTerminalRenderer(page);
  await openTerminals(page, "empty-fresh");

  await page.evaluate(() => {
    window.__previewTerminalCreate?.clearReceivedInput();
    window.__previewTerminalCreate?.hold();
  });

  await plusButton(page).click();
  await expect.poll(() => page.evaluate(() => window.__previewTerminalCreate?.waitingCount() ?? 0)).toBe(1);

  // Start typing while POST /api/terminals is still in flight, then release creation mid-command.
  // Hold the first frame across the release so the tail finishes before attach (no < 1 s CI timing dependency).
  await page.evaluate(() => window.__previewTerminalFirstFrame?.hold());
  await page.keyboard.type("echo pause400 ");
  await page.evaluate(() => window.__previewTerminalCreate?.release());

  const pane = page.locator('[data-terminal-pane][data-visible="true"]');
  await expect(pane.locator(".xterm-helper-textarea")).toBeFocused({ timeout: 15_000 });
  await page.keyboard.type("one two three");
  await page.keyboard.press("Enter");
  await page.evaluate(() => window.__previewTerminalFirstFrame?.release());

  await expect(pane.locator(".xterm-rows")).toContainText("$ ", { timeout: 15_000 });
  await expect(page.locator("[data-terminal-row]")).toHaveCount(1);

  const received = await page.evaluate(() => window.__previewTerminalCreate?.receivedInput() ?? "");
  expect(["", "echo pause400 one two three\r"]).toContain(received);
  expect(received).toBe("");
  await expect(pane.locator(".xterm-rows")).not.toContainText("preview-shell: echoed");

  // Once the suppressed line ended with Enter, the next command runs whole.
  await page.keyboard.type("echo next intact");
  await page.keyboard.press("Enter");
  await expect(pane.locator(".xterm-rows")).toContainText('preview-shell: echoed "echo next intact"', {
    timeout: 15_000,
  });
  expect(await page.evaluate(() => window.__previewTerminalCreate?.receivedInput() ?? "")).toBe("echo next intact\r");
});

test("reconnecting mid-line does not splice dropped commands and lets post-attach Ctrl-C clear and resume", async ({ page, isMobile }) => {
  test.skip(isMobile, "desktop auto-focus behavior");
  await useDomTerminalRenderer(page);
  await openTerminals(page, "empty-fresh");

  await plusButton(page).click();
  const pane = page.locator('[data-terminal-pane][data-visible="true"]');
  await expect(pane.locator(".xterm-helper-textarea")).toBeFocused({ timeout: 15_000 });
  await expect(pane.locator(".xterm-rows")).toContainText("$ ", { timeout: 15_000 });

  await page.evaluate(() => window.__previewTerminalCreate?.clearReceivedInput());

  // Send half a line to the shell without Enter.
  await page.keyboard.type("echo h00 alph");
  await expect
    .poll(() => page.evaluate(() => window.__previewTerminalCreate?.receivedInput() ?? ""))
    .toBe("echo h00 alph");

  // Drop the terminal socket and hold the reconnect's first frame while the user keeps typing.
  await page.evaluate(() => {
    window.__previewTerminalFirstFrame?.hold();
    window.__previewTerminalCreate?.dropConnections();
  });

  await page.keyboard.type("a beta");
  await page.keyboard.press("Enter");
  await page.keyboard.type("echo h02 alpha beta gamma");
  await page.keyboard.press("Enter");

  // Wait for the reconnect dial to open and pause on its first frame while typing keeps dropping.
  await expect.poll(() => page.evaluate(() => window.__previewTerminalFirstFrame?.waitingCount() ?? 0)).toBe(1);
  await page.keyboard.type("echo h03");
  await page.keyboard.press("Enter");
  await page.evaluate(() => window.__previewTerminalFirstFrame?.release());

  // Wait for reconnect replay; nothing extra was spliced onto the residual line.
  await expect(pane.locator(".xterm-rows")).toContainText("$ ", { timeout: 15_000 });
  expect(await page.evaluate(() => window.__previewTerminalCreate?.receivedInput() ?? "")).toBe("echo h00 alph");

  // Pressing Ctrl-C once attached passes through to clear the residual line, and the next command runs whole.
  await page.keyboard.press("Control+c");
  await expect
    .poll(() => page.evaluate(() => window.__previewTerminalCreate?.receivedInput() ?? ""))
    .toBe("echo h00 alph\x03");

  await page.keyboard.type("echo clean");
  await page.keyboard.press("Enter");
  await expect(pane.locator(".xterm-rows")).toContainText('preview-shell: echoed "echo clean"', { timeout: 15_000 });
  expect(await page.evaluate(() => window.__previewTerminalCreate?.receivedInput() ?? "")).toBe(
    "echo h00 alph\x03echo clean\r",
  );
});

test("slow lazy-loaded xterm ignores Space/Enter while loading and receives typed command once ready", async ({ page, isMobile }) => {
  test.skip(isMobile, "desktop auto-focus behavior");
  await useDomTerminalRenderer(page);

  let delayedKit = 0;
  await page.route("**/features/terminals/xterm-kit*", async (route) => {
    delayedKit += 1;
    await new Promise((resolve) => setTimeout(resolve, 700));
    await route.continue();
  });

  await openTerminals(page, "empty-fresh");
  await plusButton(page).click();

  // While xterm-kit is still lazily loading, Space and Enter must not spawn extra terminals.
  await page.keyboard.press("Space");
  await page.keyboard.press("Enter");
  await page.keyboard.press("Space");
  await page.keyboard.press("Enter");
  await expect(page.locator("[data-terminal-row]")).toHaveCount(1);

  const pane = page.locator('[data-terminal-pane][data-visible="true"]');
  const textarea = pane.locator(".xterm-helper-textarea");
  await expect(textarea).toBeFocused({ timeout: 15_000 });
  await expect(pane.locator(".xterm-rows")).toContainText("$ ", { timeout: 15_000 });
  expect(delayedKit).toBeGreaterThanOrEqual(1);

  await page.keyboard.type("echo slow lazy ok");
  await page.keyboard.press("Enter");

  await expect(page.locator("[data-terminal-row]")).toHaveCount(1);
  await expect(pane.locator(".xterm-rows")).toContainText('preview-shell: echoed "echo slow lazy ok"');
});

test("selecting an existing terminal from the list focuses it and accepts typed input", async ({ page, isMobile }) => {
  test.skip(isMobile, "desktop auto-focus behavior");
  await useDomTerminalRenderer(page);
  await openTerminals(page, "workspace-split");

  const firstRow = page.locator("[data-terminal-row]").first();
  await expect(firstRow).toBeVisible();
  await firstRow.click();

  const pane = page.locator('[data-terminal-pane][data-visible="true"]');
  await expect(pane.locator(".xterm-helper-textarea")).toBeFocused({ timeout: 15_000 });
  await expect(pane.locator(".xterm-rows")).toContainText("$ ", { timeout: 15_000 });

  await page.keyboard.type("echo from list");
  await page.keyboard.press("Enter");
  await expect(pane.locator(".xterm-rows")).toContainText('preview-shell: echoed "echo from list"');
});

test("creating a terminal in a split pane focuses the new terminal immediately", async ({ page, isMobile }) => {
  test.skip(isMobile, "split panes are desktop-only");
  await useDomTerminalRenderer(page);
  await openTerminals(page, "empty-fresh");

  // Open a split pane beside /terminals.
  await page.keyboard.press("Control+Shift+D");
  await page.getByRole("button", { name: /^Terminal/ }).click();
  await page.getByRole("button", { name: "new", exact: true }).click();

  const pane = page.locator('[data-terminal-pane][data-visible="true"]');
  await expect(pane.locator(".xterm-helper-textarea")).toBeFocused({ timeout: 15_000 });
  await expect(pane.locator(".xterm-rows")).toContainText("$ ", { timeout: 15_000 });

  await page.keyboard.type("echo split ok");
  await page.keyboard.press("Enter");
  await expect(pane.locator(".xterm-rows")).toContainText('preview-shell: echoed "echo split ok"');
  await expect(page.locator("[data-terminal-row]")).toHaveCount(1);
});

test("bare F6 and Shift+F6 pass through to xterm while Cmd/Ctrl+Shift+F6 moves focus between terminal and list", async ({ page, isMobile }) => {
  test.skip(isMobile, "desktop keyboard navigation");
  await useDomTerminalRenderer(page);
  await openTerminals(page, "empty-fresh");

  const plusBtn = plusButton(page);
  await plusBtn.focus();
  await page.keyboard.press("Enter");

  const pane = page.locator('[data-terminal-pane][data-visible="true"]');
  const textarea = pane.locator(".xterm-helper-textarea");
  await expect(textarea).toBeFocused({ timeout: 15_000 });
  await expect(pane.locator(".xterm-rows")).toContainText("$ ", { timeout: 15_000 });

  // Record every keydown that reaches `.xterm` (after window capture listeners).
  await pane.locator(".xterm").evaluate((el) => {
    const seen: Array<{ key: string; shiftKey: boolean; ctrlKey: boolean; metaKey: boolean }> = [];
    (window as unknown as Record<string, unknown>).__xtermF6Seen = seen;
    el.addEventListener(
      "keydown",
      (event) => {
        const e = event as KeyboardEvent;
        if (e.key === "F6") {
          seen.push({ key: e.key, shiftKey: e.shiftKey, ctrlKey: e.ctrlKey, metaKey: e.metaKey });
        }
      },
      true,
    );
  });

  // Bare F6 and Shift+F6 must reach xterm unmodified and keep focus inside the terminal.
  await page.keyboard.press("F6");
  await page.keyboard.press("Shift+F6");
  await expect(textarea).toBeFocused();
  const reached = await page.evaluate(
    () => (window as unknown as { __xtermF6Seen: Array<{ key: string; shiftKey: boolean; ctrlKey: boolean; metaKey: boolean }> }).__xtermF6Seen,
  );
  expect(reached).toEqual([
    { key: "F6", shiftKey: false, ctrlKey: false, metaKey: false },
    { key: "F6", shiftKey: true, ctrlKey: false, metaKey: false },
  ]);

  // Modified escape chord moves focus out of the terminal to the list and back,
  // without reaching xterm.
  const isMac = await page.evaluate(() => /Mac|iPhone|iPad|iPod/.test(navigator.platform || navigator.userAgent));
  const chord = isMac ? "Meta+Shift+F6" : "Control+Shift+F6";
  await page.keyboard.press(chord);
  await expect(page.locator("[data-terminal-row]").first()).toBeFocused();

  const afterEscape = await page.evaluate(
    () => (window as unknown as { __xtermF6Seen: Array<{ key: string; shiftKey: boolean; ctrlKey: boolean; metaKey: boolean }> }).__xtermF6Seen,
  );
  expect(afterEscape).toHaveLength(2);

  await page.keyboard.press(chord);
  await expect(textarea).toBeFocused();
});

test("reloading an open terminal URL does not steal keyboard focus", async ({ page, isMobile }) => {
  test.skip(isMobile, "desktop auto-focus behavior");
  await openTerminals(page, "workspace-split");

  const firstRow = page.locator("[data-terminal-row]").first();
  const termId = await firstRow.getAttribute("data-terminal-row");
  expect(termId).toBeTruthy();

  await page.goto(`/terminals?id=${encodeURIComponent(termId!)}&scenario=workspace-split&theme=dark&lang=en&chrome=0`);
  const pane = page.locator(`[data-terminal-pane="${termId}"]`);
  await expect(pane.locator(".xterm")).toBeVisible({ timeout: 15_000 });
  await expect(pane.locator(".xterm-helper-textarea")).not.toBeFocused();
});

test("touch mobile and coarse-pointer tablet never auto-focus the terminal", async ({ page, browser, isMobile }) => {
  if (isMobile) {
    await openTerminals(page, "empty-fresh");
    await plusButton(page).tap();
    const pane = page.locator('[data-terminal-pane][data-visible="true"]');
    await expect(pane.locator(".xterm")).toBeVisible({ timeout: 15_000 });
    await expect(pane.locator(".xterm-helper-textarea")).not.toBeFocused();
    return;
  }

  // Tablet viewport (>= 768px) with coarse touch pointer must also skip auto-focus.
  const tablet = await browser.newContext({
    viewport: { width: 820, height: 1180 },
    deviceScaleFactor: 1,
    hasTouch: true,
    isMobile: true,
    locale: "en-US",
  });
  try {
    const tabletPage = await tablet.newPage();
    await openTerminals(tabletPage, "empty-fresh");
    await plusButton(tabletPage).tap();
    const pane = tabletPage.locator('[data-terminal-pane][data-visible="true"]');
    await expect(pane.locator(".xterm")).toBeVisible({ timeout: 15_000 });
    await expect(pane.locator(".xterm-helper-textarea")).not.toBeFocused();
  } finally {
    await tablet.close();
  }
});
