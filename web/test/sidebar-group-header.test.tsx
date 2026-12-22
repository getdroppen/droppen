import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, createRootRoute, createRouter, RouterContextProvider } from "@tanstack/react-router";
import { jsdomFragment } from "./jsdom.js";
import * as React from "react";
import { createResident, createSessionSummary, type SessionSummary } from "../fixtures/datasets/sessions.js";
import { GroupHeader, SESSION_LIST_SCROLLER_CLASS } from "../src/features/sessions/sessions-layout.js";
import { makeI18n, pageDraw } from "./render.js";

const router = createRouter({ routeTree: createRootRoute(), history: createMemoryHistory() });
const queryClient = new QueryClient();
const draw = pageDraw(
  makeI18n({ lng: "en", resources: { en: { translation: {} } } }),
  (node) => (
    <QueryClientProvider client={queryClient}>
      <RouterContextProvider router={router}>{node}</RouterContextProvider>
    </QueryClientProvider>
  ),
);

function renderHeader(props: {
  list: SessionSummary[];
  isOpen: boolean;
  device?: string | null;
  menuOpen?: boolean;
}) {
  const frag = jsdomFragment(
    draw(
      <GroupHeader
        dir="/workspace/shop-api"
        collapseKey="owned:/workspace/shop-api"
        list={props.list}
        isOpen={props.isOpen}
        onToggle={() => {}}
        device={props.device}
        menuOpen={props.menuOpen}
      />,
    ),
  );
  const button = frag.querySelector("button");
  assert.ok(button, "GroupHeader renders a button");
  return button;
}

const idle = createSessionSummary({ id: "s-idle", source: "claude", title: "Idle session", status: "waiting" });
const working = createSessionSummary({
  id: "s-work",
  source: "claude",
  title: "Working session",
  status: "running",
  activity: "working",
  unread: true,
  unreadCount: 5,
  resident: createResident({ phase: "working", background: 2 }),
});
const asking = createSessionSummary({
  id: "s-ask",
  source: "claude",
  title: "Asking session",
  status: "running",
  activity: "working",
  asking: true,
  resident: createResident({ phase: "working", asking: true }),
});

test("GroupHeader omits data-allow-color and uses warm neutral paper surface with hover/popup-only 1px inset stroke", () => {
  for (const isOpen of [false, true]) {
    for (const menuOpen of [false, true]) {
      const btn = renderHeader({ list: [idle], isOpen, device: "mac-mini", menuOpen });
      const tokens = btn.className.split(/\s+/).filter(Boolean);

      assert.equal(btn.hasAttribute("data-allow-color"), false, "no data-allow-color exemption");
      assert.equal(btn.hasAttribute("data-popup-open"), menuOpen, "menuOpen reflects data-popup-open");

      // Resting surface: warm paper lift (bg-bg), rounded-sm, h-7, mb-1, and NO resting border/inset stroke.
      assert.ok(tokens.includes("bg-bg"), "resting surface uses bg-bg");
      assert.ok(tokens.includes("rounded-sm"), "keeps rounded-sm corners");
      assert.ok(tokens.includes("h-7"), "keeps h-7 height");
      assert.ok(tokens.includes("mb-1"), "keeps mb-1 bottom spacing");
      assert.equal(
        tokens.some((c) => /^shadow-|^ring-|^border(?:-|$)/.test(c)),
        false,
        `no resting border/ring/shadow stroke on GroupHeader (got: ${btn.className})`,
      );

      // Hover and popup-open lift to bg-card with a 1px inset border-strong stroke.
      assert.ok(tokens.includes("hover:bg-card"), "hover lifts to bg-card");
      assert.ok(
        tokens.includes("hover:shadow-[inset_0_0_0_1px_var(--color-border-strong)]"),
        "hover shows 1px inset border-strong stroke",
      );
      assert.ok(tokens.includes("data-[popup-open]:bg-card"), "popup-open matches hover bg-card");
      assert.ok(
        tokens.includes("data-[popup-open]:shadow-[inset_0_0_0_1px_var(--color-border-strong)]"),
        "popup-open matches hover 1px inset border-strong stroke",
      );

      // Zero legacy steel-blue group-* utilities anywhere inside GroupHeader.
      assert.doesNotMatch(btn.outerHTML, /\b(?:bg|text|border)-group-|--color-group-/);

      // Neutral typography & iconography: ink semibold title, faint caret/folder/device/count.
      const label = btn.querySelector("[data-label]");
      assert.ok(label, "renders directory label");
      assert.equal(label.textContent, "shop-api");
      assert.match(label.className, /\bfont-semibold\b/);
      assert.match(label.className, /\btext-fg\b/);

      const svgs = [...btn.querySelectorAll("svg")];
      assert.ok(svgs.length >= 2, "renders caret and folder icons");
      assert.match(svgs[0]!.getAttribute("class") ?? "", /\btext-faint\b/);
      assert.match(svgs[1]!.getAttribute("class") ?? "", /\btext-faint\b/);

      const device = btn.querySelector("[data-group-device]");
      assert.ok(device, "renders device badge when provided");
      assert.match(device.className, /\btext-faint\b/);

      const count = btn.querySelector("span.ml-auto > span:last-child");
      assert.ok(count, "renders session count");
      assert.equal(count.textContent, "1");
      assert.match(count.className, /\btext-faint\b/);
    }
  }
});

