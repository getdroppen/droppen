// Another page of the browser signs in while a join is under way
// (`JoinPhone`): what it signed in to stays, whole, and the join stops with
// what its code gave it handed back.
import assert from "node:assert/strict";
import { afterEach, test } from "node:test";
import { MemoryKeyStore } from "../src/lib/e2e/index.js";
import { CloudAccount, endLife, LIFE } from "../src/lib/hub/account.js";
import { startLife } from "../src/lib/hub/account/life.js";
import { loadSession, saveSession } from "../src/lib/hub/api.js";
import { type JoinPhone, type OpenForJoin, whoIsHere } from "../src/lib/hub/join-phone.js";
import { browserOf, browserStorage, HUB_ORIGIN, pairBrowser } from "./fake-keys-hub.js";
import { JoinHub, reaches, scan } from "./fake-join-codes.js";

// Tabs tell each other over channels that go with the page: here they would keep the process waiting.
const Channel = globalThis.BroadcastChannel;
globalThis.BroadcastChannel = class extends Channel {
  constructor(name: string) {
    super(name);
    (this as unknown as { unref(): void }).unref();
  }
};

const running: (() => void)[] = [];
const before = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
afterEach(() => {
  for (const stop of running.splice(0)) stop();
  if (before) Object.defineProperty(globalThis, "localStorage", before);
  else delete (globalThis as { localStorage?: unknown }).localStorage;
});

/** The phones a join may start on. */
const PHONES: Record<string, (hub: JoinHub, computer: CloudAccount) => Promise<MemoryKeyStore>> = {
  "a new phone": async () => new MemoryKeyStore(),
  "one signed out, its old device noted": async (hub, computer) => {
    const store = new MemoryKeyStore();
    await (await pairBrowser(hub, computer, { store })).life.end();
    return store;
  },
  "one waiting to be added": async (hub) => {
    const store = new MemoryKeyStore();
    const waiting = await hub.device("tok", store);
    waiting.stopSession();
    saveSession(waiting.session, browserStorage(store));
    return store;
  },
};

/** A code shown, and the phone's page open on it, in the browser of `store`; and that browser signed in from another tab, as `signIn` is called. */
async function asked(made: (typeof PHONES)[string]) {
  const hub = new JoinHub();
  const computer = await hub.computer();
  const offer = hub.offer(computer);
  await offer.start();
  const store = await made(hub, computer);
  const storage = browserStorage(store);
  // The page's own: what a sign-in in another tab tells this one goes with it (`defaultLifeHints`).
  Object.defineProperty(globalThis, "localStorage", { configurable: true, value: storage });
  const phone = hub.phone(scan(offer), store);
  running.push(() => offer.close(), () => phone.stop());
  await phone.look();
  assert.equal(phone.state.kind, "ask");
  const signIn = async (at: JoinHub) => {
    const account = await at.device("tok", store);
    account.stopSession();
    saveSession(account.session, storage);
    return account.session;
  };
  return { hub, offer, store, storage, phone, signIn };
}

/** What says who the browser is signed in as, and which device it is where: not its keys, its own whoever is signed in, nor what it verified of a chain, which holds for good. */
async function held(store: MemoryKeyStore) {
  const notes = [...browserStorage(store).values].filter(([key]) => !/^rh\.hub\.(genesis|seen)\./.test(key));
  return { notes: Object.fromEntries(notes.sort()), life: await store.get(LIFE) };
}

type Held = Awaited<ReturnType<typeof held>>;
/** What of it is `account`'s, and what is not. */
const notesOf = (from: Held, account: string, of = true) => Object.fromEntries(Object.entries(from.notes).filter(([key]) => key.includes(account) === of));

/** An account with nothing to do with the code's. */
const another = () => Object.assign(new JoinHub(), { account: "a-other" });

