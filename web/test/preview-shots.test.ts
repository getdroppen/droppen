import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import {
  assertCleanCapture,
  buildCaptureMatrix,
  isPathInsideRepo,
  loadScenarioCatalog,
  parsePreviewShotsArgs,
  REPO_ROOT,
  resolveOutDir,
} from "../../scripts/preview-shots.mjs";

test("preview-shots loads full scenario catalog including cloud group", () => {
  const catalog = loadScenarioCatalog();
  assert.equal(catalog.length, 72);
  const cloud = catalog.filter((entry) => entry.group === "cloud");
  assert.equal(cloud.length, 10);
  assert.ok(cloud.every((entry) => entry.cloud === true));
});

test("preview-shots CLI parses filters, defaults to 2x2 desktop/mobile x light/dark matrix, and validates inputs", () => {
  const catalog = loadScenarioCatalog();

  // Default matrix for one scenario = 4 captures (light/dark × desktop/mobile)
  const one = parsePreviewShotsArgs(["--scenario", "cloud-devices"], catalog);
  assert.equal(one.help, false);
  assert.deepEqual(one.scenarios, ["cloud-devices"]);
  assert.deepEqual(one.themes, ["light", "dark"]);
  assert.deepEqual(one.viewports, ["desktop", "mobile"]);
  assert.equal(one.chrome, false);
  assert.equal(one.workers, 2);

  const matrix = buildCaptureMatrix(one);
  assert.equal(matrix.length, 4);
  assert.deepEqual(
    matrix.map((m) => m.filename),
    [
      "cloud-devices-light-desktop.png",
      "cloud-devices-light-mobile.png",
      "cloud-devices-dark-desktop.png",
      "cloud-devices-dark-mobile.png",
    ],
  );

  // Group + theme + viewport + workers + chrome filters
  const filtered = parsePreviewShotsArgs(
    ["--group", "cloud", "--theme=dark", "--viewport", "mobile", "--workers", "4", "--chrome", "--skip-build"],
    catalog,
  );
  assert.equal(filtered.scenarios.length, 10);
  assert.deepEqual(filtered.themes, ["dark"]);
  assert.deepEqual(filtered.viewports, ["mobile"]);
  assert.equal(filtered.workers, 4);
  assert.equal(filtered.chrome, true);
  assert.equal(filtered.skipBuild, true);
  assert.equal(buildCaptureMatrix(filtered).length, 10);

  // Invalid inputs fail loudly
  assert.throws(() => parsePreviewShotsArgs(["--scenario", "does-not-exist"], catalog), /Unknown --scenario/);
  assert.throws(() => parsePreviewShotsArgs(["--group", "nope"], catalog), /Unknown --group/);
  assert.throws(() => parsePreviewShotsArgs(["--theme", "invalid-theme"], catalog), /Invalid --theme/);
  assert.throws(() => parsePreviewShotsArgs(["--viewport", "invalid-viewport"], catalog), /Invalid --viewport/);
  assert.throws(() => parsePreviewShotsArgs(["--workers", "8"], catalog), /Invalid --workers/);
});

test("preview-shots defaults --out outside repo and rejects any --out path inside repo", () => {
  const defaultOut = resolveOutDir(null, REPO_ROOT);
  assert.equal(isPathInsideRepo(defaultOut, REPO_ROOT), false);

  const explicitTmp = resolveOutDir("/tmp/droppen-preview-shots-test", REPO_ROOT);
  assert.equal(explicitTmp, path.resolve("/tmp/droppen-preview-shots-test"));
  assert.equal(isPathInsideRepo(explicitTmp, REPO_ROOT), false);

  assert.throws(() => resolveOutDir(REPO_ROOT, REPO_ROOT), /Refusing --out inside repository/);
  assert.throws(
    () => resolveOutDir(path.join(REPO_ROOT, "web/shots"), REPO_ROOT),
    /Refusing --out inside repository/,
  );
  assert.throws(
    () => resolveOutDir(path.join(REPO_ROOT, "tmp-shots"), REPO_ROOT),
    /Refusing --out inside repository/,
  );
});

test("preview-shots resolves symlinks before checking --out repo boundary (L1)", (t) => {
  const scratchBase = fs.mkdtempSync(path.join(os.tmpdir(), "droppen-shots-symlink-"));
  t.after(() => fs.rmSync(scratchBase, { recursive: true, force: true }));

  const escapeLink = path.join(scratchBase, "link-into-repo");
  fs.symlinkSync(path.join(REPO_ROOT, "web"), escapeLink);

  // Direct symlink pointing inside repo AND non-existent child beneath it must both be rejected
  assert.equal(isPathInsideRepo(escapeLink, REPO_ROOT), true);
  assert.throws(() => resolveOutDir(escapeLink, REPO_ROOT), /Refusing --out inside repository/);
  assert.throws(
    () => resolveOutDir(path.join(escapeLink, "nested-uncreated/shots"), REPO_ROOT),
    /Refusing --out inside repository/,
  );

  // Symlink pointing outside repo remains allowed
  const safeTarget = path.join(scratchBase, "outside-real");
  fs.mkdirSync(safeTarget);
  const safeLink = path.join(scratchBase, "link-outside");
  fs.symlinkSync(safeTarget, safeLink);
  assert.equal(isPathInsideRepo(safeLink, REPO_ROOT), false);
  assert.equal(resolveOutDir(safeLink, REPO_ROOT), path.resolve(safeLink));
});

test("preview-shots fails non-zero and names the diagnostic on unmocked socket or blocked network (M4)", () => {
  assert.doesNotThrow(() => assertCleanCapture({ errors: [], externalRequests: [], diagnostics: [] }));

  assert.throws(
    () =>
      assertCleanCapture({
        errors: [],
        externalRequests: [],
        diagnostics: [
          {
            kind: "unsupported-socket",
            detail: "/api/agg/ws",
            message: 'MockTransport does not mock socket "/api/agg/ws" (closed with 4404)',
          },
        ],
      }),
    /Preview diagnostics detected \(1\):.*unsupported-socket.*\/api\/agg\/ws/,
  );

  assert.throws(
    () =>
      assertCleanCapture({
        errors: [],
        externalRequests: [],
        diagnostics: [
          {
            kind: "blocked-network",
            detail: "WebSocket wss://api.external.invalid/ws",
            message: "Preview blocked external WebSocket: WebSocket wss://api.external.invalid/ws",
          },
        ],
      }),
    /blocked-network.*wss:\/\/api\.external\.invalid\/ws/,
  );

  assert.throws(
    () =>
      assertCleanCapture({
        errors: [],
        externalRequests: [],
        diagnostics: [
          {
            kind: "unhandled-route",
            detail: "GET /api/unmocked-preview-gap",
            message:
              "MockTransport has no mock route registered for GET /api/unmocked-preview-gap (returned 404 mock_not_found)",
          },
        ],
      }),
    /Preview diagnostics detected \(1\):.*unhandled-route.*GET \/api\/unmocked-preview-gap/,
  );
});
