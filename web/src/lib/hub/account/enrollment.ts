/*
 * Enrolling machines (proof check, initial key epoch), committing and handing
 * over machine keys (with guarded couriers), mailing user keys, and receiving
 * the account mailbox (`CloudAccount` documents the methods it hands to these).
 */
import {
  type Action,
  type Bytes,
  type ChainState,
  DecodeError,
  decodeHostKeyMail,
  type EnrollCode,
  enrollToken,
  type Entry,
  equal,
  generateEnrollCode,
  hex,
  type MachineInfo,
  machineKeyCommit,
  type NoiseKeyPair,
  openHostKey,
  openUserKey,
  sealTo,
  userKeyCommit,
  verifyEnrollProof,
  WrapError,
} from "@/lib/e2e";
import { type HubApi, HubApiError, MAIL_HOST_KEY, MAIL_KEY_REQUEST, MAIL_PAIRING, MAIL_USER_KEY } from "../api";
import { userKeyStale } from "../chain-policy";
import {
  deliverMachineKey,
  type DeliveryResult,
  type MachineKeyCourier,
  notePendingReencrypt,
  type RenewalCourier,
} from "../deliver";
import { type HostKeyVault, keyName, type Keyring, keysStoredMessage, type UserKeyVault, wrapMachineKey } from "../keyring";
import { type AccountBasics, random32 } from "./basics";
import { joinAction, type Standing } from "./devices";
import { AccountError, hostAdminRefused } from "./errors";
import { KEYRING_RETRY_MAX_MS, KEYRING_RETRY_MS, MAX_ANSWERED_REQUESTS } from "./limits";
import type { FreshUserKey } from "./views";


/** `keys` with the `wanted` epochs first, then the rest newest first. */
export function requestedFirst<T extends { epoch: number }>(keys: T[], wanted: ReadonlySet<number>): T[] {
  return [...keys].sort((x, y) => Number(wanted.has(y.epoch)) - Number(wanted.has(x.epoch)) || y.epoch - x.epoch);
}

/** What enrollment, machine-key delivery and mailbox handling read of the account beyond its basics. */
export interface HostEnrollmentDeps {
  api: HubApi;
  token(): string;
  noiseKeys(): NoiseKeyPair;
  vault: UserKeyVault;
  hostKeys: HostKeyVault;
  keyring: Keyring;
  isAdmin(): boolean;
  standing(): Standing;
  pinned(): boolean;
  pairing(): boolean;
  assertNotForked(): void;
  requireWritable(writable: boolean | undefined): void;
  fingerprint(): Promise<Uint8Array>;
  sync(): Promise<number>;
  appendBatch(build: (chain: ChainState) => Promise<Action[]>): Promise<Entry[]>;
  appendWaitingFor(host: string, build: (chain: ChainState) => Promise<Action[]>, wait?: { forMs: number; everyMs: number }): Promise<Entry[]>;
  ensureUserKey(): Promise<number | null>;
  noUserKey(): AccountError;
  ensureRecoveryPackages(scope?: "own" | "any"): Promise<number>;
  mailHostKey(host: string, epoch: number, key: Uint8Array, noRole?: Set<string>): Promise<{ sent: string[]; failed: Record<string, string>; waiting: string[] }>;
  answerHostKeyRequest(id: string, skip?: ReadonlySet<string>, sent?: (key: string) => void): Promise<number>;
  machineKeyBytes(machine: string, mkEpoch: number, ukEpoch?: number): Promise<Bytes | null>;
  isolated(id: string): boolean;
}

