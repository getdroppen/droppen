import type { components } from "@/api/hub-schema";

/*
 * The hub's join codes (docs/hub-api/http.md "Join codes"), as the preview's
 * mock hub and the unit tests' fake one answer them: what each hub keeps of
 * devices, sessions and the chain is its own ({@link JoinCodesHub}); the
 * codes, the refusals and their order are here, once.
 */

type Schemas = components["schemas"];
type Answer = { status: number; body?: unknown };

/** A caller, by its session. */
export type JoinCaller = { kind: "login"; token: string } | { kind: "device"; device: string; token: string };

export interface JoinCodesHub {
  now(): number;
  account(): { id: string; email: string; verified: boolean };
  /** Whether `device` manages the account. */
  full(device: string): boolean;
  inChain(device: string): boolean;
  /** Whether `device` is in the account now, where that differs: one that waits out the recovery words' day is in the chain, and not let in yet. */
  current?(device: string): boolean;
  /** `null`: `device` signed in just now, or proves with `body` that it is the person; else why not. */
  proves(device: string, body: Schemas["NewJoinCode"]): "reauth_required" | "reauth_failed" | null;
  /** A login session, as a password gives. */
  login(): { token: string; expiresMs: number };
  /** End a login session. */
  endLogin(token: string): void;
  /** A device that never joined the chain is let go: its sessions and pairings go, and renewing answers `device_removed`. */
  revoke(device: string): void;
}

export interface JoinCodeRow {
  id: string;
  token: string;
  issuer: string;
  /** Until when it may be redeemed; once redeemed, until when its session registers. */
  expiresMs: number;
  state: "waiting" | "redeemed" | "registered" | "rejected" | "void";
  login: string | null;
  device: string | null;
}

export const JOIN_CODE_TTL_MS = 5 * 60_000;

const refuse = (status: number, error: string, more: Partial<Schemas["ApiErrorBody"]> = {}): Answer => ({ status, body: { error, message: `preview: ${error}`, ...more } });

export class FakeJoinCodes {
  /** The hub's switch; `absent`: a hub from before them. */
  mode: "on" | "off" | "absent" = "on";
  /** Codes made, the newest last. */
  readonly codes: JoinCodeRow[] = [];
  /** Requests to these routes, in order: `METHOD /path`, and the body's token if any. */
  readonly calls: { request: string; token: string | null }[] = [];
  /** The next request to a route (`METHOD /path-pattern`) is answered this instead (tests): refused, or `lost` — done, the answer never arrives. */
  readonly next = new Map<string, Answer | "lost" | "offline">();
  /** The preview's: a code takes a proof that it is still the person. */
  askProof = false;
  /** E-mail shown for a code (tests: a hub that lies). */
  email: string | null = null;
  private seq = 0;

  constructor(private readonly hub: JoinCodesHub) {}

  /** The newest code. */
  get last(): JoinCodeRow | undefined {
    return this.codes.at(-1);
  }

  /** The answer to a request to one of the five routes, or `null`: another's. */
  handle(method: string, path: string, body: unknown, caller: JoinCaller | null): Answer | null {
    const at = /^\/v1\/join-codes(?:\/([^/]+))?$/.exec(path);
    if (!at) return null;
    const what = at[1];
    const route = what === undefined ? "/v1/join-codes" : what === "look" || what === "redeem" ? path : "/v1/join-codes/{id}";
    this.calls.push({ request: `${method} ${route}`, token: (body as { token?: string } | null)?.token ?? null });
    if (this.mode === "absent") return refuse(404, "not_found");
    const planned = this.next.get(`${method} ${route}`);
    this.next.delete(`${method} ${route}`);
    if (planned === "offline") throw new TypeError("Failed to fetch");
    if (planned && planned !== "lost") return planned;
    const answer = this.answer(method, what, body, caller);
    if (planned === "lost") throw new TypeError("Failed to fetch");
    return answer;
  }

  private answer(method: string, what: string | undefined, body: unknown, caller: JoinCaller | null): Answer {
    if (method === "POST" && (what === "look" || what === "redeem")) return this.used(what, body as Schemas["JoinToken"]);
    if (!caller) return refuse(401, "unauthorized");
    if (caller.kind !== "device") return refuse(401, "device_session_required");
    if (this.mode === "off") return refuse(403, "join_codes_off");
    if (what === undefined) return method === "POST" ? this.make(caller.device, body as Schemas["NewJoinCode"]) : refuse(405, "method_not_allowed");
    const code = this.codes.find((c) => c.id === what && c.issuer === caller.device);
    if (method === "GET") {
      if (!code) return refuse(404, "not_found");
      const state = this.stateOf(code);
      const status: Schemas["JoinCodeStatus"] = {
        id: code.id,
        state,
        ...(code.device === null ? {} : { device: code.device }),
        ...(state === "waiting" ? { expires_in_ms: code.expiresMs - this.hub.now() } : {}),
      };
      return { status: 200, body: status };
    }
    if (method !== "DELETE") return refuse(405, "method_not_allowed");
    if (!this.hub.full(caller.device)) return refuse(403, "not_a_full_device");
    if (!code) return refuse(404, "not_found");
    if (code.device !== null && this.hub.inChain(code.device)) return refuse(409, "in_chain");
    // One that ran out ends as rejected too; one ended already stays as it ended.
    if (code.state !== "rejected" && code.state !== "void") this.end(code, "rejected");
    return { status: 204 };
  }

