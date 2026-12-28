/*
 * Waiting for the hub through a break: a phone locks itself after half a
 * minute, a page in the background is frozen, a network comes and goes. What
 * was asked is asked again, less and less often — and at once as the page is
 * back ({@link onPageResume}), not at the end of a wait begun before.
 */
import { onPageResume } from "@/lib/page-resume";
import { HubApiError, hubErrorKind, isNetworkError } from "./api";

/** The page this runs on: `onBack` is told as somebody looks at it again, or the network is back (tests give their own). */
export interface ThisPage {
  onBack(fn: () => void): () => void;
}
export const thisPage: ThisPage = { onBack: onPageResume };

/** Whether `error` may pass by itself: the hub was not reached, is unwell, or holds this device back for a while. */
export function mayPass(error: unknown): boolean {
  const kind = hubErrorKind(error);
  return isNetworkError(error) || kind === "unavailable" || kind === "rate";
}

/** How long the hub said to be left alone, if it did. */
export const heldFor = (error: unknown): number => (error instanceof HubApiError ? (error.retryAfterMs ?? 0) : 0);

/** `every` ms, twice that after each miss in a row but the first, up to `most`. */
export const spaced = (every: number, misses: number, most: number): number => Math.max(every, Math.min(most, every * 2 ** Math.min(Math.max(0, misses - 1), 30)));

/** A wait between two tries that {@link wake} ends — but none sooner than the hub said (`held`). */
export class Pauses {
  private woken = false;
  private hurry: ((held: boolean) => void) | null = null;

  /** The page is back: the wait under way ends, or the next one is not begun. */
  wake(): void {
    this.woken = true;
    this.hurry?.(true);
  }

  /** Nothing is asked after this wait: it ends now. */
  end(): void {
    this.hurry?.(false);
  }

  pause(ms: number, held = 0): Promise<void> {
    const from = Date.now();
    return new Promise((resolve) => {
      let timer: ReturnType<typeof setTimeout> | undefined;
      const until = (length: number) => {
        clearTimeout(timer);
        // (The clock may be put back meanwhile: no wait is longer for it.)
        const left = length - Math.max(0, Date.now() - from);
        if (left <= 0) done();
        else timer = setTimeout(done, left);
      };
      const done = () => {
        clearTimeout(timer);
        this.woken = false;
        this.hurry = null;
        resolve();
      };
      this.hurry = (heed) => until(heed ? held : 0);
      until(this.woken ? held : Math.max(ms, held));
    });
  }
}

/** A request out for this long is not answered any more: its connection went with the network, which a browser may take minutes to say. */
export const ANSWER_MS = 15_000;
/** One out for this long as the page comes back was most likely asked before it went. */
const STALE_MS = 2_000;
/** A try that took this long to fail is said at once; others once they are two in a row ({@link worthSaying}). */
const SAY_MS = 5_000;

/** Whether the last of `misses` in a row, asked at `askedMs`, is one to tell the person of. */
export const worthSaying = (misses: number, askedMs: number): boolean => misses > 1 || Date.now() - askedMs >= SAY_MS;

/**
 * Requests that are asked again if no answer comes: each is given up after
 * {@link ANSWER_MS}, or as the page is back ({@link cut}) — at once, or, for
 * one that is better not asked twice, if its answer is not there `spareMs`
 * later: it may have come while the page slept.
 */
export class Answers {
  private readonly out = new Set<{ back: () => void; none: () => void }>();
  private ended = false;

  constructor(private readonly spareMs = 0) {}

