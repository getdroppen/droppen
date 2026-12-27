/*
 * What this browser was before the person tapped Join (`join-phone.ts`): the
 * device it was in the account and what it noted under it, the sign-in it was
 * in (`life/v1`), and the session it kept. Joining writes over all of it, as
 * any sign-in does; wherever it then stops, the browser is put back as it was
 * — a device that was waiting to be added waits on, with its session — and
 * keeps nothing of the device that did not get in.
 *
 * Only what the join wrote is undone. Where another page of the browser signed
 * out or in meanwhile, that stands (`undoLife`).
 */
import type { KeyStore } from "@/lib/e2e";
import { type AccountLife, LIFE, lifeEnd, undoLife } from "./account/life";
import type { OpenableAccount } from "./account/session";
import { type AccountStorage, deviceKey, deviceNoteKeys, forgetDeviceIdIn, forgetIn, lostDeviceKey, lostWhyKey, readFrom, writeTo } from "./account-storage";
import { clearSession, type HubSession, loadSession, saveSession } from "./api";

/** An account the join opened, however far it got, and the sign-in it opened into: enough to undo it. */
export interface JoinOpened {
  account: OpenableAccount;
  life: AccountLife;
}

export class BeforeJoin {
  private constructor(
    private readonly account: string,
    private readonly store: KeyStore,
    private readonly storage: AccountStorage,
    /** The device this browser was, if any. */
    readonly device: string | null,
    /** The session it kept, of whatever account. */
    readonly session: HubSession | null,
    private readonly notes: readonly (readonly [key: string, value: string | null])[],
    private readonly life: unknown,
  ) {}

  /** As it is now, for `account`. */
  static async read(account: string, store: KeyStore, storage: AccountStorage): Promise<BeforeJoin> {
    const life = await store.get(LIFE);
    const device = readFrom(storage, deviceKey(account));
    const keys = [...deviceNoteKeys(storage, account, device), lostDeviceKey(account), lostWhyKey(account)];
    return new BeforeJoin(
      account,
      store,
      storage,
      device,
      loadSession(storage),
      keys.map((key) => [key, readFrom(storage, key)] as const),
      life,
    );
  }

  /** Put it back. `opened`: the accounts the join opened, stopped already. */
  async putBack(opened: readonly JoinOpened[]): Promise<void> {
    const now = await undoLife(this.store, new Set(opened.map((o) => o.life.id)), this.life);
    // Another sign-in's by now. To this account, the device noted is that one's; to another, the join's, which is nobody's any more.
    if (now === "since" && lifeEnd(await this.store.get(LIFE), { account: this.account }) !== "other") return;
    const joined = readFrom(this.storage, deviceKey(this.account));
    if (joined !== this.device) {
      if (joined !== null) forgetDeviceIdIn(this.storage, this.account, joined);
      for (const [key, value] of this.notes) value === null ? forgetIn(this.storage, key) : writeTo(this.storage, key, value);
    }
    const kept = loadSession(this.storage);
    if (!kept || !opened.some((o) => o.account.deviceId === kept.device)) return;
    // Signed out in another page meanwhile, it gets none back.
    if (this.session && now === "before") saveSession(this.session, this.storage);
    else clearSession(this.storage);
  }
}