export class HostEnrollment {
  /**
   * Key epochs stored — from this page's mail, or by another page of this
   * browser ({@link heardKeys}) — counted as they are, and how many of them
   * the page has read its keyring again for and told of: apart from what one
   * batch of mail stored, so a read that failed is made again on its own
   * ({@link tell}), and with the next look at the mail, an empty one too.
   */
  private owed = 0;
  private told = 0;
  /** When the next {@link tell} after a keyring read that failed is due, and how long it waits (doubling). */
  private retryAt: number | null = null;
  private tellWait = KEYRING_RETRY_MS;
  /**
   * The one timer the page wakes on to read its keyring again, at the first
   * read due: {@link retryAt}, or a gap's ({@link gaps}). A page whose mail
   * is not looked at again reads for them all the same.
   */
  private wake: { timer: ReturnType<typeof setTimeout>; at: number } | null = null;
  /** The keyring read {@link tell} has under way (one per page). */
  private telling: Promise<void> | null = null;
  /**
   * The machine key epochs ({@link keyringGap}) the keyring copy was found
   * without at a look at the mail, each with when it is read for again (and
   * how long it waited last): a read made for it may land before the other
   * page put it there. Forgotten once it is there, or the host has another.
   */
  private readonly gaps = new Map<string, { at: number; wait: number }>();
  private stopped = false;
  /**
   * Key requests (mail ids) this page answered, in full or in part, while the
   * hub did not take their acknowledgement, with the keys that went out for
   * them (a user key epoch; a host's key epoch, `hostKeyMailed`): such mail
   * comes again, and is then acknowledged only — or, answered in part, sent
   * what did not go yet ({@link MAX_ANSWERED_REQUESTS}).
   */
  private readonly answered = new Map<string, { sent: Set<string>; done: boolean }>();
  /** The look at the mail under way ({@link receiveMail}), and the one asked for while it runs. */
  private looking: Promise<number> | null = null;
  private nextLook: Promise<number> | null = null;

  constructor(
    private readonly basics: AccountBasics,
    private readonly deps: HostEnrollmentDeps,
  ) {}

  /** Another page of this browser stored a key epoch ({@link keysStoredMessage}): this page reads its keyring again and tells of it. */
  heardKeys(message: unknown): void {
    const m = (message && typeof message === "object" ? message : {}) as Partial<ReturnType<typeof keysStoredMessage>>;
    if (m.account !== this.basics.account || m.keys !== true) return;
    this.owed++;
    void this.tell();
  }

  /**
   * Whether the keyring copy lacks a machine key the chain names (an active
   * host's newest) and is due a read for it: another page of this browser
   * may have put it there after this one read it — told of it where pages can
   * tell each other ({@link heardKeys}), found so at a look at the mail where
   * they cannot. Read for once, then — still missing after that read (the
   * other page had not put it there yet) — again after a wait, doubling from
   * {@link KEYRING_RETRY_MS} up to {@link KEYRING_RETRY_MAX_MS}: at the next
   * look at the mail, or when the page wakes for it ({@link wake}).
   */
  private keyringGap(): boolean {
    const chain = this.basics.state;
    if (!chain || !this.deps.isAdmin()) return false;
    const now = Date.now();
    const open = new Set<string>();
    let found = false;
    for (const h of chain.hosts()) {
      const epoch = h.status.type === "active" ? chain.latestMachineEpoch(h.info.id) : null;
      if (epoch === null || this.deps.keyring.machineBlobs(h.info.id).some((b) => b.mkEpoch === epoch)) continue;
      const gap = `${h.info.id}@${epoch}`;
      open.add(gap);
      const last = this.gaps.get(gap);
      if (last && last.at > now) continue;
      const wait = last ? Math.min(last.wait * 2, KEYRING_RETRY_MAX_MS) : KEYRING_RETRY_MS;
      this.gaps.set(gap, { at: now + wait, wait });
      found = true;
    }
    // There now, or the host moved on (a newer epoch, removed): nothing more to read for.
    for (const gap of [...this.gaps.keys()]) if (!open.has(gap)) this.gaps.delete(gap);
    this.rewake(now);
    return found;
  }

  /** Set the one wake-up ({@link wake}) at the first read due (`now` the clock it is set by): none once none is, or the account stopped. */
  private rewake(now = Date.now()): void {
    const at = this.stopped ? Infinity : Math.min(this.retryAt ?? Infinity, ...[...this.gaps.values()].map((gap) => gap.at));
    if (this.wake?.at === at) return;
    if (this.wake) clearTimeout(this.wake.timer);
    this.wake = null;
    if (at === Infinity) return;
    const timer = setTimeout(
      () => {
        this.wake = null;
        // The read due is made now: what is owed, and the gaps due.
        this.retryAt = null;
        if (this.keyringGap()) this.owed++;
        void this.tell();
      },
      Math.max(0, at - now),
    );
    (timer as { unref?: () => void }).unref?.();
    this.wake = { timer, at };
  }

