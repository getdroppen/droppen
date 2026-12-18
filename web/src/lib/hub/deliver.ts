/*
 * Handing a machine its key (architecture doc §5 "钥匙投递", §6 step 3).
 *
 * Inside the end-to-end channel first: `POST /rh/machine-key {epoch, key,
 * reencrypt}` on an `rpc` pipe to the agent's own routes, from this (full)
 * device — the agent answers 200 `{mkEpoch, changed}`, 409 for an older epoch
 * or a different key for one it holds, 403 unless the channel's device is a
 * current full device. Only when the machine is not online within a few
 * seconds (or the channel cannot be opened) does the key go to the mailbox,
 * sealed from this device's static key to the agent's (purpose 2), which the
 * agent takes when it next connects. Either way the agent accepts it only from
 * a current full device of its own verified chain.
 */
import { type Bytes, equal, fromHex, hex, machineKeyCommit, type NoiseKeyPair, sealTo } from "@/lib/e2e";
import { safeLocalStorage as storage } from "@/lib/storage";
import { defaultLocks } from "./account-storage";
import { type PipeOpener, tunnelTransport } from "@/lib/transport/tunnel";
import type { CloudAccount } from "./account";
import { type HubApi, MAIL_MACHINE_KEY } from "./api";
import type { HubLink } from "./link";
import { ChannelIsolated, MachineChannel } from "./machine";
import type { RelayPool } from "./relays";

/** How long to wait for a machine to come online before using the mailbox. */
export const ONLINE_WAIT_MS = 10_000;
/**
 * How long to keep trying a channel the agent refuses as stale: right after
 * a chain change (a removal) it opens none until another full device has
 * attested the new head, which they do within seconds of seeing it.
 */
export const STALE_GRACE_MS = 15_000;
/** How long one in-channel delivery may take, the stale grace and handshakes included. */
export const CHANNEL_TIMEOUT_MS = 40_000;

/**
 * Why a key could not go in the channel: the machine is `offline` (the hub
 * says so); the agent would not open a channel yet because no other device
 * has `unconfirmed` the chain's new head; or the channel `failed` otherwise.
 */
export class ChannelUnavailable extends Error {
  constructor(
    readonly reason: "offline" | "unconfirmed" | "failed",
    message: string,
  ) {
    super(message);
    this.name = "ChannelUnavailable";
  }
}

export interface MachineKeyCourier {
  /** `true` once `machine` is online (now, or within `timeoutMs`), else `false`. */
  waitOnline(machine: string, timeoutMs: number): Promise<boolean>;
  /** `POST /rh/machine-key` over the channel to `machine`: the agent's status and JSON answer. */
  postInChannel(machine: string, body: { epoch: number; key: string; reencrypt: boolean }): Promise<{ status: number; body: unknown }>;
  /** The sealed mailbox fallback. */
  mail(machine: string, epoch: number, mk: Uint8Array): Promise<void>;
}

/**
 * `POST /rh/rotate`'s body (docs/host-identity-rotation.md §3.2; the agent's
 * routes are camelCase, binary as hex): the request's 16-byte nonce, the
 * admin's ephemeral X25519 key the answer's MAC is made under, the chain view
 * the proof is about, and how the renewal is confirmed.
 */
export interface RotateRequest {
  nonce: string;
  eph: string;
  chainSeq: number;
  chainHead: string;
  assurance: 0 | 1;
}

/** A {@link MachineKeyCourier} that also asks a host to renew its identity key, and vouches for the chain head (`ATTEST`). */
export interface RenewalCourier extends MachineKeyCourier {
  /** `POST /rh/rotate` over the channel to `machine` (never by mailbox): its status and JSON answer. `ChannelUnavailable` when it cannot be reached. */
  rotate(machine: string, body: RotateRequest): Promise<{ status: number; body: unknown }>;
  /**
   * Vouch for the head this device sees now (an agent's admin routes want a
   * recent word on it — another admin device's, unless this one is the sole
   * admin). Rejects when the word did not go out.
   */
  attest(): Promise<void>;
}

export type DeliveryResult =
  | { via: "channel"; changed: boolean }
  /** `pending`: a re-encryption was asked for and is noted, to be asked again in the channel (`flushPendingReencrypts`). */
  | { via: "mailbox"; reason: "offline" | "unconfirmed" | "failed"; pending?: boolean }
  /** `code`: the agent's reason (`limited_device`: this device does not manage the account). */
  | { via: "refused"; status: number; message: string; code?: string };