  in<T>(request: Promise<T>): Promise<T> {
    const from = Date.now();
    return new Promise((resolve, reject) => {
      let timer: ReturnType<typeof setTimeout>;
      let spared = false;
      const settled = () => {
        clearTimeout(timer);
        this.out.delete(asked);
      };
      const asked = {
        // As the browser says it: what it means for whoever asked is the same.
        none: () => {
          settled();
          reject(new TypeError("Network request failed: no answer came in time"));
        },
        back: () => {
          const ms = Date.now() - from;
          if (spared || (ms >= 0 && ms < STALE_MS)) return;
          if (!this.spareMs) return asked.none();
          spared = true;
          clearTimeout(timer);
          timer = setTimeout(asked.none, this.spareMs);
        },
      };
      this.out.add(asked);
      // Later than it was set for: the page slept, and is back.
      timer = setTimeout(() => (Date.now() - from < ANSWER_MS + STALE_MS || spared ? asked.none() : asked.back()), ANSWER_MS);
      request.then(
        (value) => (settled(), resolve(value)),
        (error: unknown) => (settled(), reject(error)),
      );
      if (this.ended) asked.none();
    });
  }

  /** The page is back. */
  cut(): void {
    for (const asked of [...this.out]) asked.back();
  }

  /** Nobody waits for an answer any more: what is out is given up, and whatever comes after it. */
  end(): void {
    this.ended = true;
    for (const asked of [...this.out]) asked.none();
  }
}

export interface Trying {
  /** The first wait between two tries, and the longest. */
  everyMs: number;
  mostMs: number;
  /** Past this long, given up: the last error is thrown. */
  forMs?: number;
  page?: ThisPage;
  /** Asking twice costs something: {@link Answers}. */
  spareMs?: number;
  /** Given up as it aborts, which nobody hears of but the caller; a request that is out then is heard to its end. */
  signal?: AbortSignal;
  onMiss?: (error: unknown) => void;
}

/** `call`, again and again while what stops it may pass ({@link mayPass}), or no answer comes ({@link Answers}). Rejects with what does not. */
export async function keepTrying<T>(call: () => Promise<T>, { everyMs, mostMs, forMs = Number.POSITIVE_INFINITY, page = thisPage, spareMs, signal, onMiss }: Trying): Promise<T> {
  const from = Date.now();
  const pauses = new Pauses();
  const answers = new Answers(spareMs);
  const off = page.onBack(() => {
    answers.cut();
    pauses.wake();
  });
  const end = () => pauses.end();
  signal?.addEventListener("abort", end);
  try {
    for (let misses = 1; ; misses++) {
      try {
        return await answers.in(call());
      } catch (error) {
        if (signal?.aborted || !mayPass(error) || Date.now() - from >= forMs) throw error;
        onMiss?.(error);
        await pauses.pause(spaced(everyMs, misses, mostMs), heldFor(error));
        if (signal?.aborted) throw error;
      }
    }
  } finally {
    off();
    signal?.removeEventListener("abort", end);
  }
}

/**
 * What the hub is still to be told before this page lets something go, in the
 * order given: each is told until the hub heard it (or refused it), however
 * long the network is away, for as long as the page lives.
 */
export class Errands {
  private queue: Promise<void> = Promise.resolve();
  private away = false;
  private readonly waiting = new Set<() => void>();

  constructor(private readonly trying: Omit<Trying, "signal" | "onMiss">) {}

  /** Resolves once `call` went through or was refused, or as soon as the hub is not reached: nobody waits for that. */
  run(call: () => Promise<unknown>): Promise<void> {
    const onMiss = (error: unknown) => {
      console.warn("cloud: the hub is not told yet:", error);
      this.away = true;
      for (const go of [...this.waiting]) go();
      this.waiting.clear();
    };
    const told = this.queue
      .then(() => keepTrying(call, { ...this.trying, onMiss }))
      .then(
        () => undefined,
        (error: unknown) => console.warn("cloud: the hub was not told:", error),
      )
      .then(() => {
        this.away = false;
      });
    this.queue = told;
    if (this.away) return Promise.resolve();
    return new Promise((resolve) => {
      this.waiting.add(resolve);
      void told.then(() => {
        this.waiting.delete(resolve);
        resolve();
      });
    });
  }
}