  /**
   * The account stopped (a sign-out, a wipe): no more reads of the keyring,
   * and a look at the mail under way takes, sends and acknowledges nothing
   * more — nor does the keyring copy keep what a read under way brings.
   */
  stop(): void {
    this.stopped = true;
    this.retryAt = null;
    this.gaps.clear();
    this.rewake();
    this.deps.keyring.stop();
  }

  /**
   * Read the keyring again for the key epochs stored and not told of yet
   * ({@link owed}), and tell the page — whether or not the read worked: the
   * vaults say what they hold already. One read at a time: however many ask
   * while it runs, what is owed once it ends is read for once more. One that
   * failed is made again later ({@link KEYRING_RETRY_MS}, doubling up to
   * {@link KEYRING_RETRY_MAX_MS}). Nothing more once the account stopped.
   */
  private tell(): Promise<void> {
    if (!this.telling && !this.stopped && this.told < this.owed) this.telling = this.tellOwed();
    return this.telling ?? Promise.resolve();
  }

  private async tellOwed(): Promise<void> {
    try {
      while (!this.stopped && this.told < this.owed) {
        const at = this.owed;
        // Read now: the wait for one that failed is over.
        this.retryAt = null;
        try {
          await this.deps.keyring.refresh();
          if (this.stopped) return;
          this.told = Math.max(this.told, at);
          this.tellWait = KEYRING_RETRY_MS;
        } catch (error) {
          if (this.stopped) return;
          // later: on a timer, and with the next look at the mail
          console.warn("cloud account: could not read the keyring again after keys were stored:", error);
          const now = Date.now();
          this.retryAt = now + this.tellWait;
          this.rewake(now);
          this.tellWait = Math.min(this.tellWait * 2, KEYRING_RETRY_MAX_MS);
          return;
        } finally {
          if (!this.stopped) this.basics.emit();
        }
      }
    } finally {
      this.telling = null;
      this.rewake();
    }
  }

  /**
   * Answer one device's key requests of this batch (`asked`) with `send`,
   * which is told what went out for them before ({@link answered}: not sent
   * again) and tells of each epoch as it goes; remembered for those whose
   * acknowledgement failed, forgotten for the rest.
   */
  private async answer(
    asked: readonly { id: string; acked: boolean }[],
    send: (skip: ReadonlySet<string>, sent: (key: string) => void) => Promise<unknown>,
    what: string,
  ): Promise<void> {
    const notes = asked.map(({ id }) => this.answered.get(id) ?? { sent: new Set<string>(), done: false });
    try {
      await send(new Set(notes.flatMap((n) => [...n.sent])), (key) => {
        for (const n of notes) n.sent.add(key);
      });
      for (const n of notes) n.done = true;
    } catch (error) {
      console.warn(`cloud account: could not send ${what}:`, error);
    } finally {
      asked.forEach(({ id, acked }, i) => (acked ? this.answered.delete(id) : this.answered.set(id, notes[i]!)));
      for (const id of this.answered.keys()) {
        if (this.answered.size <= MAX_ANSWERED_REQUESTS) break;
        this.answered.delete(id);
      }
    }
  }

  async startEnrollment(): Promise<EnrollCode> {
    return (await this.startTimedEnrollment()).code;
  }

  async startTimedEnrollment(): Promise<{ code: EnrollCode; expiresMs: number | null }> {
    const code = generateEnrollCode(await this.deps.fingerprint());
    const expiresMs = await this.deps.api.createEnrollment(this.deps.token(), this.basics.deviceId, await enrollToken(code));
    return { code, expiresMs: typeof expiresMs === "number" && Number.isFinite(expiresMs) ? expiresMs : null };
  }

