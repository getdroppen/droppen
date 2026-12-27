// Every note `web/src` keeps for one account in the browser's storage — a key
// built from the account's id (`rh.hub.…${account}…`), counted in each file's
// parsed code — is forgotten by a wipe of that account (`forgetBrowser`,
// `lib/hub/account/wipe.ts`), or listed here as kept, with its reason. One
// more anywhere turns this red: forget it in the wipe, or list it here. And
// a wipe forgets every one listed as forgotten, keeps the ones listed as
// kept, and touches no other account's. It is a census, not a proof: a key
// built some other way is not counted.
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import test from "node:test";
import ts from "typescript";
import { CloudAccount } from "../src/lib/hub/account.js";
import { HINTS } from "../src/lib/hub/account-storage.js";
import { MemorySeenStore } from "../src/lib/hub/seen-store.js";
import { createV2Genesis, FakeKeysHub, HUB_ORIGIN } from "./fake-keys-hub.js";
import { keyStoreBrowsers } from "./fake-indexeddb.js";
import { MemoryStorage } from "./storage.js";

const SRC = resolve(import.meta.dirname, "../src");

type Ids = { account: string; device: string };

/**
 * Each key shape (its literal text, with `{…}` for what is put in), keys of
 * that shape for an account on this device (none: not a storage key), and,
 * when a wipe keeps it, why.
 */
const NOTES: Record<string, { keys?: (ids: Ids) => string[]; kept?: string }> = {
  "{DEVICE_NOTE_PREFIX}{account}": { keys: ({ account }) => [`rh.hub.device.${account}`] },
  "{DEVICE_KEY_NOTE_PREFIX}{account}": { keys: ({ account }) => [`rh.hub.devicekey.${account}`] },
  "rh.hub.lost.{account}": { keys: ({ account }) => [`rh.hub.lost.${account}`] },
  "rh.hub.lost-why.{account}": { keys: ({ account }) => [`rh.hub.lost-why.${account}`] },
  "rh.hub.afresh.{account}": { keys: ({ account }) => [`rh.hub.afresh.${account}`] },
  "rh.hub.recovered.{account}.{device}": { keys: ({ account, device }) => [`rh.hub.recovered.${account}.${device}`] },
  "rh.hub.keyreq.{account}.{device}": { keys: ({ account, device }) => [`rh.hub.keyreq.${account}.${device}`] },
  "rh.hub.hostkeyreq.{account}.{device}": { keys: ({ account, device }) => [`rh.hub.hostkeyreq.${account}.${device}`] },
  "rh.hub.hostkeysent.{account}.{device}.{to}": { keys: ({ account, device }) => [`rh.hub.hostkeysent.${account}.${device}.d-2`, `rh.hub.hostkeysent.${account}.d-before.d-2`] },
  "rh.hub.hostkeysent.{account}.": { kept: "not a key: where every one of the account's notes above starts, whichever of its devices this browser was" },
  "rh.hub.ack.{account}.{device}": { keys: ({ account, device }) => [`rh.hub.ack.${account}.${device}`] },
  "rh.hub.reenroll.dismissed.{account}": { keys: ({ account }) => [`rh.hub.reenroll.dismissed.${account}`] },
  "rh.hub.reenroll.connected.{account}": { keys: ({ account }) => [`rh.hub.reenroll.connected.${account}`] },
  "rh.hub.renewal.disputes.{account}": { keys: ({ account }) => [`rh.hub.renewal.disputes.${account}`] },
  "rh.hub.renewal.localAssured.{account}": { keys: ({ account }) => [`rh.hub.renewal.localAssured.${account}`] },
  "rh.hub.host-names.{account}": { keys: ({ account }) => [`rh.hub.host-names.${account}`] },
  "rh.hub.reencrypt.v2.{account}": { keys: ({ account }) => [`rh.hub.reencrypt.v2.${account}`] },
  "rh.hub.seen.{account}": { keys: ({ account }) => [`rh.hub.seen.${account}`] },
  "rh.hub.machine.{account}": { keys: ({ account }) => [`rh.hub.machine.${account}`] },
  "rh.hub.home.{account}": { keys: ({ account }) => [`rh.hub.home.${account}`] },
  "rh.hub.sign-in-changes.{account}": { keys: ({ account }) => [`rh.hub.sign-in-changes.${account}`] },
  "rh.hub.registered.dismissed.{account}": { keys: ({ account }) => [`rh.hub.registered.dismissed.${account}`] },
  "rh.hub.hint.{hint}.{account}": { keys: ({ account }) => HINTS.map((hint) => `rh.hub.hint.${hint}.${account}`) },
  "rh.hub.genesis.{account}": {
    keys: ({ account }) => [`rh.hub.genesis.${account}`],
    kept: "the genesis this browser pinned for the account, where older pages kept it: kept on purpose, so a chain served later under another genesis is taken for the fork it is (`chain-trust.ts`)",
  },
  "{JOIN_CODE_PREFIX}-{base32(code.accountFingerprint)}-{base32(code.secret)}": { kept: "not a storage key: what a join code's link says after the `#`, kept nowhere" },
  "rh.hub.renewal.{account}.{host}": { kept: "not a storage key: the Web Lock a page holds while it renews a host's identity key" },
};

