import { devices, expect, test, type Page } from "@playwright/test";

// Mobile (< 768px) idle collapse of the existing-session composer:
// - collapses to a single-row bar (~44px) when unfocused with empty draft,
//   no attachments, no open menus/popovers, and no active voice session;
// - keeps the real `<textarea>` mounted so a single tap focuses it natively
//   and expands the full toolbar without remounting;
// - hides the collapsed toolbar with `hidden` + `inert` so buttons leave the
//   Tab order and accessibility tree while keeping the microphone (and any
//   active Turbo danger indicator) reachable/visible;
// - while expanded with an empty draft and focused textarea, every toolbar
//   button (`+`, camera, model, effort, summary, permission, mic, send) lands
//   on the first tap without the composer collapsing under the finger;
// - stays expanded when a draft, attachment, open menu, or voice recording is
//   present, and dragging/scrolling the transcript never steals focus or
//   collapses the composer;
// - preserves transcript scroll anchoring (at-bottom stays at bottom;
//   mid-transcript reading position does not jump);
// - desktop viewports and new-session views never collapse.

const composer = (page: Page) => page.locator("[data-composer]").first();
const textarea = (page: Page) => composer(page).locator("textarea");
const bar = (page: Page) => composer(page).locator("[data-composer-bar]");

// `test.use()` inside a `test.describe()` cannot override `defaultBrowserType`.
const { defaultBrowserType: _ignoredBrowserType, ...pixel7Emulation } = devices["Pixel 7"];

async function openScenario(page: Page, scenario: string, path = "/"): Promise<void> {
  await page.goto(`${path}?scenario=${scenario}&theme=light&lang=en&chrome=0`);
  await expect(textarea(page)).toBeVisible({ timeout: 15_000 });
  await expect(page.locator("html")).not.toHaveAttribute("data-preview-busy", /.*/, { timeout: 15_000 });
}

async function tapTranscriptOutside(page: Page): Promise<void> {
  const box = await page.locator("header > div").last().boundingBox();
  const x = box ? Math.round(box.x + box.width / 2) : 180;
  const y = box ? Math.round(box.y + box.height / 2) : 60;
  await page.touchscreen.tap(x, y);
}

/**
 * Simulates a touch drag/scroll gesture on `.transcript-scroll` without a
 * trailing `click`: Chromium drives native touch input through CDP so the
 * browser itself scrolls and dispatches `pointercancel`/`touchend`; WebKit
 * dispatches the matching touch/pointer scroll sequence directly on the element.
 *
 * Resolves once the transcript is at rest. A finger lifted while it moves leaves
 * the list coasting, and a tap during the coast only stops it: browsers send no
 * `click` for that tap, so a caller that taps next would tap for nothing.
 */
async function touchDragTranscript(page: Page, browserName: string): Promise<void> {
  const scroller = page.locator(".transcript-scroll").first();
  const box = await scroller.boundingBox();
  expect(box).toBeTruthy();
  const x = Math.round(box!.x + box!.width / 2);
  const startY = Math.round(box!.y + box!.height * 0.35);
  const endY = Math.round(box!.y + box!.height * 0.7);

  if (browserName === "chromium") {
    const coast = await scroller.evaluateHandle((el) => {
      const state = { ended: false };
      const onScrollEnd = () => {
        state.ended = true;
      };
      const onLift = () => el.addEventListener("scrollend", onScrollEnd, { once: true });
      window.addEventListener("touchend", onLift, { capture: true, once: true });
      return state;
    });
    const cdp = await page.context().newCDPSession(page);
    try {
      await cdp.send("Input.dispatchTouchEvent", {
        type: "touchStart",
        touchPoints: [{ x, y: startY, id: 1 }],
      });
      for (let i = 1; i <= 6; i += 1) {
        const y = Math.round(startY + ((endY - startY) * i) / 6);
        await cdp.send("Input.dispatchTouchEvent", {
          type: "touchMove",
          touchPoints: [{ x, y, id: 1 }],
        });
        await page.waitForTimeout(16);
      }
      await cdp.send("Input.dispatchTouchEvent", {
        type: "touchEnd",
        touchPoints: [],
      });
    } finally {
      await cdp.detach();
    }
    await page.waitForFunction((state) => state.ended, coast, { timeout: 10_000 });
    return;
  }

  await scroller.evaluate(
    (el, pts) => {
      const target = document.elementFromPoint(pts.x, pts.startY) ?? el;
      target.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, cancelable: true, pointerType: "touch", clientX: pts.x, clientY: pts.startY }));
      target.dispatchEvent(new Event("touchstart", { bubbles: true, cancelable: true }));
      el.scrollTop = Math.max(0, el.scrollTop - 160);
      target.dispatchEvent(new PointerEvent("pointercancel", { bubbles: true, pointerType: "touch", clientX: pts.x, clientY: pts.endY }));
      target.dispatchEvent(new Event("touchend", { bubbles: true, cancelable: true }));
    },
    { x, startY, endY },
  );
}