function withTimeout<T>(work: Promise<T>, ms: number): Promise<T> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("timed out")), ms);
    work.then(
      (v) => {
        clearTimeout(timer);
        resolve(v);
      },
      (e) => {
        clearTimeout(timer);
        reject(e);
      },
    );
  });
}

/**
 * Deliver `mk` (`MK` epoch `epoch` of `machine`): in the channel if the
 * machine is online within `onlineWaitMs`, else (or if the channel fails) by
 * mailbox. An agent that refuses it in the channel (409: it holds a newer
 * epoch, or another key for this one; 403: this device may not) would refuse
 * it from the mailbox too, so that is reported, not retried. One that will
 * not take it in the channel yet (412 `stale`: no device that manages the
 * account vouched for its view lately) gets it by mailbox (`unconfirmed`).
 */
export async function deliverMachineKey(
  courier: MachineKeyCourier,
  machine: string,
  epoch: number,
  mk: Uint8Array,
  reencrypt: boolean,
  opts: { onlineWaitMs?: number; channelTimeoutMs?: number } = {},
): Promise<DeliveryResult> {
  const online = await courier.waitOnline(machine, opts.onlineWaitMs ?? ONLINE_WAIT_MS);
  if (online) {
    let reason: "offline" | "unconfirmed" | "failed" = "failed";
    try {
      const res = await withTimeout(courier.postInChannel(machine, { epoch, key: hex(mk), reencrypt }), opts.channelTimeoutMs ?? CHANNEL_TIMEOUT_MS);
      if (res.status === 200) return { via: "channel", changed: (res.body as { changed?: unknown } | null)?.changed !== false };
      if (res.status === 409 || res.status === 403) {
        const body = res.body as { message?: unknown; error?: unknown } | null;
        const message = body?.message;
        const code = typeof body?.error === "string" ? { code: body.error } : {};
        return { via: "refused", status: res.status, message: typeof message === "string" ? message : `refused (${res.status})`, ...code };
      }
      // 412 `stale`: the agent will not take a key in the channel until a device that manages the
      // account vouches for its view (or its view catches up): the mailbox carries it meanwhile.
      if (res.status === 412) reason = "unconfirmed";
    } catch (error) {
      // the channel did not open, or broke: the mailbox it is
      if (error instanceof ChannelUnavailable) reason = error.reason;
    }
    await courier.mail(machine, epoch, mk);
    return { via: "mailbox", reason };
  }
  await courier.mail(machine, epoch, mk);
  return { via: "mailbox", reason: "offline" };
}

/** `POST /rh/machine-key` on an `rpc` pipe of the channel `opener` opens: the agent's status and JSON answer. */
export function postMachineKey(opener: PipeOpener, body: { epoch: number; key: string; reencrypt: boolean }): Promise<{ status: number; body: unknown }> {
  return postJson(opener, "/rh/machine-key", body);
}

/** `POST /rh/rotate` on an `rpc` pipe of the channel `opener` opens (docs/host-identity-rotation.md §3.2): the agent's status and JSON answer. */
export function postRotate(opener: PipeOpener, body: RotateRequest): Promise<{ status: number; body: unknown }> {
  return postJson(opener, "/rh/rotate", body);
}

async function postJson(opener: PipeOpener, path: string, body: unknown): Promise<{ status: number; body: unknown }> {
  const res = await tunnelTransport(opener).fetch(
    new Request(`http://machine${path}`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) }),
  );
  let json: unknown = null;
  try {
    json = await res.json();
  } catch {
    // no body
  }
  return { status: res.status, body: json };
}

/**
 * Re-encryptions asked for that did not reach the agent in the channel (the
 * key went by mailbox, which carries no such request), pinned to exactly the
 * key they are for: the machine, its `MK` epoch, the `UK` epoch its keyring
 * blob is wrapped under, and the chain's commitment to the key (hex). Nothing
 * secret — the key itself is in the keyring. Kept in this browser until the
 * next channel to that machine asks again; at that flush the key read back
 * must match both the pinned commitment and the chain's.
 */
