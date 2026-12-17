import type { components } from "@/api/schema";

type Item = Pick<components["schemas"]["TranscriptItem"], "role" | "kind" | "text">;
type Queued = components["schemas"]["QueuedMessage"];
type Receipt = components["schemas"]["MessageReceipt"];
type ReceiptStatus = components["schemas"]["ReceiptStatus"];

/**
 * How many transcript items may arrive after a message was handed to the agent
 * before its preview stops waiting for an echo.
 *
 * A message steered into a running claude turn can be folded into that turn:
 * answered, with no `user` line of its own ever written. Its receipt says it was
 * handed over, so after a few items of somebody's turn without it, the preview
 * has said everything it can.
 */
export const ECHO_GRACE_ITEMS = 3;
const QUEUE_PREVIEW_CHARS = 200;
let receiptSequence = 0;
/** Display-only identity, including on non-secure LAN HTTP origins. */
export const nextDeliveryId = (): string => `local:${++receiptSequence}`;
export interface DeliveryFrame {
  items: readonly Item[];
  startIndex: number;
  totalItems: number;
  queue: readonly Queued[];
  /** What the server says became of named messages; absent from an older server. */
  receipts?: readonly Receipt[];
  /**
   * Whether server-queue rows this tab did not send become previews when they
   * leave the queue. Codex's transcript lags its acknowledgement, so it wants
   * them; claude's does not, and a claude message folded into a running turn
   * would never be echoed. Defaults to `true`. Only a row a receipt names is
   * taken on; see {@link reconcileDeliveries}.
   */
  adoptQueue?: boolean;
}
export interface DeliveryPreview {
  id: string;
  text: string;
  after: number;
  sending: boolean;
  queueId?: string;
  /** Queue payloads contain only the first 200 Unicode code points. */
  truncated?: boolean;
  echoed?: boolean;
  dropped?: boolean;
  attachments?: number;
  /** The id this tab sent it under; what its server receipt is found by. */
  clientMessageId?: string;
  /** What the server says became of it, once it has said. */
  receipt?: ReceiptStatus;
  /** The transcript length when it was handed to the agent and left the queue. */
  sentAt?: number;
  /** Whether this entry has been observed in `frame.queue`. */
  seenInQueue?: boolean;
  /** The transcript length when a previously queued entry left `frame.queue`. */
  leftQueueAt?: number;
  /** The whole message, for putting it back in the queue if the server drops it. */
  resend?: { text: string; images?: string[]; files?: string[] };
}
export interface DeliveryState {
  entries: DeliveryPreview[];
  claimed: number[];
  total: number;
}
export const emptyDeliveryState = (total: number): DeliveryState => ({ entries: [], claimed: [], total });

function stripTrailingEllipsis(text: string): string {
  return text.endsWith("…") ? text.slice(0, -1) : text;
}

function queuedMatchesLocal(localText: string, queuedText: string): boolean {
  const localChars = Array.from(localText);
  if (localChars.slice(0, QUEUE_PREVIEW_CHARS).join("") === queuedText) return true;
  if (!queuedText.endsWith("…")) return false;
  const prefix = Array.from(stripTrailingEllipsis(queuedText));
  if (prefix.length < QUEUE_PREVIEW_CHARS - 1 || prefix.length > QUEUE_PREVIEW_CHARS) return false;
  return localChars.length > prefix.length && localChars.slice(0, prefix.length).join("") === prefix.join("");
}

function matches(entry: DeliveryPreview, text: string): boolean {
  const actual = text.trim();
  const expected = entry.text.trim();
  if (!entry.truncated) return actual === expected;
  if (actual.startsWith(expected)) return true;
  if (expected.endsWith("…")) {
    const stem = stripTrailingEllipsis(expected);
    if (stem.length > 0 && actual.startsWith(stem)) return true;
  }
  return false;
}

