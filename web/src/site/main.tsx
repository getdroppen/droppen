/*
 * The entry of the site build's pages (`DROPPEN_WEB_ROLE=site`,
 * `web/build/site-build.ts`): the public pages and nothing else, each already
 * drawn in the HTML it came in. `src/main.tsx` stays the entry of every other
 * build, and of a hub that serves its public pages itself.
 *
 * In English, React takes over the page the reader is already looking at: the
 * same elements, so nothing is drawn again, and where they had scrolled to,
 * the pictures and the fonts stay. In another language, the English is thrown
 * away unseen (`boot.ts`) and the page is drawn as `src/main.tsx` draws it,
 * once its language is in.
 */
import { createRoot, hydrateRoot } from "react-dom/client";
import { browserHints, detectKind, osForKind } from "@/features/landing/detect";
import { type FrontPage, frontPage } from "@/features/landing/route";
import { pageViews } from "@/features/landing/site-hooks";
import { languageShown, rootInLanguage, targetLanguage } from "@/i18n";
import { startBadgeSync } from "@/lib/badge";
import { notInstallable, setHostMode } from "@/lib/hub/hosts";
import { startKbNative } from "@/lib/kb-native";
import { EAGER_ATTR } from "./pictures";
import { forget, readReader, settle } from "./reader";
import { SitePages, withIcons } from "./tree";
import "@/index.css";

/** The pages' own chunks, asked for directly to know whether one came: a view's `preload` never says. */
const CHUNKS: Record<FrontPage, () => Promise<unknown>> = {
  landing: () => import("@/features/landing/landing"),
  download: () => import("@/features/landing/download"),
  pricing: () => import("@/features/landing/pricing"),
  privacy: () => import("@/features/landing/privacy"),
  security: () => import("@/features/landing/security/security"),
  terms: () => import("@/features/landing/terms/terms"),
};

setHostMode(import.meta.env.SITE_HOSTS, "site");
notInstallable();
startKbNative();
startBadgeSync();

const container = document.getElementById("root")!;

async function takeOver(page: FrontPage): Promise<void> {
  try {
    await CHUNKS[page]();
  } catch (error) {
    // The page stays as it came: all of it can be read, and its links work.
    console.error("the page's script did not load", error);
    return;
  }
  await pageViews[page].preload();
  const reader = readReader();
  settle(container, reader);
  // What the download page says of its reader is an attribute React takes as it finds it.
  const says = container.querySelector<HTMLElement>("main[data-os]");
  if (says) {
    says.dataset.os = reader.os;
    const detected = osForKind(detectKind(browserHints() ?? { userAgent: "" }));
    if (detected) says.dataset.detected = detected;
  }
  forget(document.documentElement);
  for (const img of container.querySelectorAll(`img[${EAGER_ATTR}]`)) {
    if (!document.documentElement.classList.contains("dark")) img.setAttribute("loading", "eager");
    img.removeAttribute(EAGER_ATTR);
  }
  hydrateRoot(container, withIcons(<SitePages />));
}

async function draw(page: FrontPage | null): Promise<void> {
  if (page) await pageViews[page].preload();
  // Unseen until then, for as long as `hold.ts` lets it: `rootInLanguage` would draw the English after three seconds.
  await languageShown();
  container.replaceChildren();
  forget(document.documentElement);
  rootInLanguage(createRoot(container), withIcons).render(<SitePages />);
}

const page = frontPage(location.pathname);
void (page && targetLanguage() === "en" ? takeOver(page) : draw(page));
