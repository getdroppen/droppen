// Closing SessionSearchBar resets `listOpen` so reopening search later does
// not automatically pop the match list open over the transcript.
//
// `import * as React` because `web/test` sits outside tsconfig's `include`.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";
import { makeI18n } from "./render.js";

const { window, container } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const { SessionSearchBar } = await import("../src/features/sessions/session-search-view.js");
type SessionSearch = import("../src/features/sessions/session-search-view.js").SessionSearch;

const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } } });

function makeSearch(over: Partial<SessionSearch>): SessionSearch {
  const noop = () => {};
  return {
    open: true,
    openBar: noop,
    close: noop,
    inputRef: { current: null },
    text: "needle",
    setText: noop,
    commitText: noop,
    searching: false,
    error: null,
    result: {
      query: "needle",
      terms: ["needle"],
      ordered: [
        { index: 10, role: "user", kind: "text", field: "text", snippet: "needle one", ranges: [[0, 6]], timestamp: null },
        { index: 20, role: "assistant", kind: "text", field: "text", snippet: "needle two", ranges: [[0, 6]], timestamp: null },
      ],
      total: 2,
      truncated: false,
      atTotal: 25,
    },
    position: 0,
    enter: noop,
    step: noop,
    jumpTo: noop,
    paging: null,
    cancelJump: noop,
    jumpFailed: false,
    ...over,
  };
}

let root: ReturnType<typeof createRoot> | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
});

test("reopening SessionSearchBar starts with the match listbox closed", async () => {
  let setOpen!: (next: boolean) => void;
  function Host() {
    const [open, _setOpen] = React.useState(true);
    setOpen = _setOpen;
    return (
      <I18nextProvider i18n={i18n}>
        <SessionSearchBar search={makeSearch({ open, close: () => _setOpen(false) })} />
      </I18nextProvider>
    );
  }

  root = createRoot(container);
  await act(async () => root!.render(<Host />));

  const listBtn = () => container.querySelector<HTMLButtonElement>('button[aria-label="list of matches"]')!;
  assert.equal(listBtn().getAttribute("aria-expanded"), "false");
  assert.equal(container.querySelector('[role="listbox"]'), null);

  // Open the match list dropdown
  await act(async () => {
    listBtn().dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
  });
  assert.equal(listBtn().getAttribute("aria-expanded"), "true");
  assert.ok(container.querySelector('[role="listbox"]'), "match listbox opens on click");

  // Close the search bar without picking a match
  await act(async () => setOpen(false));
  assert.equal(container.querySelector('[role="search"]'), null);

  // Reopen the search bar with matches present -> listbox must stay closed
  await act(async () => setOpen(true));
  assert.equal(listBtn().getAttribute("aria-expanded"), "false", "list toggle resets when bar closes");
  assert.equal(container.querySelector('[role="listbox"]'), null, "match listbox does not auto-open on reopen");
});