  async completeEnrollment(
    code: EnrollCode,
    signal?: AbortSignal,
    pollMs = 1000,
    expect?: { signKey: Uint8Array; dhKey: Uint8Array },
    opts: {
      writable?: boolean;
      wait?: { forMs: number; everyMs: number };
      admin?: boolean;
    } = {},
  ): Promise<MachineInfo> {
    if (opts.admin) throw hostAdminRefused();
    // What the hub would refuse is refused before anything is asked of it: a new host on a v3 chain only while it takes v3 entries.
    if (this.basics.state?.isV3) this.deps.requireWritable(opts.writable);
    const token = await enrollToken(code);
    for (;;) {
      if (signal?.aborted) throw signal.reason ?? new DOMException("aborted", "AbortError");
      const status = await this.deps.api.enrollment(this.deps.token(), token);
      if (status.state === "expired") throw new AccountError("expired", "the enrollment code expired");
      if (status.state === "proved" && status.machine && status.signKey && status.dhKey && status.proof) {
        const ok = await verifyEnrollProof(code, this.basics.account, status.machine, status.signKey, status.dhKey, status.proof);
        if (!ok) throw new AccountError("proof", "the device's enrollment proof does not verify: it was not added");
        if (expect && !(equal(status.signKey, expect.signKey) && equal(status.dhKey, expect.dhKey))) {
          throw new AccountError("proof", "the device that proved this code is not the one that asked for it: it was not added");
        }
        const machine: MachineInfo = { id: status.machine, signKey: status.signKey, dhKey: status.dhKey };
        const mk = random32();
        try {
          // One batch: the hub refuses a host that joins without its first machine key epoch.
          const { mkEpoch } = await this.commitHostKey(
            machine.id,
            mk,
            (chain) => [joinAction(machine, { host: true, admin: false }, chain)],
            (build) => this.deps.appendWaitingFor(machine.id, build, opts.wait),
          );
          // The devices that hold no user key read what it writes with this.
          await this.deps.mailHostKey(machine.id, mkEpoch, mk);
        } finally {
          mk.fill(0);
        }
        this.basics.emit();
        return machine;
      }
      await new Promise((resolve) => setTimeout(resolve, pollMs));
    }
  }

  async issueMachineKey(
    id: string,
    courier: MachineKeyCourier,
    reencrypt = false,
    prefix: Action[] | ((chain: ChainState) => Action[]) = [],
  ): Promise<{ mkEpoch: number; ukEpoch: number; result: DeliveryResult; hostKeysTo: string[]; userKey?: FreshUserKey }> {
    if (!this.basics.state?.machine(id)) throw new AccountError("notInChain", "no device {{id}} that runs AI in the chain", undefined, undefined, { id });
    const mk = random32();
    try {
      const { mkEpoch, ukEpoch, userKey } = await this.commitHostKey(id, mk, (chain) => (typeof prefix === "function" ? prefix(chain) : prefix), (build) => this.deps.appendBatch(build));
      // The devices that hold no user key and that it accepts read it with this (only those: review D2).
      const { sent } = await this.deps.mailHostKey(id, mkEpoch, mk);
      this.basics.emit();
      return { mkEpoch, ukEpoch, result: await this.handOver(id, mkEpoch, ukEpoch, mk, courier, reencrypt), hostKeysTo: sent, ...(userKey ? { userKey } : {}) };
    } finally {
      mk.fill(0);
    }
  }

