// What this browser keeps for a machine (`lib/machines/storage.ts`), against a
// fixture of the keys a browser holds today, from before machines had keys.
//
// - The local page reads and writes exactly today's keys: an upgrade changes
//   nothing in its storage, and a rolled-back build still finds everything.
// - On droppen.app — no local machine; the keys were written for whichever
//   machine was open — each key is taken over (moved, once) by the first
//   machine that asks for it: a session's draft by that session's machine, a
//   page-wide one by the machine open first. This browser's own keys (theme,
//   panels, the hub account, the login) are never touched.
// - When both keys are there — a tab still on an older build wrote the old one
//   after the move — nothing it wrote is dropped: a page-wide value from it
//   wins, the newer draft wins, and two outboxes are merged by message id.
import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";
import { stashPendingMessage, takePendingMessage } from "../src/features/chat/pending-message.js";
import { LAST_DIR_NAME, readLastFilesDir, writeLastFilesDir } from "../src/features/files/files-prefs.js";
import { claimSessionDraft, readSessionDraftSnapshot, sessionDraftKey } from "../src/features/sessions/session-draft.js";
import { rotationDismissName } from "../src/features/accounts/session-rotation.js";
import { LOCAL } from "../src/lib/machines/key.js";
import { closeMachine, openMachine, setHome, setShell } from "../src/lib/machines/registry.js";
import { openHubMachine } from "../src/lib/machines/shells/hub.js";
import {
  machineCacheKey,
  machineStorageKey,
  readMachineItem,
  writeMachineItem,
} from "../src/lib/machines/storage.js";
import { directTransport } from "../src/lib/transport/index.js";
import { MemoryStorage } from "./storage.js";

/** This browser's own keys, as a browser holds them today. */
const DEVICE = {
  "rh.auth.token": "tok-1",
  "rh.theme": "dark",
  "rh.fontSize": "large",
  "rh.lang": "zh-CN",
  "rh.panel.width.sessions": "320",
  "rh.panel.sessions": "1",
  "rh.sessions.backgroundPanelOpen": "1",
  "rh.files.showHidden": "1",
  "rh.hub.session": '{"account":"a-1","token":"t"}',
  "rh.hub.machine.a-1": "m-a",
  "rh.relays.manual": "r-1",
};

/** A machine's keys, as a browser holds them today (no machine named). */
const MACHINE = {
  "rh.draft.claude.s-1": '{"version":1,"text":"half a thought","revision":"r1"}',
  "rh.draft.codex.s-2": "a draft from before the versioned format",
  "rh.queue.claude.s-1": '[{"clientMessageId":"c-1","text":"queued","state":"unknown"}]',
  "rh.rotation-dismissed.claude.s-1": "2026-10-16T10:00:00.000Z",
  "rh.files.lastDir": "/Users/me/Projects",
  "rh.sessions.collapsedDirs": '["owned:/Users/me/Projects/app"]',
  "rh.composer.enterToSend": "modifier",
  "rh.composer.model.claude": "opus",
};

const TODAY = { ...DEVICE, ...MACHINE };

/** Everything the app reads for a machine, through the same helpers it uses. */
function readEverything(storage: MemoryStorage, machine: string) {
  const s1 = { machine, source: "claude", id: "s-1" };
  claimSessionDraft(storage, s1);
  return {
    draft: readSessionDraftSnapshot(storage, sessionDraftKey(s1)).text,
    queue: readMachineItem(storage, machine, "queue.claude.s-1"),
    dismissed: readMachineItem(storage, machine, rotationDismissName("claude", "s-1")),
    lastDir: readLastFilesDir(storage, machine),
    collapsed: readMachineItem(storage, machine, "sessions.collapsedDirs"),
    enter: readMachineItem(storage, machine, "composer.enterToSend"),
    model: readMachineItem(storage, machine, "composer.model.claude"),
  };
}

