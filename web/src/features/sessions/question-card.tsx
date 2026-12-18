import { useMutation } from "@tanstack/react-query";
import { CheckIcon, CircleNotchIcon, PaperPlaneTiltIcon } from "@phosphor-icons/react";
import { useEffect, useMemo, useRef, useState } from "react";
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
  useDecided,
  useDecisionInFlight,
  useDecisionTurnedDown,
  useDecisionUnconfirmed,
  type DecisionRoute,
  type DecisionTarget,
  type Unconfirmed,
} from "./decision-flight";
import {
  answerKeptFor,
  answerNoted,
  clearQuestionDraft,
  noteAnswerReplied,
  noteAnswerSent,
  questionDraftKey,
  readQuestionDraft,
  writeQuestionDraft,
} from "./question-draft";
import type { DraftStorage } from "./session-draft";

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
 * Keeps its draft in the browser (`question-draft.ts`), so a session switch or
 * a window trim does not lose what was typed or ticked. Its answer on the way,
 * and what the server answered, are kept by the request (`decision-flight.ts`),
 * not by the card: so a row that is not this one never re-renders for a tap
 * here, another card of the same request (another pane, this one remounted) is
 * busy while it is out, and every card settles the moment the route says so
 * rather than a frame later — which matters most for a `409`, where the
 * alternative is buttons that can only fail again.
 */