  /**
   * Commit `mk` as host `id`'s next key epoch — after the entries `prefix`
   * makes (a join, hosting again, a narrowed accept list), in one call
   * (`append`) — and put its keyring blob, wrapped under the newest user key
   * this device holds.
   *
   * Unless that user key is stale ({@link userKeyStale}: a device that held
   * it no longer manages the account — a demotion of itself leaves it so
   * until another admin rotates): then the same `keyEpochs` entry carries a
   * new user key epoch, the new machine key is wrapped under that one, and
   * it is shared as a rotation shares it — kept, sealed for the recovery
   * words, mailed to the other admins (never to the device that left).
   */
  async commitHostKey(
    id: string,
    mk: Bytes,
    prefix: (chain: ChainState) => Action[],
    append: (build: (chain: ChainState) => Promise<Action[]>) => Promise<Entry[]>,
  ): Promise<{ mkEpoch: number; ukEpoch: number; userKey: FreshUserKey | null }> {
    const stale = this.basics.state !== null && userKeyStale(this.basics.state);
    // The newest user key, when the new key may go under it: known (or asked for) before anything is committed.
    const wrapEpoch = stale ? null : await this.deps.ensureUserKey();
    if (!stale && wrapEpoch === null) throw this.deps.noUserKey();
    const fresh: { uk: Bytes | null } = { uk: null };
    try {
      const entries = await append(async (chain) => {
        fresh.uk?.fill(0);
        fresh.uk = null;
        const epoch = chain.machineKeyEpochs(id);
        const machines = [{ machine: id, epoch, hash: await machineKeyCommit(this.basics.account, id, epoch, mk) }];
        // Built on the chain as it stands (a newer head too): a new user key when its newest is stale, or is not the one checked above.
        let user: { epoch: number; hash: Bytes } | null = null;
        if (userKeyStale(chain) || wrapEpoch === null || chain.latestUserEpoch() !== wrapEpoch) {
          fresh.uk = random32();
          const ukEpoch = chain.userKeyEpochs();
          user = { epoch: ukEpoch, hash: await userKeyCommit(this.basics.account, ukEpoch, fresh.uk) };
        }
        return [...prefix(chain), { type: "keyEpochs", user, machines }];
      });
      const committed = entries.flatMap((e) => (e.draft.action.type === "keyEpochs" ? [e.draft.action] : []));
      const freshEpoch = committed.find((a) => a.user)?.user?.epoch ?? null;
      const mkEpoch = committed.flatMap((a) => a.machines).find((m) => m.machine === id)?.epoch ?? this.basics.state!.latestMachineEpoch(id)!;
      const newUk = freshEpoch !== null ? fresh.uk : null;
      // Committed: now the new user key may be kept and sealed for the recovery words.
      const recovery = newUk ? await this.keepUserKey(freshEpoch!, newUk) : false;
      const ukEpoch = freshEpoch ?? wrapEpoch!;
      let userKey: FreshUserKey | null = null;
      try {
        await this.deps.keyring.put(keyName.machine(id, mkEpoch, ukEpoch), await wrapMachineKey(await this.deps.vault.key(ukEpoch), this.basics.account, id, mkEpoch, ukEpoch, mk));
        // In the keyring now: this browser's other pages (told of a new user key before it, if one came) read it again.
        this.deps.vault.tellOtherPages();
      } finally {
        // After the blob (a device that reads the keyring as the mail lands finds it), and whether or not it went in.
        if (newUk) userKey = { epoch: freshEpoch!, recovery, ...(await this.mailUserKey(freshEpoch!, newUk)) };
      }
      return { mkEpoch, ukEpoch, userKey };
    } finally {
      fresh.uk?.fill(0);
    }
  }

  /** A new user key epoch, committed: kept here, with this device's recovery package for every epoch it holds. Whether the new one went into the recovery package. */
  async keepUserKey(epoch: number, uk: Bytes): Promise<boolean> {
    await this.deps.vault.put(epoch, uk);
    await this.deps.ensureRecoveryPackages();
    const rsk = this.basics.state?.currentRecoveryKey ?? null;
    return rsk !== null && this.deps.keyring.hasBase(keyName.recovery(epoch, this.basics.deviceId, rsk), this.basics.deviceId);
  }

  /** A new user key epoch to every other current admin (purpose 1; never to a device that does not manage the account). */
  async mailUserKey(epoch: number, uk: Bytes): Promise<{ sealedTo: string[]; failedTo: string[]; failedWhy: Record<string, string> }> {
    const sealedTo: string[] = [];
    const failedTo: string[] = [];
    const failedWhy: Record<string, string> = {};
    for (const d of this.basics.state?.admins() ?? []) {
      if (d.info.id === this.basics.deviceId) continue;
      try {
        await this.mailUserKeys(d.info.id, d.info.dhKey, [{ epoch, key: uk }]);
        sealedTo.push(d.info.id);
      } catch (error) {
        console.warn(`cloud account: could not mail the new user key to ${d.info.id}:`, error);
        failedTo.push(d.info.id);
        failedWhy[d.info.id] = error instanceof HubApiError ? error.code : error instanceof Error ? error.message : String(error);
      }
    }
    return { sealedTo, failedTo, failedWhy };
  }