/** droppen.app with `machines` open, the first one home, for the length of a test. */
function hubPage(t: TestContext, ...machines: string[]): void {
  for (const machine of machines) openMachine(machine, directTransport);
  openHubMachine(machines[0]!, directTransport);
  setHome(machines[0]!);
  t.after(() => {
    setShell("local", LOCAL);
    for (const machine of machines) closeMachine(machine);
  });
}

test("the local machine's keys are today's keys", () => {
  assert.equal(machineStorageKey(LOCAL, "draft.claude.s-1"), "rh.draft.claude.s-1");
  assert.equal(sessionDraftKey({ machine: LOCAL, source: "claude", id: "s-1" }), "rh.draft.claude.s-1");
  assert.equal(machineStorageKey(LOCAL, LAST_DIR_NAME), "rh.files.lastDir");
  assert.equal(machineCacheKey(LOCAL, "sessions"), "sessions");
  assert.equal(machineCacheKey(LOCAL, "feed:claude/s-1"), "feed:claude/s-1");
  // Any other machine's are its own, whatever its id is made of.
  assert.equal(machineStorageKey("m-a", "draft.claude.s-1"), "rh.m/m-a/draft.claude.s-1");
  assert.equal(machineStorageKey("m/a.b", "files.lastDir"), "rh.m/m%2Fa.b/files.lastDir");
  assert.equal(machineCacheKey("m-a", "sessions"), "m/m-a/sessions");
});

test("local page: reading and writing through every helper leaves today's storage byte for byte as it was", () => {
  const storage = new MemoryStorage(TODAY);
  assert.deepEqual(readEverything(storage, LOCAL), {
    draft: "half a thought",
    queue: MACHINE["rh.queue.claude.s-1"],
    dismissed: "2026-10-16T10:00:00.000Z",
    lastDir: "/Users/me/Projects",
    collapsed: '["owned:/Users/me/Projects/app"]',
    enter: "modifier",
    model: "opus",
  });
  assert.deepEqual(storage.snapshot(), new MemoryStorage(TODAY).snapshot(), "nothing moved, nothing added");

  // Writes land on the very keys an older build reads.
  writeLastFilesDir(storage, LOCAL, "/Users/me/Elsewhere");
  writeMachineItem(storage, LOCAL, "sessions.collapsedDirs", "[]");
  assert.equal(storage.getItem("rh.files.lastDir"), "/Users/me/Elsewhere");
  assert.equal(storage.getItem("rh.sessions.collapsedDirs"), "[]");
  assert.deepEqual(
    [...storage.values.keys()].filter((k) => k.startsWith("rh.m/")),
    [],
    "no machine-named key on the local page",
  );
});

test("storage that throws is left alone, and nothing here throws", (t) => {
  hubPage(t, "m-a");
  const blocked = {
    getItem: () => {
      throw new Error("blocked");
    },
    setItem: () => {
      throw new Error("blocked");
    },
    removeItem: () => {
      throw new Error("blocked");
    },
  };
  assert.equal(readLastFilesDir(blocked, "m-a"), null);
});

test("a pending chat message is its machine's, in sessionStorage too", (t) => {
  const original = Object.getOwnPropertyDescriptor(globalThis, "sessionStorage");
  const storage = new MemoryStorage({ "rh.chat.pending.c-1": "from before" });
  Object.defineProperty(globalThis, "sessionStorage", { configurable: true, value: storage });
  t.after(() => {
    if (original) Object.defineProperty(globalThis, "sessionStorage", original);
    else Reflect.deleteProperty(globalThis, "sessionStorage");
  });
  assert.equal(takePendingMessage(LOCAL, "c-1"), "from before", "the local page reads today's key");
  stashPendingMessage("m-a", "c-1", "elsewhere");
  assert.deepEqual(storage.snapshot(), { "rh.m/m-a/chat.pending.c-1": "elsewhere" });
  assert.equal(takePendingMessage(LOCAL, "c-1"), null);
});