export interface PendingReencrypt {
  machine: string;
  mkEpoch: number;
  ukEpoch: number;
  /** `machineKeyCommit(account, machine, mkEpoch, MK)`, hex. */
  mkHash: string;
  /**
   * Which noting of it this is (random, given by {@link notePendingReencrypt};
   * none on entries written before there was one): a clear or a forget takes
   * the notings there when it is made, not one of the same epoch after.
   */
  noted?: string;
}

const pendingKey = (account: string) => `rh.hub.reencrypt.v2.${account}`;
/** The Web Lock a page holds to read and write an account's noted list (`navigator.locks`), so two pages' writes never cross. */
const pendingLock = (account: string) => `rh.hub.reencrypt.${account}`;
/**
 * What this page changed in an account's noted list that storage has not
 * taken: where there is no storage, and where storage would not take a write
 * (full), or not yet (another page holds the list's lock). Kept as the
 * changes themselves, in the order made — an entry noted; a clear; a forget
 * — and laid over what storage holds, one after another, whenever the list
 * is read or written: another page's entries, written there meanwhile, are
 * kept (an older epoch noted here never takes the place of its newer one,
 * and is dropped once that is seen), and only what this page settled goes.
 * A write that goes through takes them all.
 *
 * What a clear or a forget settles (`notings`, each the very noting) is what
 * it finds the first time it is laid over storage in a write, holding the
 * list's lock ({@link writePending}): what another page noted before that,
 * written or waiting on the lock, goes; what is noted after — of the same
 * epoch too — stays, however many writes storage refuses first. A clear
 * also takes every noting of an older epoch of its machine, whenever noted.
 */
type PendingChange =
  | { note: PendingReencrypt; gone?: boolean }
  | { clear: Pick<PendingReencrypt, "machine" | "mkEpoch">; notings?: Set<string> }
  | { forget: true; notings?: Set<string> };
const unwritten = new Map<string, PendingChange[]>();
const clearedKey = (item: Pick<PendingReencrypt, "machine" | "mkEpoch" | "noted">) => `${item.machine}@${item.mkEpoch}/${item.noted ?? ""}`;

function isPending(p: unknown): p is PendingReencrypt {
  const x = p as Partial<PendingReencrypt> | null;
  return (
    !!x &&
    typeof x.machine === "string" &&
    Number.isSafeInteger(x.mkEpoch) &&
    x.mkEpoch! >= 0 &&
    Number.isSafeInteger(x.ukEpoch) &&
    x.ukEpoch! >= 0 &&
    typeof x.mkHash === "string" &&
    /^[0-9a-f]{64}$/.test(x.mkHash) &&
    (x.noted === undefined || typeof x.noted === "string")
  );
}

/** What storage holds for `account` (none there, or no storage: nothing). */
function storedPending(account: string): PendingReencrypt[] {
  const s = storage();
  if (!s) return [];
  try {
    const list = JSON.parse(s.getItem(pendingKey(account)) ?? "[]") as unknown;
    return Array.isArray(list) ? list.filter(isPending) : [];
  } catch {
    return [];
  }
}

/**
 * `list` with this page's unwritten changes laid over it, in order; what it
 * noted that the list has a newer epoch of is dropped from them. In a write
 * (`writing`), a clear or a forget laid over for the first time keeps what
 * it settles then ({@link PendingChange}).
 */
function withUnwritten(list: PendingReencrypt[], changes: PendingChange[] | undefined, writing = false): PendingReencrypt[] {
  let out = list;
  for (const change of changes ?? []) {
    if ("note" in change) {
      const item = change.note;
      // Only the newest epoch per machine matters, whichever page noted it.
      if (out.some((p) => p.machine === item.machine && p.mkEpoch > item.mkEpoch)) change.gone = true;
      if (!change.gone) out = [...out.filter((p) => p.machine !== item.machine), item];
      continue;
    }
    const older = (p: PendingReencrypt) => "clear" in change && p.machine === change.clear.machine && p.mkEpoch < change.clear.mkEpoch;
    const settles = (p: PendingReencrypt) => "forget" in change || (p.machine === change.clear.machine && p.mkEpoch === change.clear.mkEpoch);
    const notings = change.notings ?? new Set(out.filter(settles).map(clearedKey));
    if (writing) change.notings = notings;
    out = out.filter((p) => !older(p) && !notings.has(clearedKey(p)));
  }
  return out;
}