/** One transcript row can acknowledge only one send, and never a send made later. */
export function reconcileDeliveries(state: DeliveryState, frame: DeliveryFrame): DeliveryState {
  const entries = state.entries.map((entry) => ({ ...entry }));
  const claimed = new Set(state.claimed);
  const listed = (queueId: string | undefined) => queueId !== undefined && frame.queue.some((queued) => queued.id === queueId);
  // A receipt is the server's word, so it outranks every guess below: it names
  // the queue row exactly, and says whether the agent has the message yet.
  // This tab's own are found by the id it sent them under, a row it took on
  // by the queue id.
  for (const entry of entries) {
    const receipt = frame.receipts?.find((candidate) => entry.clientMessageId
      ? candidate.clientMessageId === entry.clientMessageId
      : entry.queueId !== undefined && candidate.qid === entry.queueId);
    if (!receipt) continue;
    entry.receipt = receipt.status;
    entry.sending = false;
    if (receipt.qid && !entry.queueId) entry.queueId = receipt.qid;
    if (receipt.status === "sent" && entry.sentAt === undefined && !listed(entry.queueId)) entry.sentAt = frame.totalItems;
    // Withdrawn from another tab's queue panel, or lost, and nothing here to
    // put back in the queue: whoever sent it is told, and here it is gone.
    if (receipt.status === "failed" && !entry.resend) entry.dropped = true;
  }
  for (const queued of frame.queue) {
    const existing = entries.find((entry) => entry.queueId === queued.id);
    if (existing) {
      existing.seenInQueue = true;
      existing.leftQueueAt = undefined;
      continue;
    }
    const local = entries.find((entry) => !entry.queueId && !entry.echoed && !entry.dropped
      && queuedMatchesLocal(entry.text, queued.text));
    if (local) {
      local.queueId = queued.id;
      local.seenInQueue = true;
      local.leftQueueAt = undefined;
      continue;
    }
    // A row this tab did not send is taken on only with a receipt to follow.
    // One nobody named (another session's message over the agent bus) leaves
    // the queue the same way whether the agent took it or its sender withdrew
    // it, and a preview of it would wait for an echo that may never come. The
    // queue shows it while it waits, the transcript once it runs.
    const named = frame.receipts?.find((receipt) => receipt.qid === queued.id);
    if (named && frame.adoptQueue !== false) entries.push({ id: `queue:${queued.id}`, queueId: queued.id, text: queued.text,
      truncated: Array.from(queued.text).length >= QUEUE_PREVIEW_CHARS, after: state.total, sending: false, receipt: named.status,
      seenInQueue: true });
  }
  // Track when any previously queued entry leaves `frame.queue` so it cannot
  // linger forever if its receipt stays `"queued"` or expires (for example
  // after a server restart or against an older server).
  for (const entry of entries) {
    if (entry.echoed || entry.dropped) continue;
    if (listed(entry.queueId)) {
      entry.seenInQueue = true;
      entry.leftQueueAt = undefined;
    } else if (entry.seenInQueue && entry.leftQueueAt === undefined && !entry.sending && entry.receipt !== "failed") {
      entry.leftQueueAt = frame.totalItems;
    }
  }
  for (const entry of entries) {
    if (entry.echoed || entry.dropped) continue;
    const found = frame.items.findIndex((item, offset) => {
      const index = frame.startIndex + offset;
      return index >= entry.after && !claimed.has(index) && item.role === "user" && item.kind === "text" && matches(entry, item.text);
    });
    if (found >= 0) {
      entry.echoed = true;
      claimed.add(frame.startIndex + found);
    }
  }
  // Handed to the agent or departed from the server queue, and either the turn
  // has moved on without ever echoing it or the window no longer reaches back
  // to where its echo would be. Never clears entries still queued, still
  // sending, or explicitly marked failed (which offer retry/dismiss).
  for (const entry of entries) {
    if (entry.echoed || entry.dropped || entry.sending || entry.receipt === "failed" || listed(entry.queueId)) continue;
    const departedAt = entry.receipt === "sent" && entry.sentAt !== undefined
      ? entry.sentAt
      : entry.leftQueueAt;
    if (departedAt === undefined) continue;
    if (frame.totalItems - departedAt >= ECHO_GRACE_ITEMS || frame.startIndex > entry.after) entry.echoed = true;
  }
  // Keep a tombstone while an old queue frame still lists the message. Otherwise
  // a fast transcript / slow state frame would resurrect an already shown send.
  const remaining = entries.filter((entry) => !(entry.echoed || entry.dropped)
    || frame.queue.some((queued) => queued.id === entry.queueId));
  const earliest = Math.min(frame.totalItems, ...remaining.map((entry) => entry.after));
  return { entries: remaining, claimed: [...claimed].filter((index) => index >= earliest), total: Math.max(state.total, frame.totalItems) };
}