  /** Seal `UK` epochs from this device to device `id` and mail them (purpose 1), telling `sent` of each that went. */
  async mailUserKeys(id: string, dhKey: Uint8Array, keys: { epoch: number; key: Uint8Array }[], sent?: (epoch: number) => void): Promise<void> {
    this.deps.assertNotForked();
    for (const { epoch, key } of keys) {
      // The account stopped meanwhile (a sign-out, a wipe): nothing more goes out.
      if (this.stopped) return;
      this.deps.assertNotForked();
      const sealed = await sealTo(this.deps.noiseKeys(), dhKey, { purpose: "userKey", account: this.basics.account, sender: this.basics.deviceId, recipient: id, epoch }, key);
      this.deps.assertNotForked();
      await this.deps.api.mail(this.deps.token(), { recipient: id, sender: this.basics.deviceId, purpose: MAIL_USER_KEY, epoch, sealed });
      sent?.(epoch);
    }
  }

  async handOverMachineKey(id: string, courier: MachineKeyCourier): Promise<{ mkEpoch: number; result: DeliveryResult }> {
    this.deps.assertNotForked();
    const latest = this.basics.state?.latestMachineEpoch(id) ?? null;
    const found = latest === null ? null : await this.newestMachineKeyBlob(id, latest);
    if (latest === null || !found) {
      const issued = await this.issueMachineKey(id, courier);
      return { mkEpoch: issued.mkEpoch, result: issued.result };
    }
    try {
      this.deps.assertNotForked();
      return { mkEpoch: latest, result: await deliverMachineKey(this.guarded(courier), id, latest, found, false) };
    } finally {
      found.fill(0);
    }
  }

  /**
   * `courier`, sending nothing once this page's view forked: checked as each
   * send begins (in the channel, or sealed into the mailbox), however long
   * it waited for the machine to come online first.
   */
  guarded(courier: MachineKeyCourier): MachineKeyCourier {
    return {
      waitOnline: (machine, timeoutMs) => courier.waitOnline(machine, timeoutMs),
      postInChannel: (machine, body) => {
        this.deps.assertNotForked();
        return courier.postInChannel(machine, body);
      },
      mail: (machine, epoch, mk) => {
        this.deps.assertNotForked();
        return courier.mail(machine, epoch, mk);
      },
    };
  }

  /**
   * {@link guarded} for a renewal (host identity rotation §3.2): its
   * `/rh/rotate` and its word on the head go out only from a page whose view
   * has not forked — the fork latch holds them as it holds every key.
   */
  guardedRenewal(courier: RenewalCourier): RenewalCourier {
    return {
      ...this.guarded(courier),
      rotate: (machine, body) => {
        this.deps.assertNotForked();
        return courier.rotate(machine, body);
      },
      attest: () => {
        this.deps.assertNotForked();
        return courier.attest();
      },
    };
  }

  private async newestMachineKeyBlob(id: string, mkEpoch: number): Promise<Bytes | null> {
    try {
      await this.deps.keyring.refresh();
    } catch {
      // the cached copy
    }
    return this.deps.machineKeyBytes(id, mkEpoch);
  }

  /** Hand `mk` to the agent (`deliver.ts`); a re-encryption that could only go by mailbox is noted, pinned to this very key, to ask again. */
  async handOver(id: string, mkEpoch: number, ukEpoch: number, mk: Uint8Array, courier: MachineKeyCourier, reencrypt: boolean): Promise<DeliveryResult> {
    this.deps.assertNotForked();
    // An isolated host is handed no key at all (§3.8): its identity may be someone else's now. It gets one with its next renewal.
    if (this.deps.isolated(id)) return { via: "refused", status: 0, message: "isolated: renew its identity key on the device first", code: "isolated" };
    const result = await deliverMachineKey(this.guarded(courier), id, mkEpoch, mk, reencrypt);
    if (result.via === "mailbox" && reencrypt) {
      // The mailbox carries no re-encryption request: ask again in the next channel.
      notePendingReencrypt(this.basics.account, { machine: id, mkEpoch, ukEpoch, mkHash: hex(await machineKeyCommit(this.basics.account, id, mkEpoch, mk)) });
      result.pending = true;
    }
    return result;
  }