export function pendingReencrypts(account: string): PendingReencrypt[] {
  return withUnwritten(storedPending(account), unwritten.get(account));
}

/**
 * Add `change` to this page's changes (seen at once by {@link pendingReencrypts}),
 * then write them over what storage holds — holding the account's lock where
 * the browser has Web Locks, read again in it: another page's read and write
 * of the list never falls between this one's. Those storage will not take
 * are kept. Settles once written, or kept.
 */
function changePending(account: string, change: PendingChange): Promise<void> {
  unwritten.set(account, [...(unwritten.get(account) ?? []), change]);
  const locks = defaultLocks();
  if (!locks) return Promise.resolve(writePending(account));
  return locks.request(pendingLock(account), { mode: "exclusive" }, () => writePending(account)).catch(() => undefined);
}

/** Write this page's changes over what storage holds just now: what another page wrote stays, but for what this page settled. */
function writePending(account: string): void {
  const changes = unwritten.get(account);
  const s = storage();
  if (!changes || !s) return;
  try {
    const list = withUnwritten(storedPending(account), changes, true);
    if (list.length) s.setItem(pendingKey(account), JSON.stringify(list));
    else s.removeItem(pendingKey(account));
    unwritten.delete(account);
  } catch {
    // kept: laid over the list until a write goes through
  }
}

/** Note a re-encryption to ask for again; only the newest epoch per machine matters. */
export function notePendingReencrypt(account: string, item: PendingReencrypt): void {
  void changePending(account, { note: { ...item, noted: hex(crypto.getRandomValues(new Uint8Array(8))) } });
}

/**
 * Clear machine `machine`'s re-encryption at epoch `mkEpoch` (the agent took
 * it, or is past it): every noting of an older epoch — stored, or noted here
 * — and of that epoch the one `noted` names (the one asked for), or without
 * it every noting of that epoch there when the clear is written
 * ({@link PendingChange}). A newer epoch stays, and the same epoch noted after.
 */
export function clearPendingReencrypt(account: string, item: Pick<PendingReencrypt, "machine" | "mkEpoch" | "noted">): void {
  const clear = { machine: item.machine, mkEpoch: item.mkEpoch };
  void changePending(account, item.noted === undefined ? { clear } : { clear, notings: new Set([clearedKey(item)]) });
}

/** Forget every noted re-encryption of `account` (a removed device's wipe): the notings there when it is written — not one another page notes after, of the same epoch too. */
export function forgetPendingReencrypts(account: string): Promise<void> {
  return changePending(account, { forget: true });
}

/**
 * Ask machine `machine` again, in a channel that is open now, for the
 * re-encryptions noted for it: `POST /rh/machine-key {epoch, key,
 * reencrypt: true}` with the key read back from the keyring under the pinned
 * `UK` epoch (`keyBytes`, which also checks it against the chain's
 * commitment) — and only if it hashes to the pinned commitment too. A key
 * that does not is never posted. Cleared once the agent answers 200, or a
 * 409 saying it already holds a newer epoch (re-encrypting under this one is
 * moot) — and only then (M2 re-review): a 409 `uncommitted` means the
 * agent's chain is behind (a hub can hold back the commitment to make it say
 * so), and `key_mismatch` that its chain disagrees; either way the request
 * stays, to be asked again in the next channel. Returns how many were asked.
 */
export async function flushPendingReencrypts(
  account: string,
  machine: string,
  keyBytes: (item: PendingReencrypt) => Promise<Bytes | null>,
  post: (body: { epoch: number; key: string; reencrypt: boolean }) => Promise<{ status: number; body: unknown }>,
): Promise<number> {
  let asked = 0;
  for (const item of pendingReencrypts(account).filter((p) => p.machine === machine)) {
    const key = await keyBytes(item);
    if (!key) continue;
    try {
      if (!equal(await machineKeyCommit(account, machine, item.mkEpoch, key), fromHex(item.mkHash))) {
        console.warn(`cloud: the key for ${machine} epoch ${item.mkEpoch} is not the one noted: not asking for a re-encryption under it`);
        continue;
      }
      const res = await post({ epoch: item.mkEpoch, key: hex(key), reencrypt: true });
      // The very noting asked for (one written before notings had ids: the one with none); the same epoch noted since stays.
      if (reencryptSettled(res, item.mkEpoch)) clearPendingReencrypt(account, { ...item, noted: item.noted ?? "" });
      else if (res.status === 409) console.warn(`cloud: ${machine} did not take the re-encryption under epoch ${item.mkEpoch} yet (${conflictCode(res.body) ?? "conflict"}): asking again later`);
      asked++;
    } finally {
      key.fill(0);
    }
  }
  return asked;
}