export function visibleDeliveries(state: DeliveryState, queue: readonly Queued[]): DeliveryPreview[] {
  return state.entries.filter((entry) => !entry.echoed && !entry.dropped
    && !queue.some((queued) => queued.id === entry.queueId));
}

export type DeliveryAction =
  | { type: "start"; entry: DeliveryPreview }
  | { type: "accepted"; id: string; queueId?: string }
  | { type: "failed" | "dismiss"; id: string }
  | { type: "drop"; queueId: string };

export function changeDelivery(state: DeliveryState, action: DeliveryAction): DeliveryState {
  if (action.type === "start") {
    // One preview per named message: a send whose answer was lost and that the
    // server later turned out to have is the same message, not a second one.
    const named = action.entry.clientMessageId;
    if (named && state.entries.some((entry) => entry.clientMessageId === named)) {
      return { ...state, entries: state.entries.map((entry) =>
        entry.clientMessageId === named ? { ...entry, ...action.entry, id: entry.id } : entry) };
    }
    return { ...state, entries: [...state.entries, action.entry] };
  }
  return { ...state, entries: state.entries.flatMap((entry) => {
    if (action.type === "drop") return [{ ...entry, dropped: entry.dropped || entry.queueId === action.queueId }];
    if (entry.id !== action.id) return [entry];
    if (action.type === "dismiss") return [];
    // If a network error raced an observed server queue, that queue remains the
    // authority. This is a display receipt, never permission to retry a send.
    if (action.type === "failed" && !entry.queueId) return [];
    if (action.type === "failed") return [{ ...entry, sending: false }];
    const named = action.type === "accepted" ? action.queueId : undefined;
    const queueId = named ?? entry.queueId;
    // Accepted under a queue id is the server saying it has it; an older server
    // names none, and the preview keeps saying only that it was sent.
    const receipt = entry.receipt ?? (named ? "queued" : undefined);
    return [{ ...entry, sending: false, ...(queueId ? { queueId } : {}), ...(receipt ? { receipt } : {}) }];
  }) };
}

function sameClaimed(a: readonly number[], b: readonly number[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

/**
 * Whether two delivery states hold the same previews and claimed echoes,
 * ignoring `total`. `total` advances on every transcript delta, so including
 * it in the subscribed snapshot would notify listeners — and force a second
 * synchronous commit before paint — on every frame even with no pending sends.
 */
function sameDeliveryVisible(a: DeliveryState, b: DeliveryState): boolean {
  if (a.entries.length !== b.entries.length || !sameClaimed(a.claimed, b.claimed)) return false;
  if (a.entries.length === 0) return true;
  return JSON.stringify(a.entries) === JSON.stringify(b.entries);
}

/** Shared by multiple panes and kept through a layout/route remount. Never sends. */
export function createDeliveryStore(total: number) {
  let seenTotal = total;
  let state = emptyDeliveryState(total);
  const listeners = new Set<() => void>();
  const publish = (next: DeliveryState) => {
    seenTotal = Math.max(seenTotal, next.total);
    if (sameDeliveryVisible(next, state)) return;
    state = next;
    listeners.forEach((listener) => listener());
  };
  return {
    getSnapshot: () => state,
    total: () => seenTotal,
    subscribe: (listener: () => void) => { listeners.add(listener); return () => { listeners.delete(listener); }; },
    change: (action: DeliveryAction) => publish(changeDelivery({ ...state, total: seenTotal }, action)),
    reconcile: (frame: DeliveryFrame) => {
      if (state.entries.length === 0 && state.claimed.length === 0 && frame.queue.length === 0) {
        seenTotal = Math.max(seenTotal, frame.totalItems);
        return;
      }
      publish(reconcileDeliveries({ ...state, total: seenTotal }, frame));
    },
    idle: () => !state.entries.length && !listeners.size,
  };
}