function sources(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) return sources(path);
    return /\.tsx?$/.test(entry.name) && !entry.name.endsWith(".d.ts") ? [path] : [];
  });
}

/** The account keys `source` builds: each template under `rh.` (or a `…PREFIX` const) with the account in it, as its shape. */
function keyShapes(source: string, name = "x.ts"): string[] {
  const file = ts.createSourceFile(name, source, ts.ScriptTarget.Latest, true, name.endsWith(".tsx") ? ts.ScriptKind.TSX : ts.ScriptKind.TS);
  const shapes: string[] = [];
  const visit = (node: ts.Node) => {
    if (ts.isTemplateExpression(node)) {
      const parts = node.templateSpans.map((span) => span.expression.getText(file));
      const shape = node.head.text + node.templateSpans.map((span, i) => `{${parts[i]}}${span.literal.text}`).join("");
      if (parts.some((part) => /account/i.test(part)) && (shape.startsWith("rh.") || /^\{[A-Z_]*PREFIX\}/.test(shape))) shapes.push(shape);
    }
    ts.forEachChild(node, visit);
  };
  visit(file);
  return shapes;
}

test("the census finds account keys in templates, not in comments or strings, nor keys of no account", () => {
  const shapes = keyShapes(
    [
      "// `rh.hub.x.${account}` in a comment",
      'const s = "rh.hub.y.${account}";',
      "const a = (account: string) => `rh.hub.a.${account}`;",
      "const b = (account: string, d: string) => `${NOTE_PREFIX}${account}.${d}`;",
      "const c = (id: string) => `rh.hub.c.${id}`;",
      "const d = `x.${account}`;",
      "",
    ].join("\n"),
  );
  assert.deepEqual(shapes, ["rh.hub.a.{account}", "{NOTE_PREFIX}{account}.{d}"]);
});

test("every note web/src keeps for an account is one a wipe forgets, or listed as kept with its reason", () => {
  const found = new Map<string, string[]>();
  for (const path of sources(SRC)) {
    for (const shape of keyShapes(readFileSync(path, "utf8"), path)) found.set(shape, [...(found.get(shape) ?? []), relative(SRC, path)]);
  }
  const unlisted = [...found].filter(([shape]) => !(shape in NOTES)).map(([shape, files]) => `${shape} (${files.join(", ")})`);
  assert.deepEqual(unlisted, [], "forget it in the wipe (`forgetBrowser`), or list it in NOTES with why it is kept");
  assert.deepEqual(
    Object.keys(NOTES).filter((shape) => !found.has(shape)),
    [],
    "a note listed that no code keeps any more",
  );
  for (const [shape, { keys, kept }] of Object.entries(NOTES)) assert.ok(keys || kept?.trim(), `${shape}: keys to try, or why it is kept`);
});

const g = globalThis as { localStorage?: unknown };

for (const { name, make } of keyStoreBrowsers) {
  test(`${name}: a wipe forgets every note listed as forgotten, keeps the ones listed as kept, and no other account's`, async () => {
    const hub = new FakeKeysHub();
    const storage = new MemoryStorage();
    // The pages' own modules keep their notes in the browser's `localStorage`: the account's storage here.
    g.localStorage = storage;
    try {
      const api = hub.api();
      const a = await CloudAccount.open(api, await api.login("someone@example.test", "a password"), make().page(), {
        origin: HUB_ORIGIN,
        storage,
        seen: new MemorySeenStore(),
        keyReadRetryMs: [0],
        crossTab: null,
        lifeHints: null,
      });
      await createV2Genesis(a, false);
      const own = { account: a.account, device: a.deviceId };
      const other = { account: "a-other", device: "d-other" };
      const notes = Object.values(NOTES).filter((note) => note.keys);
      const keysOf = (ids: Ids, kept?: boolean) => notes.filter((note) => kept === undefined || Boolean(note.kept) === kept).flatMap((note) => note.keys!(ids));
      for (const ids of [own, other]) for (const key of keysOf(ids)) storage.setItem(key, "1");
      await a.wipe();
      const left = (ids: Ids, kept: boolean) => keysOf(ids, kept).map((key) => [key, storage.getItem(key)]);
      assert.deepEqual(left(own, false), left(own, false).map(([key]) => [key, null]), "every note of the account's is forgotten");
      assert.deepEqual(left(own, true), left(own, true).map(([key]) => [key, "1"]), "but those kept on purpose");
      assert.deepEqual(
        keysOf(other).filter((key) => storage.getItem(key) !== "1"),
        [],
        "another account's are all there",
      );
    } finally {
      delete g.localStorage;
    }
  });
}