/**
 * A re-encryption asked for while the channel could not open (the key went by
 * mailbox) is asked again once it does ({@link flushPendingReencrypts}): for
 * machine `machine`, on the channel `bound` says is up, one run at a time. One
 * asked for while a run is under way on a channel let go of since (another
 * up: moved, opened again) is made once that run ends, on the channel up then
 * — what that run asked on the old one failed.
 */
export class ReencryptFlush {
  /** The channel the run under way asks on. */
  private flushing: (PipeOpener & { current(): boolean }) | null = null;
  private again = false;

  constructor(
    private readonly account: Pick<CloudAccount, "account" | "pinnedMachineKey" | "assertNotForked">,
    private readonly machine: string,
    private readonly bound: () => (PipeOpener & { current(): boolean }) | null,
  ) {}

  run(): void {
    const { account } = this;
    const on = this.bound();
    if (!on || !pendingReencrypts(account.account).some((p) => p.machine === this.machine)) return;
    if (this.flushing) {
      if (!this.flushing.current()) this.again = true;
      return;
    }
    this.flushing = on;
    this.again = false;
    void flushPendingReencrypts(account.account, this.machine, (item) => account.pinnedMachineKey(item), (body) => {
      account.assertNotForked();
      return postMachineKey(on, body);
    })
      .catch((error: unknown) => console.warn("cloud: re-encryption:", error))
      .finally(() => {
        this.flushing = null;
        if (this.again) this.run();
      });
  }
}

/** The error code of an agent's JSON answer, if it has one. */
function conflictCode(body: unknown): string | null {
  const code = (body as { error?: unknown } | null)?.error;
  return typeof code === "string" ? code : null;
}

/**
 * Whether the agent's answer to a re-encryption request settles it: it took
 * it (200), or it refused it only because it holds a newer key epoch than
 * `mkEpoch` already (409 with `mkEpoch` past it). Any other 409 — `uncommitted`
 * (its chain is behind), `key_mismatch` (its chain disagrees) — does not.
 */
export function reencryptSettled(res: { status: number; body: unknown }, mkEpoch: number): boolean {
  if (res.status === 200) return true;
  if (res.status !== 409) return false;
  const held = (res.body as { mkEpoch?: unknown } | null)?.mkEpoch;
  return typeof held === "number" && held > mkEpoch;
}

/**
 * Where a machine's agent stands against the chain's newest committed key
 * epoch for it: `current`; `updated` (it was behind and took the committed
 * key in the channel just now); `behind` (it still uses an old key and could
 * not be given the new one — "open it to update"); `unknown` (an agent that
 * does not say).
 */
export type AgentKeyState = "current" | "updated" | "behind" | "unknown";

/** `GET /rh/info` over the channel: the agent's own `mkEpoch` (`undefined`: it does not say). */
export async function agentKeyEpoch(opener: PipeOpener): Promise<number | null | undefined> {
  const res = await tunnelTransport(opener).fetch(new Request("http://machine/rh/info", { method: "GET" }));
  if (!res.ok) return undefined;
  const body = (await res.json().catch(() => null)) as { mkEpoch?: unknown } | null;
  if (!body || !("mkEpoch" in body)) return undefined;
  const e = body.mkEpoch;
  return e === null ? null : typeof e === "number" && Number.isSafeInteger(e) && e >= 0 ? e : undefined;
}

/**
 * After a channel opens: compare the agent's key epoch with the chain's
 * newest committed one for it (`latest`), and if the agent is behind, hand
 * it the committed key in the channel (`keyBytes` reads it back from the
 * keyring, checked against the chain).
 */
