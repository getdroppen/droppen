/*
 * Which registrations a page keeps to itself while this browser shows a join
 * code (`join-offer.ts`). The phone that scans it registers as any new device
 * does, and every full device of the account hears of it — "a new device
 * signed in to your account" (`features/cloud/plan.tsx`). On the device that
 * shows the code that would be the same phone said twice, the second time as a
 * stranger. So there, and there only, each code out ({@link JoinHold}) holds
 * back:
 *
 * - what registers, until the hub was asked where the code stands (at once as
 *   one is heard of): it names the device that used it;
 * - that one device, until the code is settled; any other is said then.
 *
 * A code is settled once its device is in the account or was turned away: that
 * device is not said again while the page is open. A code that ends any other
 * way — given up with the hub out of reach — holds nothing back any more, and
 * its device is said like any that waits.
 *
 * One browser is one device, whichever tab shows the code, so its other pages
 * on the account are told (a `BroadcastChannel`: device ids, never the code).
 * They keep each tab's word apart, and only for {@link WORD_MS}: a tab that
 * dies leaves nothing held back for longer, not even its own phone, and one
 * that is done says nothing for another.
 */

/** How long another tab's word holds: past the minute a browser slows the timers of a tab in the background to. */
export const WORD_MS = 90_000;
/** After this many answers missed in a row, nothing is held back for want of one. */
const MISSES = 3;
const CHANNEL = "rh.hub.join";

/** What one code holds back. */
export interface JoinHold {
  /** Whether registrations nobody judged yet are held back too: not once the code is being taken back. */
  open: boolean;
  /** The registrations the hub's last answer already covers: none of them but {@link device} is the code's. */
  judged: Set<string>;
  /** The device that used the code. */
  device: string | null;
  misses: number;
}

interface Word {
  account: string;
  /** Which tab says it. */
  from: string;
  /** Its codes out: none, once it is done with them. */
  holds: { open: boolean; judged: string[]; device: string | null }[];
  /** The devices of its codes that are settled. */
  settled: string[];
}

type Channel = Pick<BroadcastChannel, "postMessage" | "addEventListener" | "close">;

function openChannel(): Channel | null {
  try {
    const channel = typeof BroadcastChannel === "function" ? new BroadcastChannel(CHANNEL) : null;
    (channel as { unref?: () => void } | null)?.unref?.();
    return channel;
  } catch {
    return null;
  }
}

const strings = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x) => typeof x === "string") : []);

export class JoinGuard {
  private readonly holds = new Set<JoinHold>();
  private readonly settled = new Set<string>();
  /** The last word of each other tab with a code out. */
  private readonly theirs = new Map<string, { holds: Word["holds"]; timer: ReturnType<typeof setTimeout> }>();
  private readonly me = Array.from(crypto.getRandomValues(new Uint8Array(8)), (b) => b.toString(16).padStart(2, "0")).join("");
  private channel: Channel | null = null;

  constructor(
    private readonly account: string,
    /** The registrations heard of so far. */
    private readonly known: () => string[],
    /** What {@link hides} says may have changed. */
    private readonly changed: () => void,
  ) {}

  /** Hear this browser's other tabs (once). */
  listen(channel: Channel | null = openChannel()): void {
    if (this.channel || !channel) return;
    this.channel = channel;
    channel.addEventListener("message", (event) => {
      const word = (event as MessageEvent).data as Partial<Word> | null;
      if (word?.account !== this.account || typeof word.from !== "string" || !Array.isArray(word.holds)) return;
      for (const device of strings(word.settled)) this.settled.add(device);
      this.forget(word.from);
      if (word.holds.length) {
        const { from } = word;
        const timer = setTimeout(() => {
          this.forget(from);
          this.changed();
        }, WORD_MS);
        (timer as { unref?: () => void }).unref?.();
        const holds = word.holds.map((h) => ({ open: h.open === true, judged: strings(h.judged), device: typeof h.device === "string" ? h.device : null }));
        this.theirs.set(from, { holds, timer });
      }
      this.changed();
    });
  }

  private forget(from: string): void {
    const had = this.theirs.get(from);
    if (had) clearTimeout(had.timer);
    this.theirs.delete(from);
  }

  close(): void {
    this.channel?.close();
    this.channel = null;
    for (const from of [...this.theirs.keys()]) this.forget(from);
  }

  /** A code is out: what registers from now on may be the phone it is for. */
  begin(): JoinHold {
    const hold: JoinHold = { open: true, judged: new Set(this.known()), device: null, misses: 0 };
    this.holds.add(hold);
    this.tell();
    return hold;
  }

  /** The hub is asked where the code stands; what its answer covers is what was heard of by now. */
  asking(): string[] {
    return this.known();
  }

  /** The hub's answer to {@link asking}: `device` used the code (`null`: none yet), and nobody else of `covered`. */
  answered(hold: JoinHold, covered: readonly string[], device: string | null): void {
    if (!this.holds.has(hold)) return;
    hold.misses = 0;
    for (const id of covered) hold.judged.add(id);
    if (device !== null) hold.device = device;
    this.tell();
  }

  /** No answer came. */
  missed(hold: JoinHold): void {
    if (!this.holds.has(hold) || ++hold.misses < MISSES) return;
    for (const id of this.known()) hold.judged.add(id);
    this.tell();
  }

  /** The code is being taken back: only its own device waits to hear how that went ({@link end}). */
  leave(hold: JoinHold): void {
    if (!this.holds.has(hold)) return;
    hold.open = false;
    this.tell();
  }

  /** The code is over. `settled`: its device is in the account, or was turned away; else it waits like any other, and is said as one. */
  end(hold: JoinHold, settled: boolean): void {
    if (!this.holds.delete(hold)) return;
    if (settled && hold.device !== null) this.settled.add(hold.device);
    this.tell();
  }

  /** Whether `device`'s registration is not to be said (now). */
  hides(device: string): boolean {
    if (this.settled.has(device)) return true;
    for (const hold of this.holds) if (hold.device === device || (hold.open && !hold.judged.has(device))) return true;
    for (const { holds } of this.theirs.values()) for (const hold of holds) if (hold.device === device || (hold.open && !hold.judged.includes(device))) return true;
    return false;
  }

  private tell(): void {
    const word: Word = {
      account: this.account,
      from: this.me,
      holds: [...this.holds].map((h) => ({ open: h.open, judged: [...h.judged], device: h.device })),
      settled: [...this.settled],
    };
    try {
      this.channel?.postMessage(word);
    } catch {
      // the other tabs say it as they would any other
    }
    this.changed();
  }
}
