/*
 * The script in the head of every page the site build draws
 * (`web/build/site-build.ts` compiles it and writes it inline; the page's CSP
 * allows it by its hash). It runs before anything is painted:
 *
 * - it says which reader this is, so that the page shows the parts drawn for
 *   them and never another's (`reader.ts`);
 * - the page is drawn in English. A reader of another language is shown
 *   nothing until the page is in theirs, and the tab only the name, as when
 *   there was nothing to show without scripts. If a script of the page does
 *   not load, the English is better than nothing;
 * - an address that names a section opens the page there, not at its top
 *   (`arrive.ts`).
 */
import { arrive, sectionOfAddress } from "./arrive";
import { readerLanguage } from "./language";
import { dimensions, HOLD_ATTR, READER_ATTR, readReader } from "./reader";

const html = document.documentElement;
const reader = readReader();
for (const dimension of dimensions()) html.setAttribute(`${READER_ATTR}-${dimension}`, reader[dimension]);
if (readerLanguage() !== "en") {
  html.setAttribute(HOLD_ATTR, "");
  document.title = "Droppen";
  addEventListener(
    "error",
    (event) => {
      if (event.target instanceof HTMLScriptElement) html.removeAttribute(HOLD_ATTR);
    },
    true,
  );
} else {
  if (sectionOfAddress(location)) html.setAttribute(HOLD_ATTR, "");
  arrive(() => html.removeAttribute(HOLD_ATTR));
}