export async function checkAgentKey(opts: {
  latest: number | null;
  agentEpoch: () => Promise<number | null | undefined>;
  keyBytes: (mkEpoch: number) => Promise<Bytes | null>;
  post: (body: { epoch: number; key: string; reencrypt: boolean }) => Promise<{ status: number; body: unknown }>;
}): Promise<AgentKeyState> {
  if (opts.latest === null) return "current";
  let have: number | null | undefined;
  try {
    have = await opts.agentEpoch();
  } catch {
    return "unknown";
  }
  if (have === undefined) return "unknown";
  if (have !== null && have >= opts.latest) return "current";
  const key = await opts.keyBytes(opts.latest).catch(() => null);
  if (!key) return "behind";
  try {
    const res = await opts.post({ epoch: opts.latest, key: hex(key), reencrypt: false });
    return res.status === 200 ? "updated" : "behind";
  } catch {
    return "behind";
  } finally {
    key.fill(0);
  }
}

/** What one agent key check asks with ({@link checkAgentKey}'s), and whether what it began on still holds. */
export interface AgentKeyCheckOptions {
  agentEpoch: () => Promise<number | null | undefined>;
  keyBytes: (mkEpoch: number) => Promise<Bytes | null>;
  post: (body: { epoch: number; key: string; reencrypt: boolean }) => Promise<{ status: number; body: unknown }>;
  /** Whether it may still hand a key over and be told: the page still manages the account and has the machine open, and its epoch is still the newest. */
  live: () => boolean;
}

/**
 * One machine's agent key checks ({@link checkAgentKey}), as its page asks
 * for them: after every channel install (`force`: opened, moved), and
 * whenever the chain's newest key epoch for it moves. One at a time — and one
 * asked for while another runs (a newer epoch, the channel open again) means
 * the running one's answer is about what no longer holds: it is not told,
 * and once it ends `again` asks on what is newest then.
 *
 * A check hands a key over, and is told, only on the channel it began on
 * ({@link newChannel}) and while it is `live`: one finishing after its
 * machine was let go of would otherwise dial it again to post. An epoch it
 * could not hand over for want of the key here is not taken for checked: once
 * the key is held, the next ask checks again, once.
 */
export class AgentKeyCheck {
  private running = false;
  private stale = false;
  private checked: number | null | undefined;
  /** The epoch the last check found no key here to hand over for (`keyBytes` gave none, or could not read it). */
  private keyless: number | null = null;
  /**
   * The check (its {@link generation}) whose look for the key it lacked is
   * under way ({@link probe}): one of an older check, or on a channel since
   * let go of, is let be — neither holding up nor telling the check after it.
   */
  private probing: number | null = null;
  /** Bumped by every check begun and every channel: what a probe begun before found is not about them. */
  private generation = 0;
  /** Asked again for the epoch checked while its key was being read (a check's, a probe's): looked for once more after that read. */
  private asked = false;
  /** What the latest ask asked with. */
  private opts: AgentKeyCheckOptions | null = null;
  /** Bumped by {@link newChannel}. */
  private channel = 0;

  constructor(
    private readonly machine: string,
    private readonly again: () => void,
  ) {}

  /** The machine's channel was installed anew (opened, moved) or stopped being open: checks under way post nothing more, and are not told. */
  newChannel(): void {
    this.channel++;
    this.generation++;
  }

  /** A channel was installed (opened, moved): what was under way on the one before is not told, and the agent is checked on this one. */
  installed(): void {
    this.newChannel();
    this.again();
  }

  /** Check the agent against `latest`, unless that was checked last and nothing forces it (or the key it lacked is here now). */
  run(latest: number | null, force: boolean, opts: AgentKeyCheckOptions): void {
    this.opts = opts;
    if (!force && latest === this.checked) {
      // Its key being read now: whatever that read finds, it is looked for once more after it (it may have come meanwhile).
      if (this.running || this.probing === this.generation) this.asked = true;
      else if (latest !== null && latest === this.keyless) this.probe(latest, opts);
      return;
    }
    if (this.running) {
      this.stale = true;
      return;
    }
    this.running = true;
    this.generation++;
    this.checked = latest;
    this.keyless = null;
    this.asked = false;
    const channel = this.channel;
    const live = () => channel === this.channel && opts.live();
    void checkAgentKey({
      latest,
      agentEpoch: opts.agentEpoch,
      keyBytes: async (epoch) => {
        // One that could not be read is not here either: looked for again as one not here yet.
        const key = await opts.keyBytes(epoch).catch(() => null);
        if (!key) this.keyless = epoch;
        return key;
      },
      // Never on a channel since let go of: opening a pipe for it would dial the machine again.
      post: (body) => (live() ? opts.post(body) : Promise.reject(new Error("the channel this check began on is gone"))),
    })
      .then((state) => {
        if (!this.stale && live()) noteAgentKeyState(this.machine, state);
      })
      .catch((error: unknown) => console.warn("cloud: agent key check:", error))
      .finally(() => {
        this.running = false;
        if (!this.stale) return this.lookAgain();
        this.stale = false;
        this.again();
      });
  }

