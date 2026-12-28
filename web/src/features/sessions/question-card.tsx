import { useMutation } from "@tanstack/react-query";
import { CheckIcon, CircleNotchIcon, PaperPlaneTiltIcon } from "@phosphor-icons/react";
import { useContext, useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { ApiError, errorText } from "@/api/errors";
import type { components } from "@/api/schema";
import { cn } from "@/lib/cn";
import { registerUnsavedState, useUnsavedState } from "@/lib/unsaved-state";
import { formatExactTime, formatTime } from "@/lib/format";
import { isImeKeydown } from "@/lib/ime";
import {
  answerBody,
  answersOnTap,
  beatenQuestionText,
  EMPTY_DRAFT,
  effectiveQuestion,
  questionIsOpen,
  settledQuestionOf,
  togglePick,
  typeOther,
  type AnswerQuestion,
  type QuestionDraft,
  type QuestionEntry,
  type QuestionState,
  type SessionQuestion,
} from "./session-questions";
import { useApi, useMachine } from "@/lib/machines/context";
import type { KeyValueStorage } from "@/lib/machines/storage";
import {
  confirmDecision,
  DecisionRefusedOpen,
  DecisionTimedOut,
  DecisionUnconfirmed,
  lookAgain,
  noteRecord,
  noteRefused,
  releaseDecision,
  sendDecision,
  takeDecision,
  useBeatenDecision,
  useDecided,
  useDecisionInFlight,
  useDecisionTurnedDown,
  useDecisionUnconfirmed,
  type DecisionRoute,
  type DecisionTarget,
  type Unconfirmed,
} from "./decision-flight";
import { readRequestDraft, removeRequestDraft, requestDraftKey, writeRequestDraft } from "./question-draft";
import { InBubbleContext } from "./transcript-context";

type TranscriptItem = components["schemas"]["TranscriptItem"];

/** The session a card answers into. Questions are only ever claude's. */
export interface QuestionSession {
  source: "claude" | "codex";
  id: string;
}

// `look`: nothing settled, a look at what became of a settle that went unanswered.
type Settle = { kind: "answer"; body: AnswerQuestion } | { kind: "dismiss" } | { kind: "look" };
type QuestionTarget = DecisionTarget & QuestionSession;

/**
 * An `AskUserQuestion` call, drawn where the transcript has it.
 *
 * Three cards in one, decided by the record the server keeps for the question
 * (`record`, looked up by the call's `tool_use` id):
 *
 * - **open** (`pending`, or `expired` — see `questionIsOpen`): the options as
 *   buttons, an "Other" field per question, and a way to decline. The answer
 *   goes straight into the turn that is blocked on it, not through the
 *   composer — the card used to pre-fill the composer and send an ordinary
 *   message, which queued the answer behind the very turn waiting for it.
 * - **settled** (`answered`, `dismissed`, `cancelled`): what was chosen, who
 *   chose it and when, read-only.
 * - **no record** — an external session, a transcript older than the feature,
 *   codex, a server too old to send `questions`: the call as the transcript
 *   wrote it, read-only. There is nobody holding it open to answer.
 *
 * Keeps its draft in the browser by request (`question-draft.ts`), so a
 * session switch or a window trim does not lose what was typed or ticked; the
 * page that sends the answer removes it once the device has taken it, and
 * nothing else here does. Its answer on the way, and what the server
 * answered, are kept by the request (`decision-flight.ts`), not by the card:
 * so a row that is not this one never re-renders for a tap here, another card
 * of the same request (another pane, this one remounted) is busy while it is
 * out, and every card settles the moment the route says so rather than a
 * frame later — which matters most for a `409`, where the alternative is
 * buttons that can only fail again.
 */
export function QuestionCard({
  item,
  record,
  session,
  answerable = session !== undefined,
  held = false,
}: {
  item: TranscriptItem;
  /** The server's record of this question, when it keeps one. */
  record?: SessionQuestion;
  /** The session it was asked in: where its draft is kept, and where it is answered. */
  session?: QuestionSession;
  /** Whether this page answers it there (not another instance's session, or a copy). */
  answerable?: boolean;
  /** Answers wait, though the draft can be filled in: the state on screen is not known to be current. */
  held?: boolean;
}) {
  const machine = useMachine();
  const toolUseId = item.toolUseId;
  // The last request the record named: kept once the list has aged it out,
  // so the card still draws what the server told it. Kept for this call only:
  // a row drawn for another call, its record not in yet, is not the last one's.
  const [kept, setKept] = useState({ toolUseId, requestId: record?.requestId });
  const requestId = record ? record.requestId : kept.toolUseId === toolUseId ? kept.requestId : undefined;
  if (kept.toolUseId !== toolUseId || kept.requestId !== requestId) setKept({ toolUseId, requestId });
  // The request's own: the call asked again starts from nothing of the last request's.
  const draftKey = session && requestId ? requestDraftKey(machine, session, requestId) : null;
  // A request of its own — the call asked again, or a record or a session
  // that has only now arrived — is a card of its own: its draft read afresh,
  // nothing left of the last one's busy, error or answer.
  return (
    <RequestCard
      key={`${requestId ?? ""}\n${draftKey ?? ""}`}
      item={item}
      record={record}
      requestId={requestId}
      session={session}
      draftKey={draftKey}
      answerable={answerable}
      held={held}
    />
  );
}

function RequestCard({
  item,
  record,
  requestId,
  session,
  draftKey,
  answerable,
  held = false,
}: {
  item: TranscriptItem;
  record: SessionQuestion | undefined;
  requestId: string | undefined;
  session: QuestionSession | undefined;
  draftKey: string | null;
  answerable: boolean;
  held?: boolean;
}) {
  const { t } = useTranslation();
  const api = useApi();
  const machine = useMachine();
  // Read once, as the card is drawn. A value that cannot be read restores
  // nothing and is left where it is: only an edit here writes over it.
  const [draft, setDraft] = useState<QuestionDraft>(() => {
    const storage = browserStorage();
    const stored = storage && draftKey ? readRequestDraft(storage, draftKey) : null;
    return stored?.state === "draft" ? stored.draft : EMPTY_DRAFT;
  });
  const setStoredDraft = (next: QuestionDraft) => {
    setDraft(next);
    const storage = browserStorage();
    if (storage && draftKey) writeRequestDraft(storage, draftKey, next, Date.now());
  };
  // Taken as an answer (or a dismissal) is sent, given back once it settles:
  // the fieldset disables the card only at the next render, and a tap before
  // that — the same option twice, or another one — would be a second POST.
  const target = useMemo<QuestionTarget | null>(
    () => (session && requestId ? { machine, kind: "question" as const, source: session.source, id: session.id, requestId } : null),
    [machine, session?.source, session?.id, requestId],
  );
  const busy = useDecisionInFlight(target);
  const unconfirmed = useDecisionUnconfirmed(target);
  // Said by whichever card of the request is drawn, not only the one that sent it.
  const turnedDown = useDecisionTurnedDown(target);
  const beaten = useBeatenDecision<SessionQuestion>(target);
  const local = useDecided<SessionQuestion>(target);
  // What the session's own state lists: settled may be an answer the device takes back, open again is it taken back.
  const listedOpen = record === undefined ? null : questionIsOpen(record.state);
  useEffect(() => {
    if (target && listedOpen !== null) noteRecord(target, listedOpen);
  }, [target, listedOpen]);
  // Where a settle that went unanswered is looked up: the device's list of the session's questions.
  const route = (target: QuestionTarget): DecisionRoute<SessionQuestion> => ({
    look: async (signal) => {
      const res = await api.GET("/api/sessions/{source}/{id}/questions", {
        params: { path: { source: target.source, id: target.id } },
        signal,
      });
      if (!res.data) throw new ApiError(res.error);
      return res.data.questions.find((question) => question.requestId === target.requestId) ?? null;
    },
    open: (question) => questionIsOpen(question.state),
  });
  const settle = useMutation({
    // Never paused while the browser says it is offline, to go later on its
    // own, past every card and every change since: it goes, or fails, now.
    networkMode: "always",
    // What to settle travels with the action, and so does the draft it ends:
    // never the card's props at the time it lands.
    mutationFn: async ({ target, action }: { target: QuestionTarget; action: Settle; draftKey: string | null }) => {
      if (action.kind === "look") return lookAgain(target, route(target));
      const release = registerUnsavedState("question-draft");
      try {
        const path = { source: target.source, id: target.id, requestId: target.requestId };
        return await sendDecision(
          target,
          async (signal) => {
            const res =
              action.kind === "answer"
                ? await api.POST("/api/sessions/{source}/{id}/questions/{requestId}/answer", { params: { path }, body: action.body, signal })
                : await api.POST("/api/sessions/{source}/{id}/questions/{requestId}/dismiss", { params: { path }, signal });
            // ApiError, not Error: a `409` carries the question as the winner left
            // it, and `settledQuestionOf` reads it back out.
            if (res.error || !res.data) throw new ApiError(res.error);
            return res.data.question;
          },
          route(target),
          (error) => settledQuestionOf(error) !== null,
        );
      } catch (error) {
        const settled = settledQuestionOf(error);
        if (settled) noteRefused(target, settled);
        throw error;
      } finally {
        release();
      }
    },
    // The device took it, and never takes it back: the request is over, and
    // so is its draft, whatever it holds by now. The mutation's own, so the
    // card gone by then removes it too.
    onSuccess: (question, { target, draftKey }) => {
      const storage = browserStorage();
      if (storage && draftKey) removeRequestDraft(storage, draftKey);
      confirmDecision(target, question);
    },
    // The mutation's own, not the call's: it runs with the card gone too.
    onSettled: (_data, _error, { target }) => releaseDecision(target),
  });
  const send = (action: Settle) => {
    if ((held && action.kind !== "look") || !target || !takeDecision(target, action.kind === "look")) return;
    try {
      // The draft this press ends, named as it is pressed; a look ends none.
      settle.mutate({ target, action, draftKey: action.kind === "look" ? null : draftKey });
    } catch {
      // It never started: the request is given back, as a failed settle gives it.
      releaseDecision(target);
    }
  };
  // A refusal naming the question settled is not an error to show: the card
  // is shut as listed decided, and draws the winner (who and when included)
  // once the session's state lists it (see `noteRefused`).
  const failure = settle.error;
  const refusal = turnedDown
    ? t("the device turned this down, and shows it open again")
    : !failure || settledQuestionOf(failure) || failure instanceof DecisionUnconfirmed || failure instanceof DecisionRefusedOpen
      ? null
      : failure instanceof DecisionTimedOut
        ? t("the device did not answer in time, and still shows this open")
        : errorText(failure);
  const answers = answerable && record !== undefined && target !== null;
  const question = effectiveQuestion(record, local);
  const hasQuestionDraft =
    answers &&
    question !== null &&
    questionIsOpen(question.state) &&
    (busy ||
      Object.values(draft.picked).some((ticks) => ticks.length > 0) ||
      Object.values(draft.other).some((text) => text.trim().length > 0));
  useUnsavedState("question-draft", hasQuestionDraft);
  return (
    <QuestionCardView
      item={item}
      question={question}
      draft={draft}
      busy={busy}
      held={held}
      unconfirmed={unconfirmed}
      beaten={beaten ? beatenQuestionText(beaten.record, t, beaten.ownDoubt) : null}
      error={refusal}
      onDraft={setStoredDraft}
      onSubmit={answers ? (body) => send({ kind: "answer", body }) : undefined}
      onDismiss={answers ? () => send({ kind: "dismiss" }) : undefined}
      onLookAgain={() => send({ kind: "look" })}
    />
  );
}

/** The page's storage, where there is one (a test drawing the card has none). */
function browserStorage(): KeyValueStorage | null {
  try {
    return localStorage;
  } catch {
    return null;
  }
}

/**
 * The card as a function of its state, for `web/test` to draw every case of
 * without a DOM, a server or a click.
 *
 * Interactive only when the question is open *and* there is somewhere to send
 * the answer (`onSubmit`); otherwise the same record, read-only.
 */
export function QuestionCardView({
  item,
  question,
  draft = EMPTY_DRAFT,
  busy = false,
  held = false,
  unconfirmed = null,
  beaten = null,
  error = null,
  onDraft = () => {},
  onSubmit,
  onDismiss,
  onLookAgain,
}: {
  item: TranscriptItem;
  /** The record to draw, already reconciled with what this screen was told. */
  question: SessionQuestion | null;
  draft?: QuestionDraft;
  /** An answer or a dismissal is in flight: everything is disabled. */
  busy?: boolean;
  /** Nothing is sent yet, though ticks and the Other text still go into the draft. */
  held?: boolean;
  /** An answer went unanswered and is not known to have gone ([`Unconfirmed`]): nothing is sent until it is. */
  unconfirmed?: Unconfirmed | null;
  /** Notice shown when another device already settled this question first. */
  beaten?: string | null;
  /** Why the last attempt failed, when it did not fail by losing a race. */
  error?: string | null;
  onDraft?: (next: QuestionDraft) => void;
  onSubmit?: (body: AnswerQuestion) => void;
  onDismiss?: () => void;
  onLookAgain?: () => void;
}) {
  const { t } = useTranslation();
  const inBubble = useContext(InBubbleContext);
  // The record's copy first: the transcript only carries the structured
  // options while the call is unanswered, and a settled card still has to say
  // what was asked.
  const entries: QuestionEntry[] =
    question && question.questions.length > 0 ? question.questions : (item.question ?? []);
  const open = question !== null && questionIsOpen(question.state) && onSubmit !== undefined && entries.length > 0;
  return (
    <div
      data-question={question?.state ?? "record"}
      data-signal="asking"
      className={cn(
        "relative overflow-hidden rounded-md border border-border bg-warn/7 px-3.5 pt-2.5 pb-3",
        inBubble ? "my-1.5" : "mx-4 my-1.5 max-md:mx-2",
      )}
    >
      <span aria-hidden="true" className="pointer-events-none absolute inset-y-1.5 left-0 w-0.5 bg-warn" />
      <div className="mb-1.5 flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 font-mono text-3xs leading-3.5">
        {open && question.state === "pending" ? (
          <span
            data-signal="warn"
            className="inline-flex min-h-4 shrink-0 items-center rounded-sm bg-warn px-1.5 py-0.5 leading-none font-semibold whitespace-nowrap text-on-signal"
          >
            {t("waiting for your answer")}
          </span>
        ) : null}
        <span data-label="" className="shrink-0 font-sans text-2xs font-medium text-fg">? {t("Question")}</span>
        {item.meta && <span className="min-w-0 break-words text-faint">{item.meta}</span>}
        {open && question.state !== "pending" && <span data-signal="warn" className="shrink-0 whitespace-nowrap text-warn-fg">{t("expired")}</span>}
        {item.timestamp && (
          <span className="ml-auto shrink-0 whitespace-nowrap tabular-nums text-faint">{formatTime(item.timestamp)}</span>
        )}
      </div>
      {open ? (
        <>
          <OpenQuestion
            entries={entries}
            state={question.state}
            draft={draft}
            busy={busy}
            held={held}
            shut={unconfirmed !== null}
            error={error}
            onDraft={onDraft}
            onSubmit={onSubmit!}
            onDismiss={onDismiss}
          />
          {unconfirmed !== null && (
            <p data-question-unconfirmed="" data-signal="warn" className="mt-1.5 font-mono text-2xs leading-4 break-words text-warn-fg">
              {unconfirmed === "seen"
                ? t("the device lists this as decided, but the session has not said so yet")
                : t("the device did not answer, and could not say whether it took the decision")}
              {onLookAgain && (
                <button type="button" data-question-look="" disabled={busy} onClick={onLookAgain} className="ml-2 underline hover:text-fg disabled:opacity-40">
                  {t("check again")}
                </button>
              )}
            </p>
          )}
        </>
      ) : question !== null && entries.length > 0 ? (
        <SettledQuestion question={question} entries={entries} />
      ) : (
        <div className="text-xs leading-5 whitespace-pre-wrap">{item.detail ?? item.text}</div>
      )}
      <div role="status" aria-live="polite">
        {!open && question !== null && entries.length > 0 && beaten && (
          <p data-question-beaten="" data-signal="warn" className="mt-1.5 font-mono text-2xs leading-4 break-words text-warn-fg">
            {beaten}
          </p>
        )}
      </div>
    </div>
  );
}

/** A tick box or a radio dot, drawn rather than a native input: the button is the control. */
function Mark({ kind, on }: { kind: "checkbox" | "radio"; on: boolean }) {
  return (
    <span
      aria-hidden="true"
      className={cn(
        "mt-0.5 flex size-3 shrink-0 items-center justify-center border",
        kind === "radio" ? "rounded-full" : "rounded-xs",
        on ? (kind === "radio" ? "border-fg text-fg" : "border-fg bg-fg text-bg") : "border-border-strong",
      )}
      data-shape={kind === "radio" ? "radio" : undefined}
    >
      {on && (kind === "radio" ? <span data-shape="dot" className="size-1.5 rounded-full bg-current" /> : <CheckIcon className="size-2.5" />)}
    </span>
  );
}

function OpenQuestion({
  entries,
  state,
  draft,
  busy,
  held,
  shut,
  error,
  onDraft,
  onSubmit,
  onDismiss,
}: {
  entries: QuestionEntry[];
  state: QuestionState;
  draft: QuestionDraft;
  busy: boolean;
  /** Ticks and text go into the draft, and nothing is sent. */
  held: boolean;
  /** Nothing can be pressed, with nothing on its way either (`unconfirmed`). */
  shut: boolean;
  error: string | null;
  onDraft: (next: QuestionDraft) => void;
  onSubmit: (body: AnswerQuestion) => void;
  onDismiss?: () => void;
}) {
  const { t } = useTranslation();
  const tap = answersOnTap(entries);
  const body = answerBody(entries, draft);
  const send = (from: QuestionDraft) => {
    const answer = answerBody(entries, from);
    if (answer && !held) onSubmit(answer);
  };
  return (
    // A disabled fieldset disables every control inside it, which is the whole
    // of "nothing can be pressed twice while the answer is on its way".
    <fieldset disabled={busy || shut} className="mt-1 flex min-w-0 flex-col gap-2">
      {state === "expired" && (
        <p className="font-mono text-2xs leading-4 text-muted">
          {t(
            "the session restarted after asking, so nothing is blocked on this any more — your answer will be sent as a new message",
          )}
        </p>
      )}
      {entries.map((entry, qi) => {
        const picked = draft.picked[qi] ?? [];
        const other = draft.other[qi] ?? "";
        const kind = entry.multiSelect ? "checkbox" : "radio";
        return (
          <div key={qi} className="flex min-w-0 flex-col gap-1">
            {entry.header && (
              <span className="font-sans text-2xs font-medium text-faint">{entry.header}</span>
            )}
            <div className="text-xs leading-5 whitespace-pre-wrap">{entry.question}</div>
            <div
              role={tap ? undefined : entry.multiSelect ? "group" : "radiogroup"}
              aria-label={tap ? undefined : entry.question}
              className="flex flex-col gap-1.5"
            >
              {entry.options.map((opt, oi) => {
                const on = picked.includes(oi);
                return (
                  <button
                    key={oi}
                    type="button"
                    role={tap ? undefined : kind}
                    aria-checked={tap ? undefined : on}
                    onClick={() => {
                      const next = togglePick(tap ? EMPTY_DRAFT : draft, qi, oi, entry.multiSelect);
                      onDraft(next);
                      // One question, one answer: the tap is the answer.
                      if (tap) send(next);
                    }}
                    className={cn(
                      "flex items-start gap-2 rounded-sm border bg-bg px-2.5 py-1.5 text-left text-xs transition-colors disabled:cursor-not-allowed disabled:opacity-50 pointer-coarse:min-h-10 pointer-coarse:py-2",
                      on ? "border-fg bg-selected" : "border-border hover:bg-hover",
                    )}
                  >
                    {!tap && <Mark kind={kind} on={on} />}
                    <span className="min-w-0 break-words">
                      <span className="font-medium">{opt.label}</span>
                      {opt.description && <span className="ml-1.5 text-2xs text-muted">{opt.description}</span>}
                    </span>
                  </button>
                );
              })}
              <div className="flex min-w-0 items-center gap-1.5">
                <input
                  type="text"
                  value={other}
                  placeholder={t("other answer…")}
                  aria-label={t("other answer…")}
                  onChange={(e) => onDraft(typeOther(draft, qi, e.target.value, entry.multiSelect))}
                  onKeyDown={(e) => {
                    // Only where the field is the whole answer: on a card with
                    // more to fill in, Enter in one field must not send the lot.
                    // Held down, it is still one press.
                    if (!tap || e.key !== "Enter" || e.repeat || isImeKeydown(e)) return;
                    e.preventDefault();
                    send(draft);
                  }}
                  className="h-7 min-w-0 flex-1 rounded-sm border border-border-field bg-bg px-2 text-xs text-fg placeholder:text-faint hover:border-border-strong focus:border-fg focus:outline-none disabled:opacity-50 max-md:h-9 pointer-coarse:h-10"
                />
                {tap && (
                  <button
                    type="button"
                    disabled={held || other.trim() === ""}
                    title={t("send answer")}
                    aria-label={t("send answer")}
                    onClick={() => send(draft)}
                    data-variant="primary" className="flex size-7 shrink-0 items-center justify-center rounded-sm bg-fg text-bg hover:bg-fg/85 disabled:opacity-40 max-md:size-9 pointer-coarse:size-10"
                  >
                    <PaperPlaneTiltIcon className="size-3.5" />
                  </button>
                )}
              </div>
            </div>
          </div>
        );
      })}
      <div className="flex flex-wrap items-center gap-2">
        {!tap && (
          <button
            type="button"
            disabled={held || body === null}
            onClick={() => send(draft)}
            data-variant="primary" className="h-7 rounded-sm bg-fg px-3 text-xs font-medium text-bg hover:bg-fg/85 disabled:opacity-40 pointer-coarse:h-9"
          >
            {t("send answers")}
          </button>
        )}
        {onDismiss && (
          <button
            type="button"
            disabled={held}
            onClick={onDismiss}
            title={t("the agent is told you chose not to answer, and carries on with its own judgement")}
            className="h-7 rounded-sm px-2.5 text-xs text-muted hover:bg-hover hover:text-fg disabled:opacity-40 pointer-coarse:h-9"
          >
            {t("let the agent decide")}
          </button>
        )}
        {busy && <CircleNotchIcon className="size-3 animate-spin text-muted" />}
      </div>
      {error && (
        <p data-signal="failed" className="font-mono text-2xs leading-4 break-words text-danger">
          {t("send failed:")} {error}
        </p>
      )}
    </fieldset>
  );
}

/** What a settled question's last line says, before who and when. */
const SETTLED_LABEL: Record<QuestionState, { glyph: string; label: string; tone: string }> = {
  answered: { glyph: "✓", label: "answered", tone: "text-ok/80" },
  dismissed: { glyph: "⊘", label: "dismissed — left to the agent", tone: "text-muted" },
  cancelled: { glyph: "⊘", label: "cancelled — the turn was stopped", tone: "text-muted" },
  // Only reached for an open question with nowhere to send an answer.
  pending: { glyph: "?", label: "waiting for your answer", tone: "text-warn-fg" },
  expired: { glyph: "?", label: "expired", tone: "text-muted" },
};

/**
 * A question with its outcome: what was asked, what was chosen, and who chose
 * it when. Read-only — a settled question cannot be answered again, which is
 * the server's rule (`409`) as well as this card's.
 */
function SettledQuestion({ question, entries }: { question: SessionQuestion; entries: QuestionEntry[] }) {
  const { t } = useTranslation();
  const look = SETTLED_LABEL[question.state];
  const line = [t(look.label), question.answeredBy, formatTime(question.answeredAt)]
    .filter((part): part is string => !!part)
    .join(" · ");
  return (
    <div className="flex min-w-0 flex-col gap-1">
      {entries.map((entry, qi) => {
        const answer = question.answers?.[entry.question];
        return (
          <div key={qi} className="min-w-0">
            {entry.header && (
              <span className="font-sans text-2xs font-medium text-faint">{entry.header}</span>
            )}
            <div className="text-xs leading-5 whitespace-pre-wrap">{entry.question}</div>
            {answer && (
              <div className="text-xs leading-5 font-medium break-words whitespace-pre-wrap" data-answer>
                <span className="text-faint">→ </span>
                {answer}
              </div>
            )}
          </div>
        );
      })}
      {question.response && (
        <div className="border-l border-border-strong pl-2.5 text-xs leading-5 break-words whitespace-pre-wrap" data-response>
          {question.response}
        </div>
      )}
      <div
        className={cn("font-mono text-3xs", look.tone)}
        title={formatExactTime(question.answeredAt) || undefined}
        data-settled={question.state}
      >
        {look.glyph} {line}
      </div>
    </div>
  );
}

/**
 * The line above the composer while the agent is blocked on a question.
 *
 * Because the composer changes meaning then: the server turns what is sent
 * into the question's answer, in the user's own words, rather than queueing it
 * behind the turn that is waiting for it. A composer that looked the same as
 * ever would leave the user to guess which of the two their message became.
 */
export function AnswerNotice({ show, blocked = false }: { show: boolean; blocked?: boolean }) {
  const { t } = useTranslation();
  if (!show) return null;
  return (
    <div
      role="status"
      data-answer-notice
      data-signal="asking" className="flex items-start gap-1.5 border-t border-border px-4 py-1 font-mono text-2xs leading-4 text-warn-fg shadow-[inset_2px_0_0_var(--color-warn)]"
    >
      <span aria-hidden="true" className="shrink-0 font-bold">
        ?
      </span>
      <span className="min-w-0 flex-1 break-words">
        {blocked
          ? t("the agent is waiting for your answer — answer it in the card above")
          : t("the agent is waiting for your answer — what you send now goes in as the answer")}
      </span>
    </div>
  );
}

/**
 * An answer pressed while its attachments went up, for a question that is no
 * longer the one asked when they landed: left in the composer, unsent, to be
 * read again (`usePressedSend`). Said where the answer notice is, as a warning.
 */
export function DroppedAnswerNotice({ show }: { show: boolean }) {
  const { t } = useTranslation();
  if (!show) return null;
  return (
    <div
      role="status"
      data-pressed-dropped=""
      data-signal="warn"
      className="border-t border-border px-4 py-1 font-mono text-2xs leading-4 break-words text-warn-fg shadow-[inset_2px_0_0_var(--color-warn)]"
    >
      {t("not sent: the question your answer was written for is no longer the one asked — read it again, then send")}
    </div>
  );
}