/** When the other tab signs in: `go` lets the join run up to there, and `signIn` happen. The last two, once the join wrote its own sign-in. */
const MOMENTS: Record<string, { registers: boolean; spent: boolean; go: (hub: JoinHub, phone: JoinPhone, signIn: () => Promise<unknown>, store: MemoryKeyStore) => Promise<void> }> = {
  "the question still up": {
    registers: false,
    spent: false,
    go: async (_hub, phone, signIn) => {
      await signIn();
      await phone.join();
    },
  },
  "offline as the code was to be used, then tried again": {
    registers: false,
    spent: false,
    go: async (hub, phone, signIn) => {
      hub.gate = async (request) => {
        if (request === "POST /v1/join-codes/redeem") throw new TypeError("Failed to fetch");
      };
      await phone.join();
      hub.gate = null;
      await signIn();
      await phone.again();
    },
  },
  "as the code is used": {
    registers: false,
    spent: true,
    go: async (hub, phone, signIn) => {
      hub.gate = async (request) => void (request === "POST /v1/join-codes/redeem" && (await signIn()));
      await phone.join();
    },
  },
  "offline once the code was used, then tried again": {
    registers: false,
    spent: true,
    go: async (hub, phone, signIn) => {
      hub.gate = async (request) => {
        if (request === "POST /v1/devices") throw new TypeError("Failed to fetch");
      };
      await phone.join();
      hub.gate = null;
      await signIn();
      await phone.again();
    },
  },
  "as the phone registers": {
    registers: true,
    spent: true,
    go: async (hub, phone, signIn) => {
      hub.gate = async (request) => void (request === "POST /v1/devices" && ((hub.gate = null), await signIn()));
      await phone.join();
    },
  },
  "as the join was about to write its own": {
    registers: true,
    spent: true,
    go: async (hub, phone, signIn, store) => {
      const { update } = store;
      store.update = async (read, change) => {
        if (hub.joins.last!.device && read.names?.includes(LIFE)) {
          store.update = update;
          await signIn();
        }
        return update.call(store, read, change);
      };
      await phone.join();
    },
  },
  "as it asks for its session": {
    registers: true,
    spent: true,
    go: async (hub, phone, signIn) => {
      hub.gate = async (request) => void (request === "POST /v1/session" && ((hub.gate = null), await signIn()));
      await phone.join();
    },
  },
  "as it reads the chain": {
    registers: true,
    spent: true,
    go: async (hub, phone, signIn) => {
      hub.gate = async (request) => void (request === "GET /v1/chain" && ((hub.gate = null), await signIn()));
      await phone.join();
    },
  },
};

test("another tab signs in before the join is through, to another account or this one: that sign-in stays, whole, and what the code gave is handed back", async () => {
  for (const [who, made] of Object.entries(PHONES)) {
    for (const [when, { registers, spent, go }] of Object.entries(MOMENTS)) {
      for (const same of [false, true]) {
        const what = `${who}: ${when}, ${same ? "this account" : "another"}`;
        const { hub, store, phone, signIn } = await asked(made);
        const old = await held(store);
        const other = same ? hub : another();
        const mine = hub.registrations.length;
        let registered = 0;
        let theirs: Held | null = null;
        await go(hub, phone, async () => {
          const had = other.registrations.length;
          await signIn(other);
          registered = same ? other.registrations.length - had : 0;
          theirs = await held(store);
        }, store);
        const end = await reaches(phone, "stopped", 2_000).catch((e: Error) => assert.fail(`${what}: ${e.message}`));
        assert.equal(end.why, "elsewhere", `${what}: ${String(end.error)}`);
        // The join hears of the sign-in as its record is made, and may have ended before that one is through.
        for (const until = Date.now() + 2_000; theirs === null && Date.now() < until; ) await new Promise((r) => setTimeout(r, 2));
        await new Promise((settled) => setTimeout(settled, 5));
        const now = await held(store);
        assert.deepEqual(now.life, theirs!.life, what);
        if (same) assert.deepEqual({ ...now.notes, ...theirs!.notes }, now.notes, what);
        // Theirs to the letter; and of the code's account what was noted before.
        else assert.deepEqual(now.notes, { ...notesOf(theirs!, hub.account, false), ...notesOf(old, hub.account) }, what);
        assert.ok(other.sessions.has(loadSession(browserStorage(store))!.token), `${what}: signed in still`);
        assert.equal(hub.registrations.length - mine - registered, registers ? 1 : 0, what);
        assert.equal(phone.spent, spent, what);
        const { login } = hub.joins.last!;
        assert.equal(login !== null, spent, what);
        if (login) assert.ok(!hub.sessions.has(login), `${what}: the code's own sign-in is over`);
      }
    }
  }
});

test("signed in and out again in another tab, just as Join is tapped: nothing is used, and the page asks again", async () => {
  const { hub, store, storage, phone, signIn } = await asked(PHONES["a new phone"]!);
  await signIn(another());
  const { get } = store;
  store.get = async (name) => {
    const value = await get.call(store, name);
    if (name === LIFE) {
      store.get = get;
      await endLife(store, "any", storage);
      storage.removeItem("rh.hub.session");
    }
    return value as never;
  };
  await phone.join();
  assert.equal(phone.state.kind === "stopped" && phone.state.why, "elsewhere");
  assert.equal(phone.spent, false);
  assert.equal(hub.joins.last!.login, null);
});

