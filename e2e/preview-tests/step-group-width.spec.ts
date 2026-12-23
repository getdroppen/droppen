import { expect, test, type Locator, type Page } from "@playwright/test";

const SCENARIO = "session-steps-only-bubble";
const urlFor = (route: string, theme: "light" | "dark" = "light") =>
  `${route}?scenario=${SCENARIO}&theme=${theme}&lang=en&chrome=0`;

interface RowBoundsReport {
  row: number;
  overflowRight: number;
  overflowLeft: number;
  overlap: number;
  text: string;
}

/**
 * Inspect every step row inside an open `details[data-step-group]`:
 * the right-side meta group (duration + status icon/badge) and every visible
 * duration/status element must stay inside the step group box without
 * overlapping the tool name.
 */
async function measureStepRows(group: Locator): Promise<RowBoundsReport[]> {
  return group.evaluate((el) => {
    const gr = el.getBoundingClientRect();
    const rows = [...el.querySelectorAll<HTMLElement>("[data-step-row]")];
    return rows.map((row, idx) => {
      const summary = row.querySelector<HTMLElement>(":scope > summary, :scope > div");
      const line = summary?.firstElementChild as HTMLElement | null;
      const rightMeta = line?.querySelector<HTMLElement>(":scope > span.ml-auto") ?? null;
      const toolName = line?.querySelector<HTMLElement>("[data-tool-name]") ?? null;
      const targets = [
        ...(rightMeta ? [rightMeta] : []),
        ...row.querySelectorAll<HTMLElement>("[data-live-duration], [data-live]"),
      ];
      let overflowRight = 0;
      let overflowLeft = 0;
      for (const node of targets) {
        const r = node.getBoundingClientRect();
        if (r.width === 0 && r.height === 0) continue;
        overflowRight = Math.max(overflowRight, r.right - gr.right);
        overflowLeft = Math.max(overflowLeft, gr.left - r.left);
      }
      let overlap = 0;
      if (toolName && rightMeta) {
        const tr = toolName.getBoundingClientRect();
        const mr = rightMeta.getBoundingClientRect();
        if (tr.width > 0 && mr.width > 0) {
          overlap = Math.max(0, tr.right - mr.left);
        }
      }
      return {
        row: idx + 1,
        overflowRight: +overflowRight.toFixed(1),
        overflowLeft: +overflowLeft.toFixed(1),
        overlap: +overlap.toFixed(1),
        text: (line?.textContent ?? "").trim().slice(0, 60),
      };
    });
  });
}

/** Return the bubble card element enclosing a locator inside a `BubbleRun`. */
async function bubbleWidthOf(locator: Locator): Promise<number> {
  return locator.evaluate((el) => {
    // Bubble card is the direct bordered rounded-md div inside the flex row.
    let cur: HTMLElement | null = el as HTMLElement;
    while (cur && cur.parentElement) {
      if (cur.classList.contains("max-w-[85%]")) {
        return +cur.getBoundingClientRect().width.toFixed(1);
      }
      cur = cur.parentElement;
    }
    throw new Error("Could not find enclosing BubbleRun card");
  });
}

async function openStepGroupAndCheck(page: Page, groupIndex: number, refBubble: Locator, viewportWidth: number) {
  const group = page.locator("details[data-step-group]").nth(groupIndex);
  await expect(group).toBeVisible();
  await expect(group).not.toHaveAttribute("open", "");

  const refWidth = await bubbleWidthOf(refBubble);
  const collapsedWidth = await bubbleWidthOf(group);
  if (viewportWidth >= 1024) {
    expect(collapsedWidth, `collapsed bubble at ${viewportWidth}px stays compact`).toBeLessThan(refWidth - 40);
  }

  // Expand the step group and wait for lazy step rows to mount.
  await group.locator(":scope > summary").click();
  await expect(group).toHaveAttribute("open", "");
  await expect(group.locator("[data-step-row]").first()).toBeVisible();

  // Wait for layout settle and verify bubble width matches long-prose bubble width.
  await expect
    .poll(async () => Math.abs((await bubbleWidthOf(group)) - (await bubbleWidthOf(refBubble))), {
      message: `expanded steps-only bubble matches long-prose width at ${viewportWidth}px`,
    })
    .toBeLessThanOrEqual(1.5);

  // Every step row's duration and status icon stays strictly inside the step group box.
  const rows = await measureStepRows(group);
  expect(rows.length).toBeGreaterThanOrEqual(3);
  for (const r of rows) {
    expect(r.overflowRight, `row ${r.row} (${r.text}) right edge inside step box at ${viewportWidth}px`).toBeLessThanOrEqual(0.5);
    expect(r.overflowLeft, `row ${r.row} (${r.text}) left edge inside step box at ${viewportWidth}px`).toBeLessThanOrEqual(0.5);
    expect(r.overlap, `row ${r.row} (${r.text}) tool name does not overlap right meta at ${viewportWidth}px`).toBeLessThanOrEqual(0.5);
  }

  // Open the last tool row inside this group (which carries the 10-line JSON Input)
  // and verify the code well uses the full available inner width of the step box.
  const toolRows = group.locator('details[data-step-row="tool"]');
  const targetTool = toolRows.last();
  await targetTool.locator(":scope > summary").click();
  await expect(targetTool).toHaveAttribute("open", "");
  await expect(targetTool.locator("[data-step-detail] [data-step-well]").first()).toBeVisible();

  const wellGeom = await group.evaluate((el) => {
    const gr = el.getBoundingClientRect();
    const well = el.querySelector<HTMLElement>("[data-step-detail] [data-step-well]");
    const pre = well?.querySelector<HTMLElement>("pre") ?? null;
    if (!well || !pre) return null;
    const wr = well.getBoundingClientRect();
    const pr = pre.getBoundingClientRect();
    return {
      groupW: +gr.width.toFixed(1),
      wellW: +wr.width.toFixed(1),
      rightGap: +(gr.right - wr.right).toFixed(1),
      preW: +pr.width.toFixed(1),
      wellInnerW: +(wr.width - parseFloat(getComputedStyle(well).paddingLeft) - parseFloat(getComputedStyle(well).paddingRight)).toFixed(1),
    };
  });
  expect(wellGeom, `expanded step detail well present at ${viewportWidth}px`).not.toBeNull();
  expect(wellGeom!.rightGap, `code well reaches right edge of step box at ${viewportWidth}px`).toBeLessThanOrEqual(12);
  expect(wellGeom!.wellW, `code well fills step group width at ${viewportWidth}px`).toBeGreaterThanOrEqual(wellGeom!.groupW - 40);
  expect(Math.abs(wellGeom!.preW - wellGeom!.wellInnerW), `pre fills code well inner width at ${viewportWidth}px`).toBeLessThanOrEqual(1.5);

  // Streaming prose arriving while the step group is open must not jump bubble width.
  const widthBeforeStream = await bubbleWidthOf(group);
  const widthAfterStream = await group.evaluate((el) => {
    let bubble: HTMLElement | null = el as HTMLElement;
    while (bubble && !bubble.classList.contains("max-w-[85%]")) bubble = bubble.parentElement;
    if (!bubble) throw new Error("missing bubble");
    const prose = document.createElement("div");
    prose.className = "py-1";
    prose.textContent =
      "Streaming reply text arriving after the step group has been opened should never cause the bubble width to jump across frames.";
    bubble.appendChild(prose);
    const w = +bubble.getBoundingClientRect().width.toFixed(1);
    prose.remove();
    return w;
  });
  expect(Math.abs(widthAfterStream - widthBeforeStream), `zero width jump on streaming prose at ${viewportWidth}px`).toBeLessThanOrEqual(1);

  // Collapse the tool row and the step group back down.
  await targetTool.locator(":scope > summary").click();
  await group.locator(":scope > summary").click();
  await expect(group).not.toHaveAttribute("open", "");
  if (viewportWidth >= 1024) {
    await expect.poll(() => bubbleWidthOf(group)).toBeLessThan(refWidth - 40);
  }
}

