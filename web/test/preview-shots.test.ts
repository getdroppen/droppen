import assert from "node:assert/strict";
import path from "node:path";
import test from "node:test";
import {
  buildCaptureMatrix,
  isPathInsideRepo,
  loadScenarioCatalog,
  parsePreviewShotsArgs,
  REPO_ROOT,
  resolveOutDir,
} from "../../scripts/preview-shots.mjs";

test("preview-shots loads full scenario catalog including cloud group", () => {
  const catalog = loadScenarioCatalog();
  assert.equal(catalog.length, 29);
  const cloud = catalog.filter((entry) => entry.group === "cloud");
  assert.equal(cloud.length, 8);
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
  assert.equal(filtered.scenarios.length, 8);
  assert.deepEqual(filtered.themes, ["dark"]);
  assert.deepEqual(filtered.viewports, ["mobile"]);
  assert.equal(filtered.workers, 4);
  assert.equal(filtered.chrome, true);
  assert.equal(filtered.skipBuild, true);
  assert.equal(buildCaptureMatrix(filtered).length, 8);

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