  private make(device: string, body: Schemas["NewJoinCode"]): Answer {
    if (!this.hub.full(device)) return refuse(403, "not_a_full_device");
    if (!this.hub.account().verified) return refuse(403, "email_unverified");
    if (!/^[0-9a-f]{32}$/.test(body.token)) return refuse(400, "bad_request");
    const unproved = this.hub.proves(device, body);
    if (unproved) return refuse(403, unproved);
    if (this.codes.some((c) => c.token === body.token)) return refuse(409, "exists");
    this.voidAll();
    const code: JoinCodeRow = { id: `jc-${++this.seq}`, token: body.token, issuer: device, expiresMs: this.hub.now() + JOIN_CODE_TTL_MS, state: "waiting", login: null, device: null };
    this.codes.push(code);
    const made: Schemas["JoinCodeMade"] = { id: code.id, expires_in_ms: JOIN_CODE_TTL_MS };
    return { status: 200, body: made };
  }

  private used(what: "look" | "redeem", body: Schemas["JoinToken"]): Answer {
    if (this.mode === "off") return refuse(403, "join_codes_off");
    if (!/^[0-9a-f]{32}$/.test(body.token)) return refuse(400, "bad_request");
    const code = this.codes.find((c) => c.token === body.token && this.stateOf(c) === "waiting" && this.hub.full(c.issuer));
    if (!code) return refuse(404, "join_code_invalid");
    const account = this.hub.account();
    if (what === "look") {
      const of: Schemas["JoinCodeOf"] = { email: this.email ?? account.email, expires_in_ms: code.expiresMs - this.hub.now() };
      return { status: 200, body: of };
    }
    const { token, expiresMs } = this.hub.login();
    Object.assign(code, { state: "redeemed", login: token, expiresMs });
    const signedIn: Schemas["SignedIn"] = { account: account.id, token, expires_ms: expiresMs, email_verified: account.verified, verification: "required", known_client: null };
    return { status: 200, body: signedIn };
  }

  private stateOf(code: JoinCodeRow): JoinCodeRow["state"] | "expired" {
    return (code.state === "waiting" || code.state === "redeemed") && code.expiresMs <= this.hub.now() ? "expired" : code.state;
  }

  /** Before `POST /v1/devices` with `token`: a code's session registers one device. */
  registering(token: string): Answer | null {
    const code = this.codes.find((c) => c.login === token);
    if (!code) return null;
    if (this.mode === "off") return refuse(403, "join_codes_off");
    if (code.device !== null) return refuse(409, "join_code_used");
    return null;
  }

  /** After it: `device` is the code's. */
  registered(token: string, device: string): void {
    const code = this.codes.find((c) => c.login === token);
    if (code) Object.assign(code, { state: "registered", device });
  }

  /** `next`, the hub's answer to anything else, with these routes and what they change of it (`device`: whose session `req` carries; the preview's hub). */
  async around(req: Request, device: string, next: () => Promise<Response>): Promise<Response> {
    const { pathname } = new URL(req.url);
    const respond = (a: Answer) => new Response(a.body === undefined ? null : JSON.stringify(a.body), { status: a.status, headers: { "content-type": "application/json" } });
    const token = /^Bearer (.+)$/i.exec(req.headers.get("authorization") ?? "")?.[1] ?? null;
    const login = this.codes.some((c) => c.login === token);
    if (pathname.startsWith("/v1/join-codes")) {
      const body: unknown = req.method === "POST" ? await req.json() : null;
      const answer = this.handle(req.method, pathname, body, token === null ? null : login ? { kind: "login", token } : { kind: "device", device, token });
      if (answer) return respond(answer);
    }
    const shut = token !== null && !login ? this.shut(device) : null;
    if (shut && pathname !== "/v1/logout") return respond(shut);
    const registers = req.method === "POST" && pathname === "/v1/devices" && token !== null;
    const refused = registers ? this.registering(token) : null;
    if (refused) return respond(refused);
    const res = await next();
    if (registers && res.ok) this.registered(token, ((await res.clone().json()) as { device: string }).device);
    return res;
  }

  /** While codes are off, a device that came of one and is not in the account is refused everything. */
  shut(device: string): Answer | null {
    return this.mode === "off" && !(this.hub.current?.(device) ?? this.hub.inChain(device)) && this.codes.some((c) => c.device === device) ? refuse(403, "join_codes_off") : null;
  }

  /** Another code was made, or how the account signs in changed. */
  voidAll(): void {
    for (const code of this.codes) if ((code.state === "waiting" || code.state === "redeemed" || code.state === "registered") && !(code.device !== null && this.hub.inChain(code.device))) this.end(code, "void");
  }

  /** The newest code runs out, unused. */
  expire(): void {
    if (this.last) this.last.expiresMs = this.hub.now() - 1;
  }

  private end(code: JoinCodeRow, state: "rejected" | "void"): void {
    code.state = state;
    if (code.login !== null) this.hub.endLogin(code.login);
    if (code.device !== null) this.hub.revoke(code.device);
  }
}