  /**
   * Asked again while the key lacked was being read ({@link asked}): one more
   * look for it — taken as done only once that look is under way (a check or
   * a look of this check running still: it looks after it ends).
   */
  private lookAgain(): void {
    if (!this.asked || !this.opts || this.running) return;
    if (typeof this.checked === "number" && this.keyless === this.checked && !this.probe(this.checked, this.opts)) return;
    this.asked = false;
  }

  /** Whether the key the last check lacked is here now (from the mail, or another device): if so, check again — once. Whether it looks. */
  private probe(latest: number, opts: AgentKeyCheckOptions): boolean {
    if (this.running || this.probing === this.generation) return false;
    const generation = this.generation;
    this.probing = generation;
    void opts
      .keyBytes(latest)
      .catch(() => null)
      .then((key) => {
        if (this.probing === generation) this.probing = null;
        key?.fill(0);
        // Another check begun since, or another channel: what this found is not about it.
        if (generation !== this.generation) return;
        if (key && this.keyless === latest && this.checked === latest && opts.live()) this.run(latest, true, this.opts ?? opts);
        else this.lookAgain();
      });
    return true;
  }
}

const agentKeys = new Map<string, AgentKeyState>();
const agentKeyListeners = new Set<() => void>();

/** What the last check said about `machine`'s agent (`undefined`: not checked on this page). */
export function agentKeyState(machine: string): AgentKeyState | undefined {
  return agentKeys.get(machine);
}

export function noteAgentKeyState(machine: string, state: AgentKeyState): void {
  if (agentKeys.get(machine) === state) return;
  agentKeys.set(machine, state);
  for (const fn of [...agentKeyListeners]) fn();
}

export function onAgentKeyState(fn: () => void): () => void {
  agentKeyListeners.add(fn);
  return () => agentKeyListeners.delete(fn);
}

/** Seal `mk` from this device to `machine`'s agent and leave it in the machine's mailbox (purpose 2). */
export async function mailMachineKey(
  api: Pick<HubApi, "mail">,
  token: string,
  account: string,
  sender: string,
  senderKeys: NoiseKeyPair,
  machine: string,
  machineDh: Uint8Array,
  epoch: number,
  mk: Uint8Array,
): Promise<void> {
  const sealed: Bytes = await sealTo(senderKeys, machineDh, { purpose: "machineKey", account, sender, recipient: machine, epoch }, mk);
  await api.mail(token, { recipient: machine, sender, purpose: MAIL_MACHINE_KEY, epoch, sealed });
}

/**
 * The real courier: presence from the page's hub link, the page's own open
 * channel to the machine if it has one (`open(machine)`) and it goes to the
 * key the chain names now, else a channel opened for the delivery and closed
 * after it, and the account's mailbox. It asks a host to renew its identity
 * key the same way (never by mailbox), and vouches for the head on the link.
 */
