/*
 * Which registrations a page keeps to itself while this browser shows a join
 * code (`join-offer.ts`). The phone that scans it registers as any new device
 * does, and every full device of the account hears of it — "a new device
 * signed in to your account" (`features/cloud/plan.tsx`). On the device that
 * shows the code that would be the same phone said twice, the second time as a
 * stranger. So there, and there only:
 *
 * - from the code being out, a registration is held back until the hub was
 *   asked where the code stands (at once as one is heard of): it names the
 *   device that used it;
 * - that one device is not said again; any other is said then;
 * - the code given up before it settled, what was held back is said.
 *
 * One browser is one device, whichever tab shows the code, so its other pages
 * on the account are told (a `BroadcastChannel`: device ids, never the code).
 * They take each word for {@link WORD_MS}: a tab that shows a code and dies
 * leaves nothing held back for longer.
 */

/** How long another tab's word holds: past the minute a browser slows the timers of a tab in the background to. */
export const WORD_MS = 90_000;
/** After this many answers missed in a row, nothing is held back for want of one. */
const MISSES = 3;
const CHANNEL = "rh.hub.join";

interface Word {
  account: string;
  /** A code is out. */
  out: boolean;
  /** The registrations the hub's last answer already covers: none of them but {@link hidden} is the code's. */
  judged: string[];
  hidden: string[];
  /** One that is hidden no more. */
  released: string | null;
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

export class JoinGuard {
  private out = false;
  private judged = new Set<string>();
  private misses = 0;
  /** The devices that used a code shown here: never said as strangers on this browser while the page is open. */
  private readonly hidden = new Set<string>();
  /** The last word of another tab showing a code. */
  private theirs: { word: Word; timer: ReturnType<typeof setTimeout> } | null = null;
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
      if (word?.account !== this.account || !Array.isArray(word.judged) || !Array.isArray(word.hidden)) return;
      if (this.theirs) clearTimeout(this.theirs.timer);
      for (const device of word.hidden) if (typeof device === "string") this.hidden.add(device);
      if (word.released) this.hidden.delete(word.released);
      this.theirs = null;
      if (word.out) {
        const timer = setTimeout(() => {
          this.theirs = null;
          this.changed();
        }, WORD_MS);
        (timer as { unref?: () => void }).unref?.();
        this.theirs = { word: word as Word, timer };
      }
      this.changed();
    });
  }

  close(): void {
    this.channel?.close();
    this.channel = null;
    if (this.theirs) clearTimeout(this.theirs.timer);
    this.theirs = null;
  }

  /** A code is out: what registers from now on may be the phone it is for. */
  begin(): void {
    this.out = true;
    this.misses = 0;
    this.judged = new Set(this.known());
    this.tell();
  }

  /** The hub is asked where the code stands; what its answer covers is what was heard of by now. */
  asking(): string[] {
    return this.known();
  }

  /** The hub's answer to {@link asking}: `device` used the code (`null`: none yet), and nobody else of `covered`. */
  answered(covered: readonly string[], device: string | null): void {
    if (!this.out) return;
    this.misses = 0;
    for (const id of covered) this.judged.add(id);
    if (device !== null) this.hidden.add(device);
    this.tell();
  }

  /** No answer came. */
  missed(): void {
    if (!this.out || ++this.misses < MISSES) return;
    for (const id of this.known()) this.judged.add(id);
    this.tell();
  }

  /** The code is over. `release`: the device that used it was left where it was, waiting: said like any other from now on. */
  end(release: string | null = null): void {
    if (release !== null) this.hidden.delete(release);
    if (!this.out && release === null) return;
    this.out = false;
    this.tell(release);
  }

  /** Whether `device`'s registration is not to be said (now). */
  hides(device: string): boolean {
    if (this.hidden.has(device)) return true;
    if (this.out && !this.judged.has(device)) return true;
    return this.theirs !== null && !this.theirs.word.judged.includes(device);
  }

  private tell(released: string | null = null): void {
    const word: Word = { account: this.account, out: this.out, judged: [...this.judged], hidden: [...this.hidden], released };
    try {
      this.channel?.postMessage(word);
    } catch {
      // the other tabs say it as they would any other
    }
    this.changed();
  }
}