export function QuestionCard({
  item,
  record,
  session,
  answerable = session !== undefined,
}: {
  item: TranscriptItem;
  /** The server's record of this question, when it keeps one. */
  record?: SessionQuestion;
  /** The session it was asked in: where its draft is kept, and where it is answered. */
  session?: QuestionSession;
  /** Whether this page answers it there (not another instance's session, or a copy). */
  answerable?: boolean;
}) {
  const machine = useMachine();
  const toolUseId = item.toolUseId;
  const draftKey = session && toolUseId ? questionDraftKey(machine, session, toolUseId) : null;
  // The last request the record named: kept once the list has aged it out,
  // so the card still draws what the server told it. Kept for this call only:
  // a row drawn for another call, its record not in yet, is not the last one's.
  const [kept, setKept] = useState({ toolUseId, requestId: record?.requestId });
  const requestId = record ? record.requestId : kept.toolUseId === toolUseId ? kept.requestId : undefined;
  if (kept.toolUseId !== toolUseId || kept.requestId !== requestId) setKept({ toolUseId, requestId });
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
}: {
  item: TranscriptItem;
  record: SessionQuestion | undefined;
  requestId: string | undefined;
  session: QuestionSession | undefined;
  draftKey: string | null;
  answerable: boolean;
}) {
  const { t } = useTranslation();
  const api = useApi();
  const machine = useMachine();
  const [draft, setDraft] = useState<QuestionDraft>(() => {
    const storage = browserStorage();
    return storage && draftKey ? readQuestionDraft(storage, draftKey, requestId) : EMPTY_DRAFT;
  });
  const setStoredDraft = (next: QuestionDraft) => {
    setDraft(next);
    const storage = browserStorage();
    if (storage && draftKey) writeQuestionDraft(storage, draftKey, next, requestId);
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
    // What to settle travels with the action: never the card's props at the time it lands.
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
      } finally {
        release();
      }
    },
    onSuccess: (question, { target, draftKey }) => {
      confirmDecision(target, question);
      // Its reply: nothing of the answer can be taken back now, in any page.
      const storage = browserStorage();
      if (storage && draftKey) noteAnswerReplied(storage, draftKey, target.requestId);
    },
    // A refusal naming the question settled may name a moment the device takes back: see `noteRefused`.
    onError: (error, { target }) => {
      if (settledQuestionOf(error)) noteRefused(target);
    },
    // The mutation's own, not the call's: it runs with the card gone too.
    onSettled: (_data, _error, { target }) => releaseDecision(target),
  });
  const send = (action: Settle) => {
    if (!target || !takeDecision(target, action.kind === "look")) return;
    // Out until its reply, for every page that shares the draft: see `noteAnswerSent`.
    const storage = browserStorage();
    if (action.kind === "answer" && storage && draftKey) noteAnswerSent(storage, draftKey, target.requestId);
    try {
      settle.mutate({ target, action, draftKey });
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
  // A settled question is never answered again, so its draft has nothing left
  // to restore. `expired` stays answerable and keeps its own. Not while an
  // answer is on its way, though, nor while one sent from this page or another
  // of the browser's has had no reply for less than `SENT_KEPT_MS`
  // (`answerKeptFor`): settled may then be that answer taken, which the device
  // gives back if it cannot deliver it, and the question is answerable again,
  // draft and all. The question listed open again calls the wait off. A
  // request shut until known (`useDecisionUnconfirmed`) has no say in it: that
  // keeps a second decision from going, not the draft past its time.
  //
  // Run out, the note clears the draft only once the device, asked then,
  // lists the question settled, and nothing has stamped the note since
  // (`answerNoted`): what this page last heard may be old (its stream gone
  // since), and another page may have seen the question given back and
  // written the draft again. Listed open, not listed, not read, or written
  // since, it is kept.
  const settled = question !== null && !questionIsOpen(question.state) && !busy;
  const lookUp = useRef<((signal: AbortSignal) => Promise<SessionQuestion | null>) | null>(null);
  lookUp.current = target ? (signal) => route(target).look(signal) : null;
  useEffect(() => {
    const storage = browserStorage();
    if (!settled || !storage || !draftKey) return;
    if (requestId === undefined || answerNoted(storage, draftKey, requestId) === null) {
      clearQuestionDraft(storage, draftKey, requestId);
      return;
    }
    const id = requestId;
    const calledOff = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const runOut = async () => {
      const kept = answerKeptFor(storage, draftKey, id);
      if (kept > 0) {
        timer = setTimeout(runOut, kept);
        return;
      }
      const noted = answerNoted(storage, draftKey, id);
      let listed: SessionQuestion | null;
      try {
        listed = (await lookUp.current?.(calledOff.signal)) ?? null;
      } catch {
        return;
      }
      if (calledOff.signal.aborted || listed === null || questionIsOpen(listed.state)) return;
      if (answerNoted(storage, draftKey, id) === noted) clearQuestionDraft(storage, draftKey, id);
      else void runOut();
    };
    void runOut();
    return () => {
      clearTimeout(timer);
      calledOff.abort();
    };
  }, [settled, draftKey, requestId]);
  return (
    <QuestionCardView
      item={item}
      question={question}
      draft={draft}
      busy={busy}
      unconfirmed={unconfirmed}
      error={refusal}
      onDraft={setStoredDraft}
      onSubmit={answers ? (body) => send({ kind: "answer", body }) : undefined}
      onDismiss={answers ? () => send({ kind: "dismiss" }) : undefined}
      onLookAgain={() => send({ kind: "look" })}
    />
  );
}

/** The page's storage, where there is one (a test drawing the card has none). */
function browserStorage(): DraftStorage | null {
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
  unconfirmed = null,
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
  /** An answer went unanswered and is not known to have gone ([`Unconfirmed`]): nothing is sent until it is. */
  unconfirmed?: Unconfirmed | null;
  /** Why the last attempt failed, when it did not fail by losing a race. */
  error?: string | null;
  onDraft?: (next: QuestionDraft) => void;
  onSubmit?: (body: AnswerQuestion) => void;
  onDismiss?: () => void;
  onLookAgain?: () => void;
}) {
  const { t } = useTranslation();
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
      className="border-b border-border bg-warn/7 px-4 pt-2 pb-3 shadow-[inset_2px_0_0_var(--color-warn)]"
    >
      <div className="mb-1.5 flex items-center gap-2 font-mono text-[10px] leading-[14px]">
        {open && question.state === "pending" ? (
          <span data-signal="warn" className="inline-flex h-4 items-center bg-warn px-1 font-semibold text-on-signal">{t("waiting for your answer")}</span>
        ) : null}
        <span data-label="" className="label-caps font-semibold text-fg">? {t("QUESTION")}</span>
        {item.meta && <span className="text-faint">{item.meta}</span>}
        {open && question.state !== "pending" && <span data-signal="warn" className="text-warn-fg">{t("expired")}</span>}
        {item.timestamp && (
          <span className="ml-auto tabular-nums text-faint">{formatTime(item.timestamp)}</span>
        )}
      </div>
      {open ? (
        <>
          <OpenQuestion
            entries={entries}
            state={question.state}
            draft={draft}
            busy={busy}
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
        kind === "radio" ? "rounded-full" : "",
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
    if (answer) onSubmit(answer);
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
              <span className="font-mono text-[10px] tracking-wide text-faint uppercase">{entry.header}</span>
            )}
            <div className="text-xs leading-5 whitespace-pre-wrap">{entry.question}</div>
            <div
              role={tap ? undefined : entry.multiSelect ? "group" : "radiogroup"}
              aria-label={tap ? undefined : entry.question}
              className="flex flex-col"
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
                      "-mt-px flex items-start gap-2 border bg-bg px-2.5 py-1.5 text-left text-xs first:mt-0 disabled:cursor-not-allowed disabled:opacity-50",
                      on ? "relative z-[1] border-fg" : "border-border hover:bg-hover",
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
              <div className="flex min-w-0 items-center gap-1">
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
                  className="h-7 min-w-0 flex-1 border border-border bg-bg px-2 text-xs text-fg placeholder:text-faint focus:border-fg focus:outline-none disabled:opacity-50"
                />
                {tap && (
                  <button
                    type="button"
                    disabled={other.trim() === ""}
                    title={t("send answer")}
                    aria-label={t("send answer")}
                    onClick={() => send(draft)}
                    data-variant="primary" className="flex size-7 shrink-0 items-center justify-center bg-fg text-bg hover:bg-fg/85 disabled:opacity-40"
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
            disabled={body === null}
            onClick={() => send(draft)}
            data-variant="primary" className="h-7 bg-fg px-3 text-xs font-medium text-bg hover:bg-fg/85 disabled:opacity-40"
          >
            {t("send answers")}
          </button>
        )}
        {onDismiss && (
          <button
            type="button"
            onClick={onDismiss}
            title={t("the agent is told you chose not to answer, and carries on with its own judgement")}
            className="h-7 px-2.5 text-xs text-muted hover:bg-hover hover:text-fg disabled:opacity-40"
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
              <span className="font-mono text-[10px] tracking-wide text-faint uppercase">{entry.header}</span>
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
        className={cn("font-mono text-[10px]", look.tone)}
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
