import { expect, test, type Page } from "@playwright/test";

// A new chat's draft across the phone breakpoint (768px): the form stays the
// one it was, with what was typed and attached there and the backend picked
// for it — narrowed and widened, and back again. It is kept per device as
// well, for a form built anew. Once a chat is started with it, it is gone: the
// next new chat opens empty.

const WIDE = { width: 1440, height: 1000 };
const NARROW = { width: 720, height: 1000 };
type Size = typeof WIDE;
const DRAFT = "a question typed before the window changed";

const composer = (page: Page) => page.locator("[data-chat-new-composer]");
const field = (page: Page) => composer(page).locator("textarea");
const tab = (page: Page, name: string) => composer(page).getByRole("tab", { name });
const chips = (page: Page) => composer(page).locator("[data-attachment]");

async function open(page: Page, size: Size): Promise<void> {
  await page.setViewportSize(size);
  await page.goto("/chat/new?scenario=voice-idle&theme=light&lang=en&chrome=0");
  await expect(field(page)).toBeVisible();
  await expect(page.locator("html")).not.toHaveAttribute("data-preview-busy", /.*/, { timeout: 15_000 });
}

/** Mark the form on screen, so the one found after a crossing can be told apart from it. */
const mark = (page: Page) => field(page).evaluate((el) => el.setAttribute("data-before-crossing", ""));

/** Cross to `size`: the form there is the same one, and holds the draft as it was. */
async function cross(page: Page, size: Size): Promise<void> {
  await mark(page);
  await page.setViewportSize(size);
  // The layout on that side: a phone's has no panes, a desktop's has the main one.
  await expect(page.locator("[data-pane-id]")).toHaveCount(size === NARROW ? 0 : 1);
  await expect(field(page)).toBeVisible();
  await expect(composer(page).locator("[data-before-crossing]"), "the one before").toHaveCount(1);
  await expect(field(page)).toHaveValue(DRAFT);
  await expect(tab(page, "codex")).toHaveAttribute("aria-selected", "true");
  await expect(chips(page)).toHaveCount(1);
}

for (const from of ["wide", "narrow"] as const) {
  test(`${from === "wide" ? "narrowed" : "widened"} past the breakpoint and back, a new chat keeps its words, attachment and backend`, async ({ page, isMobile }) => {
    test.skip(isMobile, "a window resized across the breakpoint is a desktop's");
    const [start, end] = from === "wide" ? [WIDE, NARROW] : [NARROW, WIDE];
    await open(page, start);
    await tab(page, "codex").click();
    await field(page).fill(DRAFT);
    await composer(page).locator('input[type="file"]:not([accept])').setInputFiles({
      name: "notes.txt",
      mimeType: "text/plain",
      buffer: Buffer.from("a line of notes"),
    });
    await expect(chips(page)).toHaveCount(1);
    // Uploaded: only an attachment the device has is kept.
    await expect(composer(page).locator(".animate-spin")).toHaveCount(0);

    await cross(page, end);
    await cross(page, start);
  });
}

// The preview keeps storage in the page's memory, so this goes back to the
// form within the app rather than by loading it again, and has it built anew
// by another page in between: that form has only the draft to go by.
test("a chat started from the draft leaves nothing behind for the next new chat", async ({ page, isMobile }) => {
  test.skip(isMobile, "a window resized across the breakpoint is a desktop's");
  await open(page, WIDE);
  await tab(page, "codex").click();
  await field(page).fill(DRAFT);
  await field(page).press("Enter");
  await expect(page).toHaveURL(/\/chat\/codex\/[^/?]+/);

  await page.goBack();
  await expect(page).toHaveURL(/\/chat\/new/);
  await expect(field(page)).toHaveValue("");
  await mark(page);
  await page.locator('nav a[href="/terminals"]').click();
  await expect(field(page)).toHaveCount(0);
  await page.goBack();
  await expect(field(page)).toBeVisible();
  await expect(composer(page).locator("[data-before-crossing]")).toHaveCount(0);
  await expect(field(page)).toHaveValue("");
  await expect(tab(page, "claude")).toHaveAttribute("aria-selected", "true");
});