export function linkCourier(
  link: HubLink,
  account: CloudAccount,
  open?: (machine: string) => MachineChannel | null | undefined,
  relays?: RelayPool | null,
): RenewalCourier {
  /**
   * `post` over a channel to `machine`: the page's own if one is open to the
   * DH key the chain has for it now, else a new one. A stale refusal right
   * after a chain change passes once another device attests the new head:
   * sync, attest again (the channel does), and retry for a while before
   * giving up on the channel. A channel already open was authorised before
   * the change and still is (the agent closes only a removed device's): it
   * needs no new handshake, so no fresh attestation — unless the host
   * renewed its identity key, whose old channels lead nowhere.
   */
  async function inChannel(machine: string, post: (opener: PipeOpener) => Promise<{ status: number; body: unknown }>, opts: { isolatedRenewal?: boolean } = {}): Promise<{ status: number; body: unknown }> {
    const current = open?.(machine);
    const now = account.machine(machine)?.dhKey;
    const to = current?.responderKey;
    if (!opts.isolatedRenewal && current && current.machine === machine && current.status === "open" && (!to || !now || equal(to, now))) {
      try {
        // No key leaves a page whose view forked (`CloudAccount.forked`), however long it waited to get here.
        account.assertNotForked();
        return await post(current);
      } catch (error) {
        if (account.forked !== null) throw error;
        // it went away meanwhile: a new one, below
      }
    }
    const deadline = Date.now() + STALE_GRACE_MS;
    for (;;) {
      const channel = new MachineChannel(link, account, machine, { relays: relays ?? undefined, isolatedRenewal: opts.isolatedRenewal });
      try {
        account.assertNotForked();
        return await post(channel);
      } catch (error) {
        if (account.forked !== null) throw error;
        if (channel.status === "offline") throw new ChannelUnavailable("offline", channel.error ?? "the device is offline");
        // Isolated (§3.8): no channel goes to it but a renewal confirmed on the device's, and waiting does not change that.
        if (error instanceof ChannelIsolated) throw new ChannelUnavailable("failed", error.message);
        const unconfirmed = channel.lastRefusal === "stale";
        if (Date.now() >= deadline) {
          throw new ChannelUnavailable(unconfirmed ? "unconfirmed" : "failed", channel.error ?? (error instanceof Error ? error.message : String(error)));
        }
      } finally {
        channel.close();
      }
      await new Promise((resolve) => setTimeout(resolve, 2000));
      try {
        await account.sync();
      } catch {
        // the next try
      }
    }
  }
  // What the hub says of the machine now: after a reconnect, or a pause the link may not have lived through, not what it said before.
  const online = (machine: string) => link.presenceFresh && link.presence.get(machine)?.state === "online";
  return {
    waitOnline(machine, timeoutMs) {
      if (online(machine)) return Promise.resolve(true);
      return new Promise((resolve) => {
        let settled = false;
        const finish = (value: boolean) => {
          if (settled) return;
          settled = true;
          clearTimeout(timer);
          off();
          resolve(value);
        };
        const timer = setTimeout(() => finish(online(machine)), timeoutMs);
        const off = link.onPresence(() => {
          if (online(machine)) finish(true);
        });
        // Fresh again without a word on the machines (the link answered after a pause): as good as one.
        void link.waitPresence(timeoutMs).then(() => {
          if (online(machine)) finish(true);
        });
      });
    },
    postInChannel(machine, body) {
      return inChannel(machine, (opener) => postMachineKey(opener, body));
    },
    rotate(machine, body) {
      if (link.presenceFresh && link.presence.get(machine)?.state === "offline") return Promise.reject(new ChannelUnavailable("offline", "the device is offline"));
      // An isolated host is reached for a renewal confirmed on the device only — on a channel of its own, for this one call (§3.8).
      if (account.isolated?.(machine)) {
        if (body.assurance !== 1) return Promise.reject(new ChannelUnavailable("failed", `${machine} is isolated: only a renewal confirmed on the device reaches it`));
        return inChannel(machine, (opener) => postRotate(opener, body), { isolatedRenewal: true });
      }
      return inChannel(machine, (opener) => postRotate(opener, body));
    },
    async attest() {
      if (!account.isAdmin) return;
      // Said, not dropped: a word that never left (the link is not signed in) is why a host may go on refusing.
      if (!link.attest(await account.attestation())) throw new Error("not connected to Droppen's hub: the word on the chain head did not go out");
    },
    async mail(machine, epoch, mk) {
      const info = account.machine(machine);
      if (!info) throw new Error(`no device ${machine} that runs AI in the chain`);
      account.assertNotForked();
      const api = {
        mail: (token: string, body: Parameters<HubApi["mail"]>[1]) => {
          account.assertNotForked();
          return account.api.mail(token, body);
        },
      };
      await mailMachineKey(api, account.session.token, account.account, account.deviceId, account.noiseKeys, machine, info.dhKey, epoch, mk);
    },
  };
}
