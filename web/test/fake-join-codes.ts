// Join codes on the tests' fake hub (`fake-keys-hub.ts`): the routes and
// their refusals are the preview's (`fixtures/join-codes.ts`), over this
// hub's devices, sessions and chain. With it, a device of the account that
// shows a code (`JoinOffer`) and a phone that opens it (`JoinPhone`).
import { FakeJoinCodes, type JoinCaller } from "../fixtures/join-codes.js";
import { type KeyStore, MemoryKeyStore, type JoinCode, parseJoinCode } from "../src/lib/e2e/index.js";
import { CloudAccount } from "../src/lib/hub/account.js";
import { saveSession } from "../src/lib/hub/api.js";
import { JoinOffer, type JoinOfferDeps, type JoinOfferState } from "../src/lib/hub/join-offer.js";
import { JoinPhone, type JoinPhoneDeps, type JoinPhoneState } from "../src/lib/hub/join-phone.js";
import { browserOf, browserStorage, FakeKeysHub, HUB_ORIGIN } from "./fake-keys-hub.js";

export class JoinHub extends FakeKeysHub {
  /** Whether making a code needs a proof first, and the password that is one. */
  askProof = false;
  password = "a password";
  /** Every request, as sent: the address, the headers and the body (what a secret must not be in). */
  readonly sent: string[] = [];
  readonly joins: FakeJoinCodes;
  /** The control messages' listeners (`HubLink.onControl`), one list for the account. */
  private readonly control = new Set<(message: Record<string, unknown>) => void>();
  /** Whether `device_registered` is pushed. */
  pushes = true;

  constructor() {
    super();
    const base = this.fetch;
    this.joins = new FakeJoinCodes({
      now: () => this.now(),
      account: () => ({ id: this.account, email: "someone@example.test", verified: true }),
      full: (device) => this.state?.admin(device) !== undefined,
      inChain: (device) => this.state?.deviceRecord(device) !== undefined,
      current: (device) => this.state?.device(device) !== undefined,
      proves: (_device, body) => {
        if (!this.askProof) return null;
        if (body.current_password == null && body.passkey == null) return "reauth_required";
        if (body.current_password != null && body.current_password !== this.password) return "reauth_failed";
        this.askProof = false;
        return null;
      },
      login: () => {
        const token = `join-${this.joins.codes.length}`;
        const expiresMs = this.now() + 15 * 60_000;
        this.sessions.set(token, { kind: "login", expiresMs });
        return { token, expiresMs };
      },
      endLogin: (token) => void this.sessions.delete(token),
      revoke: (device) => {
        this.claimRemoved.add(device);
        for (const [token, who] of this.sessions) if (who.kind === "device" && who.device === device) this.sessions.delete(token);
        for (const [id, pairing] of this.pairings) if (pairing.device === device) this.pairings.delete(id);
      },
    });
    this.fetch = async (input, init) => {
      const url = new URL(input, "https://hub.test");
      const method = init?.method ?? "GET";
      const headers = new Headers(init?.headers);
      this.sent.push(`${method} ${input} ${JSON.stringify([...headers])} ${typeof init?.body === "string" ? init.body : ""}`);
      const token = headers.get("authorization")?.replace(/^Bearer /, "") ?? "";
      const who = this.sessions.get(token);
      const caller: JoinCaller | null = !who || who.expiresMs <= this.now() ? null : who.kind === "login" ? { kind: "login", token } : { kind: "device", device: who.device, token };
      const body: unknown = typeof init?.body === "string" && init.body ? JSON.parse(init.body) : null;
      if (url.pathname.startsWith("/v1/join-codes")) await this.gate?.(`${method} ${url.pathname}`, body);
      const answer = this.joins.handle(method, url.pathname, body, caller);
      const json = (a: { status: number; body?: unknown }) => new Response(a.body === undefined ? null : JSON.stringify(a.body), { status: a.status, headers: { "content-type": "application/json" } });
      if (answer) return json(answer);
      // Of the device's own requests, and of a session asked for with its keys: the hub knows it by its id either way.
      const asks = caller?.kind === "device" ? caller.device : url.pathname === "/v1/session" ? (body as { device: string }).device : null;
      const shut = asks !== null && url.pathname !== "/v1/logout" ? this.joins.shut(asks) : null;
      if (shut) return json(shut);
      if (method !== "POST" || url.pathname !== "/v1/devices") return base(input, init);
      const refused = caller ? this.joins.registering(token) : null;
      if (refused) return json(refused);
      const had = this.registrations.length;
      const res = await base(input, init);
      const device = this.registrations[had];
      if (device !== undefined) {
        this.joins.registered(token, device);
        if (this.pushes) this.push({ t: "device_registered", device, created_ms: this.now() });
      }
      return res;
    };
  }

  readonly link = {
    onControl: (fn: (message: Record<string, unknown>) => void) => {
      this.control.add(fn);
      return () => void this.control.delete(fn);
    },
  };

  push(message: Record<string, unknown>): void {
    for (const fn of [...this.control]) fn(message);
  }

  /** The account, on the computer that made it. */
  async computer(): Promise<CloudAccount> {
    const account = await this.device();
    await account.createGenesis(false);
    return account;
  }

  /** `account`'s screen that shows a code, at the tests' pace. */
  offer(account: CloudAccount, deps: Partial<JoinOfferDeps> = {}): JoinOffer {
    return new JoinOffer({ account, link: this.link, pollMs: 5, slowMs: 50, goneMs: 300, ...deps });
  }

  /** The phone (the browser of `store`) that opened `code`'s link. */
  phone(code: JoinCode, store: KeyStore = new MemoryKeyStore(), deps: Partial<JoinPhoneDeps> = {}): JoinPhone {
    const api = this.api();
    return new JoinPhone({
      api,
      code,
      store,
      open: (session, opts) => CloudAccount.open(api, session, store, { origin: HUB_ORIGIN, onSession: (s) => saveSession(s, browserStorage(store)), ...browserOf(store), ...opts }),
      storage: browserStorage(store),
      pollMs: 5,
      ...deps,
    });
  }
}

/** The code in the link `offer` shows. */
export function scan(offer: JoinOffer): JoinCode {
  if (offer.state.kind !== "waiting") throw new Error(`no code is shown: ${offer.state.kind}`);
  const code = parseJoinCode(new URL(offer.state.link).hash);
  if (!code) throw new Error("the link carries no code");
  return code;
}

type States = JoinOfferState | JoinPhoneState;

/** `end`'s state once it is `kind` (or one of them), within `ms`. */
export async function reaches<S extends States, K extends S["kind"]>(end: { state: S; onState(fn: (s: S) => void): () => void }, kind: K | readonly K[], ms = 5_000): Promise<Extract<S, { kind: K }>> {
  const kinds: readonly string[] = typeof kind === "string" ? [kind] : (kind as readonly string[]);
  if (kinds.includes(end.state.kind)) return end.state as Extract<S, { kind: K }>;
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      off();
      reject(new Error(`waited ${ms} ms for ${kinds.join(" or ")}; it is ${JSON.stringify(end.state, (_k, v: unknown) => (v instanceof Error ? `${v.name}: ${v.message}` : v))}`));
    }, ms);
    const off = end.onState((s) => {
      if (!kinds.includes(s.kind)) return;
      clearTimeout(timer);
      off();
      resolve(s as Extract<S, { kind: K }>);
    });
  });
}