test("…or once the check code is up: the join ends as that, no keys are taken, and only what the join wrote goes", async () => {
  for (const [who, made] of Object.entries(PHONES)) {
    for (const same of [false, true]) {
      const what = `${who}: ${same ? "the same account" : "another account"}`;
      const { hub, offer, store, storage, phone, signIn } = await asked(made);
      const old = await held(store);
      await phone.join();
      await reaches(offer, "confirm");
      const other = same ? hub : another();
      const session = await signIn(other);
      const theirs = await held(store);
      await offer.add().catch(() => undefined);
      const end = await reaches(phone, "stopped");
      assert.equal(end.why, "elsewhere", `${what}: ${String(end.error)}`);
      await new Promise((settled) => setTimeout(settled, 30));
      const now = await held(store);
      assert.deepEqual(now.life, theirs.life, what);
      assert.deepEqual(loadSession(storage), session, what);
      assert.ok(other.sessions.has(session.token), what);
      // Of the code's account it notes what it did before — or all they did, if that is where they signed in.
      if (same) assert.deepEqual({ ...now.notes, ...theirs.notes }, now.notes, what);
      else assert.deepEqual(notesOf(now, hub.account), notesOf(old, hub.account), what);
    }
  }
});

test("a sign-in to this account elsewhere that has no session yet: as the join says so, the session it kept itself is gone", async () => {
  for (const [who, made] of Object.entries(PHONES)) {
    const { hub, offer, store, storage, phone } = await asked(made);
    await phone.join();
    await reaches(offer, "confirm");
    assert.equal(loadSession(storage)!.device, hub.joins.last!.device, who);
    let kept: unknown = "not said";
    phone.onState((s) => {
      if (s.kind === "stopped") kept = loadSession(storage);
    });
    const life = await startLife(store, hub.account, storage);
    assert.equal((await reaches(phone, "stopped")).why, "elsewhere", who);
    assert.equal(kept, null, who);
    assert.equal(((await store.get(LIFE)) as { id: string }).id, life, `${who}: theirs goes on`);
  }
});

test("the page is gone just after the join made its sign-in, its device not noted yet: a phone that was waiting to be added waits on", async () => {
  const { hub, store, storage, phone } = await asked(PHONES["one waiting to be added"]!);
  const waited = loadSession(storage)!;
  const { update } = store;
  let made = () => undefined as void;
  const gone = new Promise<void>((resolve) => (made = resolve));
  store.update = async (read, change) => {
    const done = await update.call(store, read, change);
    if (!hub.joins.last!.device || !read.names?.includes(LIFE)) return done;
    made();
    return new Promise<never>(() => undefined);
  };
  void phone.join();
  await gone;
  store.update = update;
  const here = await whoIsHere({ api: hub.api(), store, code: { accountFingerprint: new Uint8Array(16), secret: new Uint8Array(16) }, open: (session) => CloudAccount.open(hub.api(), session, store, { origin: HUB_ORIGIN, ...browserOf(store) }), wipe: async () => assert.fail("nothing to wipe"), storage });
  assert.equal(here.kind, "other", "signed in as before (to an account the code of this test does not name)");
  if (here.kind === "other") {
    assert.equal(here.account.deviceId, waited.device);
    here.account.stopSession();
  }
});

test("what the join took the place of, and its own earlier try, are nobody else's: offline halfway, it goes on", async () => {
  for (const [who, made] of Object.entries(PHONES)) {
    const { hub, offer, phone } = await asked(made);
    for (const at of ["POST /v1/devices", "GET /v1/chain"]) {
      hub.gate = async (request) => {
        if (request === at) throw new TypeError("Failed to fetch");
      };
      await (phone.state.kind === "ask" ? phone.join() : phone.again());
      assert.deepEqual(phone.state, { kind: "joining", trouble: { cause: "offline" } }, `${who}: ${at}`);
    }
    hub.gate = null;
    await phone.again();
    await reaches(offer, "confirm");
  }
});

test("another tab signs in while the page asks who is signed in here: asked again, about that one", async () => {
  const { hub, store, phone, signIn } = await asked(PHONES["one waiting to be added"]!);
  phone.stop();
  const other = another();
  const open: OpenForJoin = async (session) => {
    const at = session.account === hub.account ? hub : other;
    const account = await CloudAccount.open(at.api(), session, store, { origin: HUB_ORIGIN, ...browserOf(store) });
    if (at === hub) await signIn(other);
    return account;
  };
  const here = await whoIsHere({ api: hub.api(), store, code: { accountFingerprint: new Uint8Array(16), secret: new Uint8Array(16) }, open, wipe: async () => assert.fail("nothing to wipe"), storage: browserStorage(store) });
  assert.equal(here.kind, "other");
  if (here.kind === "other") {
    assert.equal(here.account.account, "a-other");
    here.account.stopSession();
  }
});