test("running steps-only bubble expands to full bubble width with in-bounds rows and full-width code block", async ({
  page,
  isMobile,
}) => {
  await page.goto(urlFor("/sessions/acp/sess-steps-only-running"));
  const refBubble = page.getByText("The staging worker pool currently runs four consumers").first();
  await expect(refBubble).toBeVisible();
  await page.evaluate(() => document.fonts.ready);

  const widths = isMobile ? [390, 768] : [1440, 768, 390];
  for (const width of widths) {
    await page.setViewportSize({ width, height: width < 768 ? 844 : 1000 });
    await openStepGroupAndCheck(page, 0, refBubble, width);
    const docOverflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
    expect(docOverflow, `no document overflow at ${width}px`).toBeLessThanOrEqual(1);
  }
});

test("completed steps-only and short-prose bubbles expand to full bubble width with in-bounds rows", async ({
  page,
  isMobile,
}) => {
  await page.goto(urlFor("/sessions/acp/sess-steps-only-completed"));
  const refBubble = page.getByText("The staging worker pool currently runs four consumers").first();
  await expect(refBubble).toBeVisible();
  await page.evaluate(() => document.fonts.ready);

  const widths = isMobile ? [390] : [1440, 768, 390];
  for (const width of widths) {
    await page.setViewportSize({ width, height: width < 768 ? 844 : 1000 });
    // Group 0: pure completed steps-only bubble (includes long MCP name + failed exit 1)
    await openStepGroupAndCheck(page, 0, refBubble, width);
    // Group 1: steps + very short prose ("Done.")
    await openStepGroupAndCheck(page, 1, refBubble, width);
  }
});

test("narrow 320px split pane keeps step duration and status icons inside the step box", async ({
  page,
  isMobile,
}) => {
  test.skip(isMobile, "split screens are desktop-only");
  // Size viewport so the 0.32 left split pane lands right around 320px wide.
  await page.setViewportSize({ width: 1080, height: 1000 });
  await page.goto(urlFor("/screens/scr-steps-split"));

  const leftPane = page.locator(".session-pane-container").first();
  await expect(leftPane).toBeVisible();
  await page.evaluate(() => document.fonts.ready);

  const paneWidth = await leftPane.evaluate((el) => Math.round(el.getBoundingClientRect().width));
  expect(paneWidth, "left split pane is narrow (~320px)").toBeLessThanOrEqual(345);
  expect(paneWidth).toBeGreaterThanOrEqual(280);

  const group = leftPane.locator("details[data-step-group]").first();
  await group.locator(":scope > summary").click();
  await expect(group).toHaveAttribute("open", "");
  await expect(group.locator("[data-step-row]").first()).toBeVisible();

  const rows = await measureStepRows(group);
  expect(rows.length).toBeGreaterThanOrEqual(4);
  for (const r of rows) {
    expect(r.overflowRight, `narrow pane (${paneWidth}px) row ${r.row} (${r.text}) right edge`).toBeLessThanOrEqual(0.5);
    expect(r.overflowLeft, `narrow pane (${paneWidth}px) row ${r.row} (${r.text}) left edge`).toBeLessThanOrEqual(0.5);
    expect(r.overlap, `narrow pane (${paneWidth}px) row ${r.row} (${r.text}) overlap`).toBeLessThanOrEqual(0.5);
  }
});