function registerMobileTouchTests(): void {
  test("collapses on mobile, hides toolbar from Tab/a11y tree, and expands on a single tap with native focus", async ({
    page,
  }) => {
    await openScenario(page, "voice-idle");

    await expect(composer(page)).toHaveAttribute("data-composer-collapsed", "");
    await expect(bar(page)).toBeHidden();
    await expect(bar(page)).toHaveAttribute("inert", "");
    await expect(composer(page).locator("[data-voice-ready] [data-voice-button]")).toBeVisible();

    const collapsedMetrics = await page.evaluate(() => {
      const card = document.querySelector("[data-composer]")!;
      const ta = card.querySelector("textarea")!;
      const barEl = card.querySelector("[data-composer-bar]")!;
      // Tag the DOM node so we prove the exact same `<textarea>` survives expand.
      (ta as HTMLElement & { __sameTextarea?: boolean }).__sameTextarea = true;
      const tabbableInBar = [...barEl.querySelectorAll<HTMLElement>("button, input, [tabindex]")].filter((el) => {
        const s = getComputedStyle(el);
        return s.display !== "none" && s.visibility !== "hidden" && !el.closest("[inert]");
      });
      return {
        cardH: Math.round(card.getBoundingClientRect().height),
        tabbableInBar: tabbableInBar.length,
        barHidden: (barEl as HTMLElement).hidden,
        barInert: (barEl as HTMLElement).inert,
      };
    });
    expect(collapsedMetrics.cardH).toBeLessThanOrEqual(48);
    expect(collapsedMetrics.tabbableInBar).toBe(0);
    expect(collapsedMetrics.barHidden).toBe(true);
    expect(collapsedMetrics.barInert).toBe(true);

    // Accessibility tree must not expose hidden toolbar buttons while collapsed.
    const collapsedAria = await composer(page).ariaSnapshot();
    expect(collapsedAria).toContain("textbox");
    expect(collapsedAria).not.toContain("combobox");
    expect(collapsedAria).not.toContain('button "send"');

    // Single tap on collapsed textarea focuses it natively and expands the toolbar.
    await textarea(page).tap();
    await expect(composer(page)).not.toHaveAttribute("data-composer-collapsed", "");
    await expect(bar(page)).toBeVisible();
    await expect(textarea(page)).toBeFocused();
    const sameNode = await textarea(page).evaluate(
      (el) => (el as HTMLElement & { __sameTextarea?: boolean }).__sameTextarea === true,
    );
    expect(sameNode).toBe(true);
    const expandedH = await composer(page).evaluate((el) => Math.round(el.getBoundingClientRect().height));
    expect(expandedH).toBeGreaterThan(collapsedMetrics.cardH + 40);
  });

  test("every toolbar button hits on first tap while expanded with empty draft and focused textarea", async ({
    page,
  }) => {
    await openScenario(page, "voice-idle");

    const focusEmpty = async () => {
      await textarea(page).tap();
      await expect(composer(page)).not.toHaveAttribute("data-composer-collapsed", "");
      await expect(textarea(page)).toBeFocused();
      await expect(textarea(page)).toHaveValue("");
    };

    // 1. Attach (+) triggers file chooser on first tap.
    await focusEmpty();
    const [attachChooser] = await Promise.all([
      page.waitForEvent("filechooser", { timeout: 5_000 }),
      bar(page).locator('button[title*="attach"]').tap(),
    ]);
    expect(attachChooser).toBeTruthy();

    // 2. Camera triggers file chooser on first tap.
    await focusEmpty();
    const [cameraChooser] = await Promise.all([
      page.waitForEvent("filechooser", { timeout: 5_000 }),
      bar(page).locator('button[title*="photo"]').tap(),
    ]);
    expect(cameraChooser).toBeTruthy();

    // 3. Model chip opens listbox on first tap.
    await focusEmpty();
    await bar(page).locator('[role="combobox"][aria-label="model"]').tap();
    await expect(page.locator('[role="listbox"]:visible')).toBeVisible();
    await page.keyboard.press("Escape");

    // 4. Effort chip opens listbox on first tap.
    await focusEmpty();
    await bar(page).locator('[role="combobox"][aria-label="effort"]').tap();
    await expect(page.locator('[role="listbox"]:visible')).toBeVisible();
    await page.keyboard.press("Escape");

    // 5. Quota / summary chip opens popover on first tap.
    await focusEmpty();
    await bar(page).locator("[data-tray-summary]").tap();
    await expect(page.locator("[data-tray-summary-popover]")).toBeVisible();
    await page.keyboard.press("Escape");

    // 6. Permission chip opens listbox on first tap.
    await focusEmpty();
    await bar(page).locator('[role="combobox"][aria-label^="permission"]').tap();
    await expect(page.locator('[role="listbox"]:visible')).toBeVisible();
    await page.keyboard.press("Escape");

    // 7. Microphone starts voice recording modal on first tap.
    await focusEmpty();
    await bar(page).locator("[data-voice-ready] [data-voice-button]").tap();
    await expect(page.locator("[data-voice-dialog]")).toHaveAttribute("data-voice-state", "recording");
    await page.locator("[data-voice-dialog] [data-voice-cancel]").tap();
    await expect(page.locator("[data-voice-dialog]")).toHaveCount(0);

    // 8. Send button stays in place on tap (empty disabled keeps bar steady; with text submits on first tap).
    await focusEmpty();
    await bar(page).locator('button[data-variant="primary"]').tap({ force: true });
    await expect(bar(page)).toBeVisible();
    await textarea(page).fill("ping");
    await bar(page).locator('button[data-variant="primary"]').tap();
    await expect(textarea(page)).toHaveValue("");
  });

  test("stays expanded with draft, attachment, open menu, or voice recording, and collapses once cleared", async ({
    page,
  }) => {
    await openScenario(page, "voice-idle");

    // Draft keeps expanded on outside tap; clearing draft + outside tap collapses.
    await textarea(page).tap();
    await textarea(page).fill("keep open");
    await tapTranscriptOutside(page);
    await expect(composer(page)).not.toHaveAttribute("data-composer-collapsed", "");
    await expect(bar(page)).toBeVisible();

    await textarea(page).tap();
    await textarea(page).fill("");
    await tapTranscriptOutside(page);
    await expect(composer(page)).toHaveAttribute("data-composer-collapsed", "");

    // Open menu keeps expanded on outside tap (first outside tap dismisses menu only).
    await textarea(page).tap();
    await bar(page).locator('[role="combobox"][aria-label="model"]').tap();
    await expect(page.locator('[role="listbox"]:visible')).toBeVisible();
    await tapTranscriptOutside(page);
    await expect(composer(page)).not.toHaveAttribute("data-composer-collapsed", "");
    await tapTranscriptOutside(page);
    await expect(composer(page)).toHaveAttribute("data-composer-collapsed", "");

    // Attachment keeps expanded on outside tap; removing attachment + outside tap collapses.
    await textarea(page).tap();
    const [chooser] = await Promise.all([
      page.waitForEvent("filechooser", { timeout: 5_000 }),
      bar(page).locator('button[title*="attach"]').tap(),
    ]);
    await chooser.setFiles({ name: "note.txt", mimeType: "text/plain", buffer: Buffer.from("hello\n") });
    await expect(composer(page).locator('[data-attachment="file"]')).toBeVisible();
    await tapTranscriptOutside(page);
    await expect(composer(page)).not.toHaveAttribute("data-composer-collapsed", "");
    await composer(page).locator('[data-attachment="file"] button[title*="remove"]').tap();
    await expect(composer(page).locator('[data-attachment="file"]')).toHaveCount(0);
    await tapTranscriptOutside(page);
    await expect(composer(page)).toHaveAttribute("data-composer-collapsed", "");

    // Active voice recording keeps expanded.
    await composer(page).locator("[data-voice-ready] [data-voice-button]").tap();
    await expect(page.locator("[data-voice-dialog]")).toHaveAttribute("data-voice-state", "recording");
    await expect(composer(page)).not.toHaveAttribute("data-composer-collapsed", "");
    await page.locator("[data-voice-dialog] [data-voice-cancel]").tap();
    await expect(page.locator("[data-voice-dialog]")).toHaveCount(0);
  });

  test("dragging the transcript never steals focus or collapses the composer (draft and empty)", async ({
    page,
    browserName,
  }) => {
    await openScenario(page, "session-long-history");

    // 1. With a non-empty draft and focused textarea, touch-dragging the transcript keeps focus on textarea.
    await textarea(page).tap();
    await textarea(page).fill("draft kept while scrolling");
    await expect(textarea(page)).toBeFocused();
    await touchDragTranscript(page, browserName);
    await page.waitForTimeout(450);
    await expect(textarea(page)).toBeFocused();
    await expect(composer(page)).not.toHaveAttribute("data-composer-collapsed", "");

    // 2. With an empty draft and focused textarea, touch-dragging the transcript also keeps focus and stays expanded.
    await textarea(page).fill("");
    await expect(textarea(page)).toBeFocused();
    await touchDragTranscript(page, browserName);
    await page.waitForTimeout(450);
    await expect(textarea(page)).toBeFocused();
    await expect(composer(page)).not.toHaveAttribute("data-composer-collapsed", "");

    // 3. After sending a message (focus outside the composer, as on iOS after tapping Send),
    //    touch-dragging the transcript still keeps the composer expanded; an outside tap then collapses it.
    await textarea(page).fill("ping");
    await bar(page).locator('button[data-variant="primary"]').tap();
    await expect(textarea(page)).toHaveValue("");
    await expect(composer(page)).not.toHaveAttribute("data-composer-collapsed", "");
    const focusInComposerAfterSend = await page.evaluate(() =>
      Boolean(document.querySelector("[data-composer]")?.contains(document.activeElement)),
    );
    expect(focusInComposerAfterSend).toBe(false);
    await touchDragTranscript(page, browserName);
    await page.waitForTimeout(450);
    await expect(composer(page)).not.toHaveAttribute("data-composer-collapsed", "");

    // Explicit outside tap collapses cleanly once empty.
    await tapTranscriptOutside(page);
    await expect(composer(page)).toHaveAttribute("data-composer-collapsed", "");
  });

  test("preserves scroll anchoring at bottom and mid-transcript across expand and collapse", async ({ page }) => {
    await openScenario(page, "session-long-history");

    const scroller = page.locator(".transcript-scroll").first();
    await expect(scroller).toBeVisible();
    await expect(composer(page)).toHaveAttribute("data-composer-collapsed", "");

    const readScroll = () =>
      scroller.evaluate((el) => ({
        scrollTop: Math.round(el.scrollTop),
        bottomGap: Math.round(el.scrollHeight - el.clientHeight - el.scrollTop),
      }));

    // Clear the initial session-open landing alignment window so pure bottom-pinning is tested.
    await scroller.dispatchEvent("pointerdown");
    await scroller.evaluate((el) => {
      el.scrollTop = el.scrollHeight;
    });
    await page.waitForTimeout(120);
    expect((await readScroll()).bottomGap).toBeLessThanOrEqual(4);

    await textarea(page).tap();
    await expect(composer(page)).not.toHaveAttribute("data-composer-collapsed", "");
    await page.waitForTimeout(120);
    expect((await readScroll()).bottomGap).toBeLessThanOrEqual(4);

    await tapTranscriptOutside(page);
    await expect(composer(page)).toHaveAttribute("data-composer-collapsed", "");
    await page.waitForTimeout(120);
    expect((await readScroll()).bottomGap).toBeLessThanOrEqual(4);

    // Mid-transcript -> expand -> scrollTop unchanged -> collapse -> scrollTop unchanged.
    await scroller.evaluate((el) => {
      el.scrollTop = Math.round((el.scrollHeight - el.clientHeight) * 0.4);
    });
    await page.waitForTimeout(120);
    const midBefore = (await readScroll()).scrollTop;
    expect(midBefore).toBeGreaterThan(50);

    await textarea(page).tap();
    await expect(composer(page)).not.toHaveAttribute("data-composer-collapsed", "");
    await page.waitForTimeout(120);
    expect(Math.abs((await readScroll()).scrollTop - midBefore)).toBeLessThanOrEqual(2);

    await tapTranscriptOutside(page);
    await expect(composer(page)).toHaveAttribute("data-composer-collapsed", "");
    await page.waitForTimeout(120);
    expect(Math.abs((await readScroll()).scrollTop - midBefore)).toBeLessThanOrEqual(2);
  });

  test("mobile new session never collapses", async ({ page }) => {
    await openScenario(page, "session-new");
    await expect(composer(page)).not.toHaveAttribute("data-composer-collapsed", "");
    await expect(bar(page)).toBeVisible();
  });

  test("switching sessions expands when a saved draft exists and collapses when empty", async ({ page }) => {
    await openScenario(page, "workspace-default");

    // Save a draft on the initial session.
    await textarea(page).tap();
    await textarea(page).fill("saved mobile draft");
    await expect(composer(page)).not.toHaveAttribute("data-composer-collapsed", "");
    // Wait for the debounced draft write to land in storage before leaving the session.
    await expect
      .poll(
        () =>
          page.evaluate(() =>
            Array.from({ length: localStorage.length }, (_, i) => localStorage.getItem(localStorage.key(i)!) ?? "").some((value) =>
              value.includes("saved mobile draft"),
            ),
          ),
        { message: "expected the typed draft to persist to localStorage" },
      )
      .toBe(true);

    // Go back to the session list and open a different (empty) session -> starts collapsed.
    const firstUrl = page.url();
    const backBtn = page.locator("header a, header button").first();
    await backBtn.tap();
    const sessionLinks = page.locator('a[href*="/sessions/"]:not([href$="/new"])');
    await expect(sessionLinks.nth(1)).toBeVisible({ timeout: 10_000 });
    const count = await sessionLinks.count();
    let otherIdx = 0;
    for (let i = 0; i < count; i += 1) {
      const href = (await sessionLinks.nth(i).getAttribute("href")) ?? "";
      if (href && !firstUrl.includes(href)) {
        otherIdx = i;
        break;
      }
    }
    await sessionLinks.nth(otherIdx).tap();
    await expect(textarea(page)).toBeVisible({ timeout: 10_000 });
    await expect(textarea(page)).toHaveValue("");
    await expect(composer(page)).toHaveAttribute("data-composer-collapsed", "");

    // Return to the first session with the saved draft -> starts expanded immediately.
    await page.goBack();
    await expect(sessionLinks.first()).toBeVisible({ timeout: 10_000 });
    await page.goBack();
    await expect(textarea(page)).toBeVisible({ timeout: 10_000 });
    await expect(textarea(page)).toHaveValue("saved mobile draft");
    await expect(composer(page)).not.toHaveAttribute("data-composer-collapsed", "");
  });
}

test.describe("mobile idle composer collapse (webkit)", () => {
  test.skip(({ browserName }) => browserName !== "webkit", "runs in mobile-webkit project");
  registerMobileTouchTests();
});

test.describe("mobile idle composer collapse (chromium)", () => {
  test.use({ ...pixel7Emulation });
  test.skip(({ browserName }) => browserName !== "chromium", "runs in desktop-chromium project with Pixel 7 emulation");
  registerMobileTouchTests();
});

test.describe("desktop composer never collapses", () => {
  test.skip(({ hasTouch }) => hasTouch, "runs in desktop viewport only");

  test("desktop existing session never collapses", async ({ page }) => {
    await openScenario(page, "voice-idle");
    await expect(composer(page)).not.toHaveAttribute("data-composer-collapsed", "");
    await expect(bar(page)).toBeVisible();
  });
});