  /**
   * Look at the mail: one look at a time, the page over (a push and a key
   * refresh at once would answer one key request twice); one asked for while
   * another runs is made once that one ends (once, however many ask: mail may
   * have come since it looked).
   */
  receiveMail(): Promise<number> {
    if (this.stopped) return Promise.resolve(0);
    if (!this.looking) {
      this.looking = this.lookAtMail().finally(() => {
        this.looking = null;
      });
      return this.looking;
    }
    this.nextLook ??= this.looking
      .catch(() => 0)
      .then(() => {
        this.nextLook = null;
        return this.receiveMail();
      });
    return this.nextLook;
  }

  private async lookAtMail(): Promise<number> {
    if (this.stopped || this.deps.standing() !== "active" || !this.basics.state || !this.deps.pinned()) return 0;
    const mail = await this.deps.api.mailbox(this.deps.token());
    // The account stopped while the hub answered (a sign-out, a wipe): nothing of it is taken, sent or acknowledged.
    if (this.stopped) return 0;
    if (!mail.length) {
      // Keys stored and not told of yet (a keyring read that failed), or missing from it: read for at any look at the mail.
      if (this.keyringGap()) this.owed++;
      await this.tell();
      return 0;
    }
    const hostKeyAhead = (m: { sender: string; epoch: number; sealed: Uint8Array }) => {
      try {
        return !this.basics.state!.admin(m.sender) || this.basics.state!.machineKeyEpochs(decodeHostKeyMail(m.sealed).host) <= m.epoch;
      } catch {
        return false;
      }
    };
    if (
      mail.some(
        (m) =>
          (m.purpose === MAIL_USER_KEY && (!this.basics.state!.admin(m.sender) || this.basics.state!.userKeyEpochs() <= m.epoch)) ||
          (m.purpose === MAIL_HOST_KEY && hostKeyAhead(m)) ||
          (m.purpose === MAIL_KEY_REQUEST && !this.basics.state!.device(m.sender)),
      )
    ) {
      // A sender, or an epoch, this view does not know yet may be one it is behind on.
      await this.deps.sync();
      if (this.stopped) return 0;
    }
    const state = this.basics.state!;
    let fresh = 0;
    const asking = new Map<string, Set<number>>();
    /** Devices that are not admins asking for the hosts' machine keys (chain v3): answered with those, never a user key. */
    const askingHostKeys = new Set<string>();
    // An acknowledgement the hub does not take holds up neither the rest of the mail nor the word of what it stored:
    // that mail comes again (held already then, it is only acknowledged), and the failure is thrown once all is done.
    const unacked: unknown[] = [];
    // Nothing acknowledged once the account stopped: what was not taken comes again.
    const ack = (id: string) =>
      (this.stopped ? Promise.resolve(false) : this.deps.api.ackMail(this.deps.token(), id)).then(
        () => true,
        (error: unknown) => {
          unacked.push(error);
          return false;
        },
      );
    /** The key requests in this batch, by who asked, each with whether the hub took its acknowledgement. */
    const requests = new Map<string, { id: string; acked: boolean }[]>();
    try {
      for (const m of mail) {
        if (this.stopped) break;
        if (m.purpose === MAIL_KEY_REQUEST) {
          // Answered already, when the hub did not take its acknowledgement: only acknowledged now.
          if (this.answered.get(m.id)?.done) {
            if (await ack(m.id)) this.answered.delete(m.id);
            continue;
          }
          const peer = state.device(m.sender);
          let answers = false;
          if (m.sender !== this.basics.deviceId && peer?.admin) {
            // Another current full device lacks a user key epoch this one holds:
            // it gets every epoch held (to its chain key), once per batch.
            if (await this.deps.vault.has(m.epoch)) {
              asking.set(m.sender, (asking.get(m.sender) ?? new Set<number>()).add(m.epoch));
              answers = true;
            }
          } else if (m.sender !== this.basics.deviceId && peer && this.deps.isAdmin()) {
            // A device that does not manage the account (§3.3) — a host's
            // device role too (S1-4: the local install): only the hosts'
            // machine keys, once per batch.
            askingHostKeys.add(m.sender);
            answers = true;
          }
          const acked = await ack(m.id);
          if (answers) requests.set(m.sender, [...(requests.get(m.sender) ?? []), { id: m.id, acked }]);
        } else if (m.purpose === MAIL_HOST_KEY) {
          // A host's machine key epoch an admin sealed for this device: from a
          // current admin, for this device, exactly the key the chain committed
          // for that host and epoch (`openHostKey`) — else dropped.
          try {
            const { host, sealed } = decodeHostKeyMail(m.sealed);
            const raw = await openHostKey(this.deps.noiseKeys(), this.basics.deviceId, state, { account: this.basics.account, sender: m.sender, recipient: this.basics.deviceId, host, epoch: m.epoch }, sealed);
            try {
              if (!this.stopped && (await this.deps.hostKeys.put(host, m.epoch, raw))) fresh++;
            } finally {
              raw.fill(0);
            }
          } catch (error) {
            if (!(error instanceof WrapError) && !(error instanceof DecodeError)) throw error;
            console.warn(`cloud account: dropped a host key mailed by ${m.sender}: ${error.message}`);
          }
          await ack(m.id);
        } else if (m.purpose === MAIL_USER_KEY) {
          const ctx = { purpose: "userKey" as const, account: this.basics.account, sender: m.sender, recipient: this.basics.deviceId, epoch: m.epoch };
          try {
            const raw = await openUserKey(this.deps.noiseKeys(), this.basics.deviceId, state, ctx, m.sealed);
            try {
              if (!this.stopped && (await this.deps.vault.put(m.epoch, raw))) fresh++;
            } finally {
              raw.fill(0);
            }
          } catch (error) {
            if (!(error instanceof WrapError)) throw error;
            console.warn(`cloud account: dropped a key mailed by ${m.sender}: ${error.message}`);
          }
          await ack(m.id);
        } else if (m.purpose === MAIL_PAIRING) {
          // A pairing delivery is for a device pairing (again): stale here.
          if (!this.deps.pairing()) await ack(m.id);
        } else {
          // A purpose this device does not handle (a machine key, or a newer
          // kind — `knownMailPurpose` is false): it would sit in the mailbox
          // for good, filling it, so it is acknowledged unread (M2 re-review;
          // relay-and-plans §6).
          await ack(m.id);
        }
      }
      for (const [id, wanted] of asking) {
        if (this.stopped) break;
        // A user key goes to a current admin only (chain v3 §3.3: never to a host or a plain device).
        const peer = this.basics.state!.admin(id);
        if (!peer) continue;
        // The epochs it asked for first, then the rest newest first: past the
        // hub's mail rate, what it needs still arrives (the review of the M2
        // re-review fixes, N5: oldest first, the asked-for epoch could be the
        // one the rate cut off). Those sent for these requests already, not again.
        await this.answer(
          requests.get(id) ?? [],
          (skip, sent) => this.deps.vault.withAllRaw((keys) => this.mailUserKeys(id, peer.info.dhKey, requestedFirst(keys.filter((k) => !skip.has(`${k.epoch}`)), wanted), (epoch) => sent(`${epoch}`))),
          `${id} the user keys it asked for`,
        );
      }
      // The hosts' keys the same way: those that went for these requests already, not again.
      for (const id of askingHostKeys) if (!this.stopped) await this.answer(requests.get(id) ?? [], (skip, sent) => this.deps.answerHostKeyRequest(id, skip, sent), `${id} the machine keys it asked for`);
    } finally {
      // What was stored is told, whatever failed after it.
      this.owed += fresh + (this.keyringGap() ? 1 : 0);
      await this.tell();
    }
    if (unacked.length) throw unacked[0];
    return fresh;
  }
}
