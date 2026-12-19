/**
 * When the composer's *local* queue may hand its next message to the server.
 *
 * # Why there are two queues at all
 *
 * The server has a real queue now: a message POSTed at a busy session is
 * accepted, held by the resident and run when the turn ends, and it shows up in
 * `resident.queuedMessages` while it waits. So the local queue is no longer
 * where messages wait — it is only where they wait *for this tab*, in the
 * cases the server cannot help with:
 *
 * - an upload is still in flight, so there is nothing to POST yet;
 * - a one-shot Codex process is still running, because Codex has no resident
 *   or server-side queue;
 * - a send failed, and the rest of the queue is paused so the user can look at
 *   the failure before the next one goes in after it;
 * - a send got no answer at all, and the message waits as `unknown` until
 *   the server says whether it arrived (`send-receipts.ts`).
 *
 * Everything else goes straight out over the wire.
 *
 * # Why this is a function
 *
 * The drain used to be edge-triggered: an effect compared `canSend` against its
 * previous value and dispatched on the false→true transition. That was right
 * when a busy session really did answer `canSend: false`, and became a
 * permanent stall the day the resident started accepting messages while busy —
 * `canSend` is simply true now, the edge never arrives, and a queued message
 * sat there until someone pressed ▶. Level-triggered has no such failure mode:
 * whenever the conditions hold, the next message goes.
 *
 * The cost of level-triggering is that "already sending" has to be part of the
 * condition rather than implied by the edge, which is what every field below
 * the first two is for.
 */
export interface QueueDrainState {
  /** How many messages this tab is holding. */
  queued: number;
  /** The feed's verdict on whether the session will take a message. */
  canSend: boolean;
  /**
   * The server's own record says the last injection failed.
   *
   * The queue pauses so the failure can be read before the next message lands
   * on top of it.
   */
  failed: boolean;
  /**
   * This tab's last POST failed — refused, or never arrived.
   *
   * Load-bearing in a way the edge-triggered version never had to be. A send
   * that fails puts its message back at the head of the queue, and a
   * level-triggered drain would find the same conditions one render later and
   * send it again, forever, as fast as the network allows. So a failure stops
   * the drain and the ▶ button is what resumes it — the same "look at it
   * first" rule `failed` encodes, for the half of the failures the server
   * never hears about.
   */
  sendFailed: boolean;
  /** A send is in flight. Dispatching now would reorder the queue. */
  sending: boolean;
  /**
   * The head of the queue is not a message the drain may send: one already in
   * flight, one whose send got no answer (`unknown`), or one the user has to
   * decide about (`unsent`, `failed`).
   *
   * The `unknown` case is the one this exists for. A send whose answer was lost
   * may well have arrived, so sending it again on the drain's own initiative is
   * exactly the duplicate idempotent sends were built to stop; and nothing
   * behind it goes either, because the order of a conversation is part of what
   * it says. See `send-receipts.ts`.
   */
  headBlocked?: boolean;
  /**
   * Nothing this tab holds may go now, whatever the session would take: a
   * question is waiting for its answer in its card — and the server takes a
   * message sent then as that answer, which the next queued one is not — or
   * the composer is shut (a copy, an agent that is gone).
   */
  held?: boolean;
}

/**
 * Whether a terminal injection outcome needs a human decision before the next
 * local message is sent.
 *
 * An interrupt is recorded as a failed injection for audit/history purposes,
 * but it is the user explicitly asking to abandon that turn. Treating it as an
 * ordinary failure strands the correction they queued while pressing Stop —
 * exactly the message that should run next.
 */
export function injectionFailurePausesQueue(
  injection: { state: string; interrupted: boolean } | null | undefined,
): boolean {
  return injection?.state === "failed" && !injection.interrupted;
}

/** The action the head of this tab's queue can take right now. */
export function localQueueHeadAction(input: {
  source: "claude" | "codex" | "agy" | "acp";
  canSend: boolean;
  injectionRunning: boolean;
  sending: boolean;
  steering: boolean;
  /** As [`QueueDrainState.held`]: ▶ is held as well as the drain. */
  held?: boolean;
}): "send" | "steer" | null {
  if (input.sending || input.steering || input.held) return null;
  if (input.canSend) return "send";
  // Claude's busy messages have already crossed the wire into its resident
  // queue and are rendered by ServerQueue. A one-shot Codex run is the sole
  // case where a message is still local while a turn can be abandoned for it.
  if (input.source === "codex" && input.injectionRunning) return "steer";
  return null;
}

/** Whether the head of the local queue should be dispatched right now. */
export function shouldDrainQueue(state: QueueDrainState): boolean {
  return (
    state.queued > 0 &&
    state.canSend &&
    !state.failed &&
    !state.sendFailed &&
    !state.sending &&
    !state.headBlocked &&
    !state.held
  );
}

/** What the composer is up against, for [`composerSendGates`]. */
export interface ComposerSendInput {
  /** The agent is blocked on a question, so a message sent now is its answer (`composerAnswersQuestion`). */
  answering: boolean;
  /** That question has a card, and its answer belongs there (`questionHoldsSend`). */
  questionPending: boolean;
  /** The composer is shut: a copy, an agent that is gone. */
  shut: boolean;
  /** The state on screen is the session's as it is now (`FeedView.stateLive`). */
  live: boolean;
  /** Whether the session's ACP agent is still there is not known (`acpAgentPresence`). */
  agentUnknown: boolean;
  /** The session takes a message (`canSend`, the machine's own state in). */
  canSend: boolean;
}

export interface ComposerSendGates {
  /** The state, or the agent, is not known as it is now: nothing acts on it for the reader. */
  unsure: boolean;
  /** Nothing this tab has queued may go, by the drain or ▶ ([`QueueDrainState.held`]). */
  held: boolean;
  /** A message typed now is the answer to the question the agent is blocked on. */
  sendsAnswer: boolean;
  /** Whether a message typed now goes straight out, with `queued` held ahead of it; else it joins them, `saved`. */
  typedGoesNow: (queued: number) => boolean;
}

/**
 * When the composer's messages go, and as what.
 *
 * Asked a question, the agent takes the next message as its answer — so what
 * this tab queued before it was asked stays queued, whether the question has a
 * card or not (one with no `tool_use` id has none, nor has a resident that
 * only says it is `asking`). A question with no card is answered from here:
 * what is typed then goes now, as the answer, past the queue held behind it,
 * which drains in its order once the question is settled. One with a card is
 * answered there, and nothing typed here goes.
 *
 * A state not known as it is now (a copy read back from the device, a page
 * just shown again, a socket that dropped) or an ACP agent not known to be
 * there yet (`acpAgentPresence`) is acted on by nobody: the queue waits, and a message
 * typed then joins it, `saved`, for the drain to send once it is.
 */
export function composerSendGates(input: ComposerSendInput): ComposerSendGates {
  const unsure = !input.live || input.agentUnknown;
  const sendsAnswer = input.answering && !input.questionPending && input.canSend && !input.shut && !unsure;
  return {
    unsure,
    held: input.answering || input.shut || unsure,
    sendsAnswer,
    typedGoesNow: (queued) => (queued === 0 ? input.canSend && !input.questionPending && !input.shut && !unsure : sendsAnswer),
  };
}
