/*
 * What the transcript's rows share: the item type, the render style, and the
 * contexts a row reads from the view around it.
 */
import { createContext, useMemo } from "react";
import type { components } from "@/api/schema";
import { questionsByToolUse, type SessionQuestion } from "@/features/sessions/session-questions";
import { EMPTY_PAIRING, type ToolPairing } from "@/features/sessions/transcript-groups";

export type TranscriptItem = components["schemas"]["TranscriptItem"];

/** The step's number inside a folded run (null outside one). */
export const StepNumberContext = createContext<number | null>(null);

/** True while rendering inside a `StepGroup` whose vertical guide already supplies the left indent. */
export const InStepGroupContext = createContext(false);

/**
 * True while rendering inside a borderless `bg-raised` surface (a `StepGroup`
 * or `SubagentTool` card) so nested code wells switch to `bg-bg` and running
 * row highlights switch to `bg-hover` instead of blending 1:1 into `bg-raised`.
 */
export const InRaisedSurfaceContext = createContext(false);

export type TranscriptStyle = "flat" | "bubble";

/**
 * True while rendering inside a bubble, which already draws the border, padding
 * and one role header for the whole turn — so rows render flush and headerless
 * instead of as standalone full-width lines.
 */
export const InBubbleContext = createContext(false);

/**
 * The model the enclosing bubble's header is already showing, if any.
 *
 * Rows inside a bubble draw no header — the turn's one header speaks for them,
 * and a bubble holds one model — so this is how a row knows whether the model
 * behind it has been said out loud already.
 * A subagent's transcript is the case where it has not: it ran on whatever model
 * *it* was handed, which the parent turn's header knows nothing about, so the
 * drill-down clears this (see [`AgentTranscriptBody`]) and its messages name
 * their own model.
 */
export const BubbleModelContext = createContext<string | null>(null);

/**
 * Which result answers which call in the window being rendered. Held in context
 * because tool rows are reached from three places (the transcript itself, a
 * folded step group, and a subagent drill-down), each with its own window.
 *
 * Read in exactly one place — [`ItemBlock`], which is deliberately not
 * memoized — and never inside a memoized row. A context value that changes
 * re-renders every consumer under it regardless of `memo`, and this one is
 * rebuilt whenever the window is, so a thousand-row transcript would reconcile
 * in full on every append. The rows take their one answer as a prop instead.
 */
export const PairingContext = createContext<ToolPairing>(EMPTY_PAIRING);

/**
 * Whether the session is working, for rows that mean different things when it
 * is: a tool call with no result is "running" during a turn and "never came
 * back" outside one. A plain boolean, so it re-renders the rows only when the
 * session actually changes state.
 */
export const LiveContext = createContext(false);

/**
 * Whether the session feed's state is known to be current (`FeedView.stateLive`).
 *
 * Defaults to `true` for standalone fixtures and tests outside a live feed;
 * `SessionDetailInner` provides the feed's actual `stateLive`, so running-call
 * indicators (including inside expanded subagent drill-downs) clear while
 * disconnected or showing an unconfirmed cached copy.
 */
export const StateLiveContext = createContext(true);

/**
 * The launching `tool_use` ids the resident is minding right now.
 *
 * Read in [`ItemBlock`] only, and rebuilt only when the ids themselves change
 * rather than on every state frame — see `runningTaskIds` at the call site. A
 * card asks one question of it ("is mine in here"), and gets a boolean prop, so
 * the memoized rows below are never handed a set that is a new object.
 */
const NO_RUNNING_TASKS: ReadonlySet<string> = new Set<string>();

export const RunningTasksContext = createContext<ReadonlySet<string>>(NO_RUNNING_TASKS);

/**
 * The `tool_use` ids in the current turn that are still running.
 *
 * Read in [`ItemBlock`] only, and rebuilt only when the ids themselves change —
 * see {@link useStableIdSet}. Each tool row gets a boolean prop (`live`) rather
 * than subscribing to `LiveContext`, so orphaned calls from earlier turns or
 * detached history windows never light up when a new turn starts.
 */
export const NO_RUNNING_CALLS: ReadonlySet<string> = new Set<string>();

export const RunningCallsContext = createContext<ReadonlySet<string>>(NO_RUNNING_CALLS);

/**
 * Tool call ids whose interactive permission prompt was rejected or cancelled.
 *
 * Read in [`ItemBlock`] and [`StepGroup`], and held by identity via
 * {@link useStableIdSet} so state frames whose rejected ids did not change
 * skip re-rendering every memoized row.
 */
export const NO_REJECTED_TOOL_CALLS: ReadonlySet<string> = new Set<string>();

export const RejectedToolCallsContext = createContext<ReadonlySet<string>>(NO_REJECTED_TOOL_CALLS);

/**
 * Separator for {@link useStableIdSet}: NUL cannot appear in a `tool_use` id.
 */
const ID_SET_SEP = "\u0000";

/**
 * Hold a `ReadonlySet<string>` by identity until the ids themselves change.
 *
 * A state frame arrives twice a second; rebuilding a Set on each one would hand
 * every context consumer a new object regardless of `memo`. Joining to a string
 * first ensures a new Set is only allocated when the membership actually moves.
 */
export function useStableIdSet(ids: Iterable<string>): ReadonlySet<string> {
  const key = [...ids].join(ID_SET_SEP);
  return useMemo(() => (key ? new Set(key.split(ID_SET_SEP)) : NO_RUNNING_CALLS), [key]);
}

/**
 * The questions the agent asked, by the `tool_use` each one is, the session
 * they were asked in, and whether this page answers them there (`answers`).
 * The session is there either way: a card's draft is kept by it, and a card
 * that could not answer a moment ago (a copy, another instance's) finds its
 * draft as it was once it can. While the state on screen is not known to be
 * current (`held`) a card's draft can be filled in, and nothing is sent.
 *
 * Read in [`ItemBlock`] only, like the two above, and for the same reason: a
 * question card asks one thing of it ("what became of mine") and is handed the
 * one record as a prop, so the memoized rows never see the map. The value is
 * rebuilt only when the feed's `questions` list is a new object — which
 * `applyStateFrame` arranges to be only when a question opened or closed, not
 * on every state frame.
 */
export interface QuestionIndex {
  session: SubagentCtx | undefined;
  answers: boolean;
  held: boolean;
  byToolUse: ReadonlyMap<string, SessionQuestion>;
}

const NO_QUESTIONS: QuestionIndex = { session: undefined, answers: false, held: false, byToolUse: questionsByToolUse([]) };

export const QuestionsContext = createContext<QuestionIndex>(NO_QUESTIONS);

export interface SubagentCtx {
  source: "claude" | "codex";
  id: string;
}

/**
 * How a row opens another session of this device: the address it has (for a
 * real link a reader can open in a new tab) and what a plain click does —
 * navigate, or show it in this pane's place in a split view. Held by the
 * view around the transcript (`useOpenSessionNav`); `null` outside one, where
 * a row's link is a plain address.
 */
export interface OpenSessionNav {
  href(source: string, id: string): string;
  open(source: "claude" | "codex" | "acp", id: string): void;
}

export const OpenSessionContext = createContext<OpenSessionNav | null>(null);

/** The app's address of session `(source, id)` as the home writes it. */
export function sessionAddress(source: string, id: string): string {
  return `/sessions/${encodeURIComponent(source)}/${encodeURIComponent(id)}`;
}