test("GroupHeader preserves left 2px status edge when collapsed and right-side status badges", () => {
  const collapsedAsking = renderHeader({ list: [working, asking, idle], isOpen: false });
  const edge = collapsedAsking.querySelector("[data-edge]");
  assert.ok(edge, "collapsed header keeps 2px status edge");
  assert.equal(edge.getAttribute("data-edge"), "asking");
  assert.ok(edge.className.split(/\s+/).includes("w-[2px]"), "edge bar keeps 2px width");
  assert.equal(collapsedAsking.querySelector('[data-activity="asking"]')?.textContent, "1");
  assert.equal(collapsedAsking.querySelector('[data-activity="working"]')?.textContent, "1");
  assert.equal(collapsedAsking.querySelector('[data-activity="background"]')?.textContent, "1");
  assert.equal(collapsedAsking.querySelector("[data-unread]")?.getAttribute("data-unread"), "5");

  const collapsedWorking = renderHeader({ list: [working, idle], isOpen: false });
  assert.equal(collapsedWorking.querySelector("[data-edge]")?.getAttribute("data-edge"), "working");

  const expanded = renderHeader({ list: [working, asking, idle], isOpen: true });
  assert.equal(expanded.querySelector("[data-edge]"), null, "expanded header omits left edge while keeping badges");
  assert.equal(expanded.querySelector('[data-activity="asking"]')?.textContent, "1");
  assert.equal(expanded.querySelector('[data-activity="working"]')?.textContent, "1");
  assert.equal(expanded.querySelector("[data-unread]")?.getAttribute("data-unread"), "5");
});

test("index.css does not declare removed --color-group-* tokens", () => {
  const css = readFileSync(new URL("../src/index.css", import.meta.url), "utf8");
  assert.doesNotMatch(css, /--color-group-/);
});

test("SESSION_LIST_SCROLLER_CLASS reserves 4px top and bottom padding and scroll-padding for 3px focus halos", () => {
  const tokens = SESSION_LIST_SCROLLER_CLASS.split(/\s+/).filter(Boolean);
  assert.ok(tokens.includes("overflow-y-auto"), "keeps vertical scrolling");
  const hasTop = tokens.includes("py-1") || tokens.includes("pt-1");
  const hasBottom = tokens.includes("py-1") || tokens.includes("pb-1");
  assert.ok(hasTop, `top padding >= 4px for first-row focus halo (got: ${SESSION_LIST_SCROLLER_CLASS})`);
  assert.ok(hasBottom, `bottom padding >= 4px for last-row focus halo (got: ${SESSION_LIST_SCROLLER_CLASS})`);
  const hasScrollBottom = tokens.includes("scroll-py-1") || tokens.includes("scroll-pb-1");
  assert.ok(hasScrollBottom, `scroll-padding-bottom >= 4px for Tab focus reveal (got: ${SESSION_LIST_SCROLLER_CLASS})`);
});
