import assert from "node:assert/strict";
import test from "node:test";
import { BOTTOM_CHROME_SELECTOR, computeFloatingBottomStyle } from "../src/lib/floating-bottom.js";

test("desktop widths (>= 768px) never override floating notice positioning", () => {
  for (const width of [768, 1225, 1280, 1440]) {
    const mobile = width < 768;
    const toast = computeFloatingBottomStyle({
      mobile,
      active: true,
      clearance: 220,
      visibleTop: 0,
      viewportHeight: 900,
      toastHeight: 56,
      stackAboveToast: false,
    });
    const downloads = computeFloatingBottomStyle({
      mobile,
      active: true,
      clearance: 220,
      visibleTop: 0,
      viewportHeight: 900,
      toastHeight: 56,
      stackAboveToast: true,
    });
    assert.equal(toast, null, `desktop ${width}px must not override toast bottom`);
    assert.equal(downloads, null, `desktop ${width}px must not override downloads bottom`);
  }
});

test("mobile lifts toast above bottom dock and stacks downloads above toast", () => {
  const toast = computeFloatingBottomStyle({
    mobile: true,
    active: true,
    clearance: 240,
    visibleTop: 0,
    viewportHeight: 844,
    toastHeight: 52,
    stackAboveToast: false,
  });
  assert.ok(toast);
  assert.equal(toast.bottom, "max(calc(12px + env(safe-area-inset-bottom, 0px)), 248px)");

  const downloadsWithToast = computeFloatingBottomStyle({
    mobile: true,
    active: true,
    clearance: 240,
    visibleTop: 0,
    viewportHeight: 844,
    toastHeight: 52,
    stackAboveToast: true,
  });
  assert.ok(downloadsWithToast);
  assert.equal(downloadsWithToast.bottom, "calc(max(calc(12px + env(safe-area-inset-bottom, 0px)), 248px) + 60px)");
  assert.equal(downloadsWithToast.availablePx, 844 - 248 - 60 - 8);

  // When toast dismisses (toastHeight -> 0), downloads fall back to the base clearance.
  const downloadsAlone = computeFloatingBottomStyle({
    mobile: true,
    active: true,
    clearance: 240,
    visibleTop: 0,
    viewportHeight: 844,
    toastHeight: 0,
    stackAboveToast: true,
  });
  assert.ok(downloadsAlone);
  assert.equal(downloadsAlone.bottom, "max(calc(12px + env(safe-area-inset-bottom, 0px)), 248px)");
  assert.equal(downloadsAlone.availablePx, 844 - 248 - 8);
});

test("mobile clamps maxHeight cleanly when soft keyboard shrinks viewport", () => {
  const res = computeFloatingBottomStyle({
    mobile: true,
    active: true,
    clearance: 360,
    visibleTop: 0,
    viewportHeight: 520,
    toastHeight: 68,
    stackAboveToast: true,
  });
  assert.ok(res);
  assert.equal(res.availablePx, 520 - 368 - 76 - 8);
  assert.equal(res.maxHeight, `${520 - 368 - 76 - 8}px`);
});

test("bottom chrome selector includes full bottom dock wrappers and bars above composer", () => {
  assert.match(BOTTOM_CHROME_SELECTOR, /\.pb-safe/);
  assert.match(BOTTOM_CHROME_SELECTOR, /nav\.pb-safe/);
  assert.match(BOTTOM_CHROME_SELECTOR, /\[data-activity-bar\]/);
  assert.match(BOTTOM_CHROME_SELECTOR, /\[data-permissions-dock\]/);
  assert.match(BOTTOM_CHROME_SELECTOR, /\[data-composer-tray\]/);
  assert.match(BOTTOM_CHROME_SELECTOR, /\[data-composer\]/);
});
