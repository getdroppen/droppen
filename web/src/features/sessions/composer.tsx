/*
 * The session's composer: what is typed, the messages this tab holds back,
 * and sending them.
 */
import { useMutation } from "@tanstack/react-query";
import { useAcpAgentPresence } from "@/features/sessions/acp-agent-icons";
import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { ApiError, errorText } from "@/api/errors";
import { safeLocalStorage } from "@/lib/storage";
import { useMachineStateIn, useShowingCopy } from "@/features/machines/copy-mode";
import { ComposerChoiceChips, ComposerPermissionChip, ModelChangeNotice, modelDrift, recordVerifiedFallbackModel, useComposerChoice } from "@/features/sessions/composer-controls";
import { collapsedDangerLabel } from "@/features/sessions/composer-collapse";
import { effectiveActivityBanner, PermissionPendingBar } from "@/features/sessions/permission-pending-bar";
import { SessionComposerTray, SessionNarrowSummaryChip, SessionTrayStateProvider } from "@/features/sessions/composer-tray";
import {
  attachmentPaths,
  ComposerBox,
  restoredAttachments,
  storedAttachments,
  useComposerAttachments,
  useSendHint,
  withSendHint,
  type ComposerAttachment,
  type ComposerAttachments,
  type StoredAttachment,
} from "@/features/sessions/composer-box";
import {
  claimSessionDraft,
  flushSessionDraft,
  readSessionDraftSnapshot,
  scheduleSessionDraftWrite,
  sessionDraftKey,
  subscribeSessionDraft,
  writeSessionDraft,
} from "@/features/sessions/session-draft";
import type { FeedState } from "@/features/sessions/session-feed-pool";
import { draftAttachments } from "@/features/sessions/draft-attachments";
import { useSessionOutbox, type SessionOutbox } from "@/features/sessions/outbox-store";
import { draftText, questionAsked, usePressedSend } from "@/features/sessions/use-pressed-send";
import { useListedDecisions } from "@/features/sessions/decision-flight";
import {
  activityBanner,
  backgroundPanel,
  bannerCanStop,
  residentOf,
  willQueueSend,
  workingProgress,
  type LiveSubtask,
} from "@/features/sessions/session-activity";
import { composerSendGates, injectionFailurePausesQueue, localQueueHeadAction, shouldDrainQueue } from "@/features/sessions/queue-drain";
import { ServerQueue } from "@/features/sessions/server-queue";
import { RotationNotice } from "@/features/sessions/rotation-notice";
import { AnswerNotice, DroppedAnswerNotice } from "@/features/sessions/question-card";
import { PendingPermissions, type PermissionHold } from "@/features/sessions/permission-card";
import { pendingPermissionsOf } from "@/features/sessions/session-permissions";
import { composerAnswersQuestion, questionHoldsSend, sentOutcome } from "@/features/sessions/session-questions";
import { DeliveryPreviews, useDeliveryPreviews } from "@/features/sessions/delivery-preview-view";
import { nextDeliveryId } from "@/features/sessions/delivery-preview";
import { OutboxList } from "@/features/sessions/outbox-list";
import {
  afterSend,
  classifySendFailure,
  headSendable,
  newClientMessageId,
  prepareResend,
  readOutbox,
  SendUnknown,
  thrownFailure,
  timeoutSignal,
  withoutMessage,
  withState,
  type OutgoingMessage,
} from "@/features/sessions/send-receipts";
import { useOutboxResolution } from "@/features/sessions/use-outbox-resolution";
import { externalRefusal, externalSendBlock, useSpentRefusalReset, useTakenRefusalReset } from "@/features/sessions/send-block";
import { failureParts } from "@/features/sessions/auto-mode-failure";
import { AutoModeNotice } from "@/features/sessions/auto-mode-notice";
import { looksLikeLoginFailure, type OpenSession } from "@/features/sessions/continue-on-account";
import { FailedMessage } from "@/features/sessions/failed-message";
import { activeRests } from "@/features/accounts/account-rest";
import {
  accountsForProvider,
  isLocalAccountSignedOut,
  localAccountFor,
  localLoginOf,
  localLoginSignedOut,
  useAccounts,
  useQuota,
} from "@/features/accounts/use-accounts";
import type { DraftStore } from "@/features/sessions/stream-draft";
import { useInfoOf, useMachine, useMachineRuntime, useSessionRef } from "@/lib/machines/context";
import { sessionKey, type SessionRef } from "@/lib/machines/key";
import { machineStorageKey, readMachineItem } from "@/lib/machines/storage";
import { ActivityBar } from "@/features/sessions/activity-bar";
import type { Source } from "@/features/sessions/use-session-feed";
import { registerUnsavedState, useUnsavedState } from "@/lib/unsaved-state";

interface SendRequest {
  message: OutgoingMessage;
  /**
   * Typed into the composer and sent at once, rather than taken off the queue:
   * a refusal puts the text and attachments back where they were typed, when
   * the composer is still free.
   */
  typed?: boolean;
  /** The exact raw text the user typed before placeholder substitution. */
  typedText?: string;
  /** Attachments taken from the composer for this immediate send, held alive until settled. */
  attachments?: ComposerAttachment[];
  /** Lets go of the draft's attachment set the send holds while it is out (`DraftAttachments.hold`). */
  letGo?: () => void;
}

/**
 * Composer messages this *tab* is holding back, surviving reloads.
 *
 * Not the session's queue — that one lives in the resident, is reported as
 * `summary.resident.queuedMessages`, and is drawn by `ServerQueue`. The two
 * are named apart in the UI ("waiting to send" here, "queued in the session"
 * there) because they promise different things: a message here exists only in
 * this browser's localStorage and goes nowhere if the tab is closed, while one
 * there has been accepted and will run regardless.
 *
 * Since the server grew a real queue this one only covers what it cannot:
 *
 * - an attachment is still uploading, so there is nothing to POST yet;
 * - a one-shot Codex process is still running, because Codex has no resident
 *   or server-side queue;
 * - a send failed, and the rest is paused so the user sees the failure before
 *   the next message lands on top of it.
 *
 * Everything else is POSTed straight out and, for resident drivers, queued
 * server-side.
 */
function usePersistedQueue(
  session: SessionRef,
): [OutgoingMessage[], (q: OutgoingMessage[]) => void, { readonly current: OutgoingMessage[] }, SessionOutbox] {
  // `rh.queue.<source>.<id>` on the local machine, as it always was.
  const name = `queue.${session.source}.${session.id}`;
  const key = machineStorageKey(session.machine, name);
  const read = (): OutgoingMessage[] => {
    try {
      // Every older shape is read, every entry gets a message id, and one that
      // was in flight when the page went away comes back `unknown`.
      // An outbox an older tab wrote under the old key since is merged in.
      return readOutbox(JSON.parse(readMachineItem(safeLocalStorage(), session.machine, name) ?? "[]"));
    } catch {
      return [];
    }
  };
  // One for every composer of the session (`outbox-store.ts`), read as of its last change.
  const [queue, outbox] = useSessionOutbox(key, read);
  const ref = useMemo(() => ({ get current() { return outbox.current(); } }), [outbox]);
  return [queue, outbox.set, ref, outbox];
}

interface DraftTextApi {
  commitText: (value: string) => void;
}

/**
 * Owns the composer's live `text` state so keystrokes re-render only the text
 * box and send button instead of the whole `Composer` tree (activity bar,
 * queues, model/effort/permission pickers, quota, checklist).
 */
function ComposerDraftBox({
  draftKey,
  initialText,
  textRef,
  readyAttachmentsRef,
  draftSenderRef,
  draftApiRef,
  attachments,
  disabled,
  placeholder,
  placeholderImportant,
  onSubmit,
  tray,
  chips,
  rightChips,
  collapsedDanger,
  sendBase,
}: {
  draftKey: string;
  initialText: string;
  textRef: React.MutableRefObject<string>;
  readyAttachmentsRef: { readonly current: readonly StoredAttachment[] };
  draftSenderRef: React.MutableRefObject<object>;
  draftApiRef: React.MutableRefObject<DraftTextApi | null>;
  attachments: ComposerAttachments;
  disabled: boolean;
  placeholder: string;
  placeholderImportant?: boolean;
  onSubmit: () => void;
  tray?: ReactNode;
  chips: ReactNode;
  rightChips?: ReactNode;
  collapsedDanger?: string | null;
  sendBase: { disabled: boolean; label: string; busy: boolean; queues?: boolean };
}) {
  const [text, setTextState] = useState(initialText);
  useUnsavedState("session-draft", text.trim().length > 0);
  const prevDraftKeyRef = useRef(draftKey);

  useEffect(() => {
    const prev = prevDraftKeyRef.current;
    if (prev !== draftKey) {
      flushSessionDraft(prev);
      prevDraftKeyRef.current = draftKey;
      try {
        const next = readSessionDraftSnapshot(safeLocalStorage(), draftKey);
        textRef.current = next.text;
        setTextState(next.text);
      } catch {
        textRef.current = "";
        setTextState("");
      }
    }
    const unsubscribe = subscribeSessionDraft(
      draftKey,
      (snapshot) => {
        // The text alone: the attachments are one set for every pane of the
        // draft (`draft-attachments.ts`), never copied over from another's.
        textRef.current = snapshot.text;
        setTextState(snapshot.text);
      },
      draftSenderRef.current,
    );
    return () => {
      unsubscribe();
      flushSessionDraft(draftKey);
    };
  }, [draftKey, draftSenderRef, textRef]);

  useLayoutEffect(() => {
    draftApiRef.current = {
      commitText: (value: string) => {
        textRef.current = value;
        setTextState(value);
        writeSessionDraft(safeLocalStorage(), draftKey, value, readyAttachmentsRef.current, {
          sender: draftSenderRef.current,
        });
      },
    };
    return () => {
      draftApiRef.current = null;
    };
  }, [draftApiRef, draftKey, draftSenderRef, readyAttachmentsRef, textRef]);

  const handleTextChange = (value: string) => {
    textRef.current = value;
    setTextState(value);
    scheduleSessionDraftWrite(safeLocalStorage(), draftKey, value, readyAttachmentsRef.current, {
      sender: draftSenderRef.current,
    });
  };

  const handleTextLive = (value: string) => {
    textRef.current = value;
    setTextState(value);
  };

  return (
    <ComposerBox
      tray={tray}
      attachments={attachments}
      text={text}
      onText={handleTextChange}
      onTextLive={handleTextLive}
      disabled={disabled}
      onSubmit={onSubmit}
      placeholder={placeholder}
      placeholderImportant={placeholderImportant}
      chips={chips}
      rightChips={rightChips}
      shrinkLeft
      collapsible
      collapseResetKey={draftKey}
      collapsedDangerLabel={collapsedDanger}
      send={{ ...sendBase, disabled: sendBase.disabled || (!text.trim() && attachments.attachments.length === 0) }}
    />
  );
}

export const Composer = memo(function Composer({
  source,
  id,
  detail,
  drafts,
  subtasks,
  chat = false,
  live = true,
  onQueueChanged,
  onOpenSession,
}: {
  source: Source;
  id: string;
  detail: FeedState;
  /** The feed's draft store: what the agent is doing that the transcript does not show. */
  drafts: DraftStore;
  /** Computed once by the caller, which also draws the panel that lists them. */
  subtasks: LiveSubtask[];
  /** Instant chat: the server runs it under the chat persona with one tool and a fixed sandbox, so hide the permission pick. */
  chat?: boolean;
  /** The state is the session's as it is now (`FeedView.stateLive`): until it is, nothing goes for the reader. */
  live?: boolean;
  /** Re-read session state after a queue route changed it; `doubt`: not taken as current till then (a refusal it did not foresee). */
  onQueueChanged: (opts?: { doubt?: boolean }) => void;
  /** Show another session in this one's place (a continuation onto an account). */
  onOpenSession?: OpenSession;
}) {
  const { t } = useTranslation();
  const runtime = useMachineRuntime();
  const api = runtime.api;
  const session = useSessionRef(source, id);
  // What became of a decision is told by every request the state lists, not only by the cards drawn.
  useListedDecisions(session, detail.permissions, detail.questions);
  const draftKey = sessionDraftKey(session);
  const [initialDraft] = useState(() => {
    const storage = safeLocalStorage();
    claimSessionDraft(storage, session);
    return readSessionDraftSnapshot(storage, draftKey);
  });
  const [textRef] = useState(() => draftText(initialDraft.text));
  const draftSenderRef = useRef<object>({});
  const draftApiRef = useRef<DraftTextApi | null>(null);
  // Both CLIs' instant chats can read what a message attaches. Restore any
  // ready attachments that survived a reload alongside the draft text: one set
  // for every pane of the draft, which the draft is written from.
  const shared = useMemo(() => draftAttachments(draftKey, () => initialDraft.attachments ?? []), [draftKey, initialDraft]);
  const attachmentState = useComposerAttachments(() => restoredAttachments(shared.ready()), shared);
  const attachments = attachmentState.attachments;
  const readyAttachmentsKey = useMemo(() => JSON.stringify(storedAttachments(attachments)), [attachments]);
  const readyAttachmentsRef = useMemo(() => ({ get current() { return shared.ready(); } }), [shared]);
  // The machine's offline copy is read-only: nothing is queued for later
  // (architecture doc §4: no offline queue), so the composer is shut, not deferred.
  const readOnlyCopy = useShowingCopy();
  // A decision is made for the agent: not before the device's list says it is
  // still there (loading, failed, or being read again, it may be gone).
  const agent = useAcpAgentPresence(source === "acp", detail.summary.acpAgent);
  // So is an ACP session whose agent was removed: it is read, not continued,
  // until an agent with its id is added again — nothing waits for that. The
  // last list read that leaves the agent out keeps it shut while it is read
  // again or fails to be; its permission waits on the list as it is read now,
  // and says why.
  const shut = readOnlyCopy || agent?.gone === true;
  const permissionHold: PermissionHold | null =
    agent?.state !== "unknown"
      ? null
      : agent.why === "failed"
        ? { note: t("could not check that this session's agent is still set up"), retry: agent.retry }
        : { note: agent.why === "unnamed" ? t("this session does not say which agent it ran on") : t("checking that this session's agent is still set up…") };
  // Another device's session in the local app (its gateway, S1-7): nothing
  // here can go to it — not a message, a model or an attachment — until S2.
  const machine = useMachine();
  const otherDevice = useInfoOf(machine).readOnly === true;
  const mountedDraftRef = useRef(false);
  useEffect(() => {
    if (!mountedDraftRef.current) {
      mountedDraftRef.current = true;
      return;
    }
    try {
      writeSessionDraft(localStorage, draftKey, textRef.current, readyAttachmentsRef.current, {
        sender: draftSenderRef.current,
      });
    } catch {
      // Accessing localStorage itself can be blocked; the in-memory draft still works.
    }
  }, [draftKey, readyAttachmentsKey]);
  const setTextImmediate = (value: string) => {
    if (draftApiRef.current) {
      draftApiRef.current.commitText(value);
      return;
    }
    textRef.current = value;
    try {
      writeSessionDraft(localStorage, draftKey, value, readyAttachmentsRef.current, {
        sender: draftSenderRef.current,
      });
    } catch {
      // Accessing localStorage itself can be blocked; the in-memory draft still works.
    }
  };
  const sendHint = useSendHint();

  // Without the machine's own state (`useMachineStateIn`) what the session
  // last ran with and which account it runs on are not known, so the choice
  // below stands on defaults until the live state arrives (`accountReady = stateIn`).
  // On the copy the composer is shut anyway; over a window drawn from it while
  // the machine is asked, or the copy's state still held once the page is back
  // on the machine, the text stays editable and nothing leaves until then.
  const stateIn = useMachineStateIn(detail);
  // The models offered are the ones the account this session is *bound to* may
  // run — the same value `ComposerQuota` below is given, for the same reason.
  const choice = useComposerChoice(source, id, detail.cliChoice, detail.account?.id ?? null, undefined, detail.summary.acpAgent, detail.summary.resident?.turbo ?? null, detail.summary.resident?.phase ?? null, stateIn);
  const { activeModel, activeEffort, activePermission } = choice;
  const canSend = detail.canSend && stateIn;
  // Once a turn produces a non-error assistant reply, mark the working model
  // verified for this fallback account so the yellow fallback warning clears.
  const hasSuccessfulReply = useMemo(
    () => detail.items.some((item) => item.role === "assistant" && !item.isError),
    [detail.items],
  );
  const observedModel = detail.cliChoice?.model ?? null;
  useEffect(() => {
    if (!stateIn || !hasSuccessfulReply) return;
    const accountKey = source === "acp" ? "" : (detail.account?.id ?? "__local__");
    if (observedModel) {
      recordVerifiedFallbackModel(machine, source, accountKey, observedModel);
    }
    if (!activeModel.id || !observedModel || !modelDrift(activeModel.id, observedModel)) {
      recordVerifiedFallbackModel(machine, source, accountKey, activeModel.id);
    }
  }, [stateIn, hasSuccessfulReply, machine, source, detail.account?.id, observedModel, activeModel.id]);

  // The checklist sidecar is only ever rewritten by a tool call, so the number
  // of calls in the window is the cheapest "it may have changed" signal there
  // is. Loading earlier history moves it too; the chip debounces, so the extra
  // refetch costs one stat of a small file.
  const toolTick = useMemo(
    () => detail.items.reduce((n, i) => n + (i.kind === "tool_use" ? 1 : 0), 0),
    [detail.items],
  );

  const [queue, setQueue, queueRef, outbox] = usePersistedQueue(session);
  // Enter pressed while an upload is still in flight: that message goes as soon as it lands.
  // Asked each render while pressed: if `submit()` returns early while `send.isPending`,
  // `questionPending`, `shut`, or `!stateIn` holds, the next render once those clear retries automatically.
  // And as what it was pressed as: a message, or the answer to the question then open (`usePressedSend`).
  const asking = questionAsked(composerAnswersQuestion({ questions: detail.questions, permissions: detail.permissions, row: detail.summary }), detail.questions);
  const pressedSend = usePressedSend(attachmentState, textRef, asking, (pressed, held, queue) => submit({ text: pressed.text, attachments: held, queue, answer: pressed.as.kind === "answer" }));
  const sendQueued = pressedSend.waiting;

  const deliveryQueue = useMemo(() => detail.summary.resident?.queuedMessages ?? [], [detail.summary.resident]);
  const delivery = useDeliveryPreviews(sessionKey(session), {
    items: detail.items, startIndex: detail.startIndex, totalItems: detail.totalItems, queue: deliveryQueue,
    // Codex and the ACP agent write every queued message into the transcript when it
    // runs; claude folds a steered one into its turn without an echo.
    receipts: detail.receipts, adoptQueue: source !== "claude",
  }, true);
  // Guards the window between `mutate` being called and `isPending` becoming
  // observable. The drain below is level-triggered, so that window is a render
  // it could fire in twice — and because `dispatchNext` marks the head as
  // sending synchronously, the second shot would not be a duplicate but
  // something worse: message #2 overtaking #1 on the wire. A second press of
  // send in that window is the same race (`submit`). The lock is the
  // session's outbox's (`outbox.take`): every pane of the session holds the one.
  // Every message carries the id it was created with (`clientMessageId`), so a
  // retry of one the server already has is answered, not run again — see
  // `send-receipts.ts`. It stays in the outbox until the server has said yes.
  const send = useMutation({
    // Never paused while the browser says it is offline, to go later on its
    // own past every gate and every change since: it goes, or fails, now.
    networkMode: "always",
    onMutate: ({ message }: SendRequest) => {
      const receiptId = nextDeliveryId();
      delivery.change({ type: "start", entry: {
        id: receiptId, text: message.text, after: detail.totalItems, sending: true,
        attachments: (message.images?.length ?? 0) + (message.files?.length ?? 0),
        clientMessageId: message.clientMessageId,
        resend: { text: message.text, images: message.images, files: message.files },
      } });
      return receiptId;
    },
    mutationFn: async ({ message }: SendRequest) => {
      const release = registerUnsavedState("session-draft");
      try {
        let res;
        try {
          res = await api.POST("/api/sessions/{source}/{id}/message", {
            params: { path: { source, id } },
            body: {
              text: message.text,
              ...(message.images?.length ? { images: message.images } : {}),
              ...(message.files?.length ? { files: message.files } : {}),
              // Omitted when empty: an ACP agent may choose its own model or publish
              // no permission modes, and refuses a message that names an unsupported value.
              ...(activeModel.id ? { model: activeModel.id } : {}),
              // Omitted, not null: a model with no effort ladder refuses `--effort`
              // outright, and the flag is only built when a value is present.
              ...(activeEffort ? { effort: activeEffort } : {}),
              ...(activePermission ? { permission: activePermission } : {}),
              clientMessageId: message.clientMessageId,
            },
            signal: timeoutSignal(),
          });
        } catch (error) {
          // No answer at all. It may well have arrived; it is not a failure.
          throw new SendUnknown(thrownFailure(error));
        }
        if (!res.response.ok) {
          const failure = { kind: "http" as const, status: res.response.status, body: res.error };
          if (classifySendFailure(failure) === "unknown") throw new SendUnknown(failure);
          // ApiError, not Error: an `external_session` refusal carries the sentence
          // the block below shows.
          throw new ApiError(res.error);
        }
        return res.data;
      } finally {
        release();
      }
    },
    onSuccess: (data, request, receiptId) => {
      const outcome = sentOutcome(data);
      if (receiptId) {
        // Taken as the answer to the question the agent was blocked on. The
        // question card is where it now shows — "answered", with these words
        // — and the transcript will never echo it as a message of its own, so
        // a preview here would sit waiting for an echo that is not coming.
        // Anything else is an ordinary accepted message, queued or not —
        // including one the notice promised as an answer and the server could
        // not take as one.
        if (outcome === "answered") delivery.change({ type: "dismiss", id: receiptId });
        else delivery.change({ type: "accepted", id: receiptId, queueId: data?.qid });
      }
      // The question this screen thought was open is not: answered from
      // another screen, stopped, or still being reconnected. Ask for the state
      // now rather than at the next frame, so the card settles, the notice goes,
      // and the message shows in the queue it actually joined.
      if (outcome === "queued instead") onQueueChanged();
      request.attachments?.forEach((a) => a.preview && URL.revokeObjectURL(a.preview));
      setQueue(afterSend(queueRef.current, request.message.clientMessageId, "accepted"));
      // Transcript and injection state arrive over the session websocket.
    },
    onError: (error, request, receiptId) => {
      if (receiptId) delivery.change({ type: "failed", id: receiptId });
      const outcome = error instanceof SendUnknown ? "unknown" : "refused";
      // Another instance's, the device says, maybe of a session the frames gave back since: nothing goes on that state till it is read again.
      if (externalRefusal(error) !== null) onQueueChanged({ doubt: true });
      // Refused means nothing was enqueued, so a typed message (text and
      // attachments) goes back where it was typed. Unknown means it may have
      // been, so it stays in the outbox — never in the composer, where sending
      // it again would be a new message.
      const restored = outcome === "refused" && request.typed === true && restoreTyped(request);
      if (!restored) {
        request.attachments?.forEach((a) => a.preview && URL.revokeObjectURL(a.preview));
      }
      setQueue(afterSend(queueRef.current, request.message.clientMessageId, outcome, restored));
    },
    // The mutation's own, not the call's: it runs whatever became of the
    // observer (a `reset`, a remount), so the lock is never left taken.
    onSettled: (_data, _error, request) => {
      request.letGo?.();
      outbox.release();
    },
  });
  // With the lock taken: a send that never started lets it go, and its message waits for ▶ (`unsent`).
  // The draft's set is held while it is out: a pane opened again meanwhile draws the one a refusal is put back into.
  const startSend = (request: SendRequest) => {
    const letGo = shared.hold();
    try {
      send.mutate({ ...request, letGo });
    } catch {
      letGo();
      outbox.release();
      setQueue(withState(queueRef.current, request.message.clientMessageId, "unsent"));
    }
  };

  // A refused typed message (including any attachments), back into a composer
  // nobody has typed or attached into since.
  const restoreTyped = (request: SendRequest): boolean => {
    try {
      const currentDraft = readSessionDraftSnapshot(localStorage, draftKey);
      if (currentDraft.text !== "" || (currentDraft.attachments?.length ?? 0) > 0) return false;
    } catch {
      return false;
    }
    if (attachments.length > 0) return false;
    const toRestore = request.attachments ?? [];
    // No room beside another pane's uploads under way: it stays in the queue, paths and all.
    if (toRestore.length > 0 && attachmentState.putBack(toRestore, request.message.clientMessageId) === null) return false;
    setTextImmediate(request.typedText ?? request.message.text);
    return true;
  };

  const { check: checkReceipts, checking: checkingReceipts } = useOutboxResolution({
    source,
    id,
    outbox: queue,
    outboxRef: queueRef,
    setOutbox: setQueue,
    receipts: detail.receipts,
    // The server had it after all. One still waiting in its queue is shown by
    // that queue and then by the preview; one already handed over is in the
    // transcript, where a preview would only wait for an echo that has passed.
    onAdopted: ({ message, receipt }) => {
      if (receipt.status !== "queued") return;
      delivery.change({ type: "start", entry: {
        id: nextDeliveryId(), text: message.text, after: detail.totalItems, sending: false,
        attachments: (message.images?.length ?? 0) + (message.files?.length ?? 0),
        clientMessageId: message.clientMessageId, receipt: receipt.status,
        ...(receipt.qid ? { queueId: receipt.qid } : {}),
        resend: { text: message.text, images: message.images, files: message.files },
      } });
    },
  });

  // An `external_session` refusal describes the moment it was made, not the
  // session, and a spent one would keep the read-only block over a composer that
  // can send again (`useSpentRefusalReset`).
  useSpentRefusalReset(detail.summary.scope, send);
  useTakenRefusalReset(send, queue);

  const interrupt = useMutation({
    networkMode: "always",
    mutationFn: async () => {
      const res = await api.POST("/api/sessions/{source}/{id}/interrupt", {
        params: { path: { source, id } },
      });
      if (res.error) throw new Error(res.error.error);
    },
  });
  const [codexSteering, setCodexSteering] = useState(false);

  const injectionRunning = detail.injection?.state === "running";
  // Legacy Codex exec runs inherited during an upgrade still need a
  // two-step handoff: end that process, then let the ordinary queue
  // drain start a continuation against the same thread. Keep the requested
  // state until the running frame actually clears; the interrupt route returns
  // before the child has necessarily exited. App Server sessions accept sends
  // while busy and use the native steer action in ServerQueue instead.
  useEffect(() => {
    if (!injectionRunning) setCodexSteering(false);
  }, [injectionRunning]);
  // The resident is asked first and the injection record second. For a claude
  // session they are the same fact seen twice, but only the resident sees the
  // half a turn spends `starting`, and only the injection record covers codex,
  // which has no resident at all. Either one saying "running" is running — which
  // is the whole of the "it said the task finished while it was thinking" bug.
  const banner = effectiveActivityBanner(activityBanner(detail.summary, injectionRunning), { source, picked: activePermission, resident: residentOf(detail.summary), turnRunning: injectionRunning, turboRestarting: choice.turboRestarting });
  const interrupted = detail.injection?.state === "failed" && detail.injection.interrupted;
  const failed = injectionFailurePausesQueue(detail.injection);
  // Calls auto mode left unchecked, and what else the turn failed on: each has its own line.
  const { unchecked, other: failure } = failureParts(failed ? detail.injection?.error : null);
  // A message that failed on the local login, while that login is signed out or
  // resting (or the failure says it was the credential): the session cannot go
  // on as it is, so the failure line offers to carry it onto an account — or,
  // with no account stored yet, the way to add one.
  const { data: accountList } = useAccounts();
  const { data: quota } = useQuota();
  const claudeAccounts = accountsForProvider(accountList?.accounts ?? [], "claude");
  const claudeManagedAccounts = claudeAccounts.filter((a) => a.kind !== "local");
  const claudeLocal = localAccountFor(claudeAccounts, "claude");
  const claudeLocalQuota = claudeLocal ? quota?.accounts.find((a) => a.id === claudeLocal.id) : undefined;
  const localLogin = localLoginOf(accountList, "claude");
  const localStuckByRest = claudeLocal
    ? activeRests(claudeLocal).length > 0
    : activeRests(localLogin ?? undefined).length > 0;
  const localSignedOut = claudeLocal
    ? isLocalAccountSignedOut(claudeLocal, claudeLocalQuota)
    : localLoginSignedOut(localLogin);
  const localLoginStuck =
    failed &&
    (!unchecked || failure !== null) &&
    !!onOpenSession &&
    source === "claude" &&
    detail.claudeRoot === "local" &&
    detail.summary.scope === "owned" &&
    (looksLikeLoginFailure(failure) ||
      localStuckByRest ||
      (localSignedOut && !failure?.includes("error_during_execution")));
  const continueOffered = localLoginStuck && claudeManagedAccounts.length > 0;
  const addAccountOffered = localLoginStuck && !!accountList && claudeManagedAccounts.length === 0;
  // An actual failure pauses the queue so it can be reviewed. A user interrupt
  // does not: abandoning the current turn is often done specifically so the
  // correction already queued behind it can run. A POST refusal still pauses,
  // because the level-triggered drain would otherwise retry it forever: for every pane, as `refused` in the outbox.
  // A send with no answer is not a failure: it holds the queue as `unknown`
  // (see `headBlocked` below) without calling the queue paused.
  const sendUnknown = send.error instanceof SendUnknown;
  const sendRefused = send.isError && !sendUnknown;
  const queuePaused = (failed || sendRefused || queue.some((m) => m.state === "refused")) && queue.length > 0;
  // The agent is blocked on a question, so what goes in next is its answer:
  // the server takes a message sent now as the question's free-text answer
  // rather than queueing it behind the turn that is waiting for it. The notice
  // says so whenever that is true; the button and the placeholder when *this*
  // message will go as it — typed, it goes past what this tab still holds,
  // none of which was written as the answer (`composerSendGates`).
  //
  // A `pending` question holds sending altogether: the field stays typable
  // (its draft is kept), but the answer belongs in the card, and a message
  // sent from here would be taken as the answer by the server whatever the
  // button says — with a non-empty queue it says "add to queue", yet the route
  // still answers the question with it. It holds from the moment the record
  // opens, before its card is drawn, so nothing typed in the meantime slips in
  // as the answer. Once the question settles, sending comes back. An `expired`
  // one blocks nothing and is not this; nor is a record no card can draw (no
  // `tool_use` id), for which this box is the only way to answer
  // (`questionHoldsSend`).
  //
  // Only the words (and attachments) go in as the answer. The model, effort and
  // permission pickers below stay as they are and are still sent, but the
  // server sets them aside for an answer: they describe a process, and the one
  // answering is blocked mid-turn and cannot change. They take effect with the
  // next message that starts a turn, which is why nothing here claims more.
  const pendingPermissions = pendingPermissionsOf(detail.permissions);
  const answering = asking !== undefined;
  const questionPending = questionHoldsSend(detail.questions);
  // What this tab has queued is held, as being shut holds it, while any
  // question waits or the state is not known as it is (`composerSendGates`).
  const gates = composerSendGates({ answering, questionPending, shut, live, agentUnknown: agent?.state === "unknown", canSend });
  const { held, sendsAnswer } = gates;
  const queueHeadAction = localQueueHeadAction({
    source,
    canSend,
    injectionRunning,
    sending: send.isPending,
    steering: codexSteering,
    held,
  });
  const willQueue =
    !sendsAnswer &&
    stateIn &&
    (gates.unsure ||
      willQueueSend({
        canSend,
        localQueue: queue.length,
        row: detail.summary,
        injectionRunning,
      }));
  // The floating panel over the transcript names every live child, so the
  // strip's own one-liner would be the same sentence twice on one screen. It
  // keeps the line only for the case the panel stays away from: a turn in
  // flight whose children the loaded window cannot see.
  const panel = backgroundPanel({ row: detail.summary, subtasks, injectionRunning });
  const subtask = banner && !panel ? (subtasks.at(-1) ?? null) : null;
  // `injection.startedAt` has been on the wire since injections existed and
  // nothing had ever read it; it is the only clock that knows when the *user's
  // message* went in rather than when the transcript happened to gain a line —
  // while that injection is running. See `workingProgress` for the rest.
  const injection = detail.injection;
  const resident = residentOf(detail.summary);
  const progress = useMemo(
    () => workingProgress(detail.items, injection, resident),
    [detail.items, injection, resident],
  );

  // The entry stays in the outbox, marked `sending`, until the server answers:
  // a page closed mid-send then knows to ask about it, rather than forgetting it.
  const dispatchEntry = (entry: OutgoingMessage | undefined) => {
    // The head as it is now, in whichever pane it was drawn: one taken back since is not sent.
    const head = queueRef.current[0];
    if (entry === undefined || head?.clientMessageId !== entry.clientMessageId || !canSend || held || send.isPending || !outbox.take()) {
      return;
    }
    // `unsent` keeps its id, `failed` gets a new one; see `prepareResend`.
    const message = prepareResend(entry);
    setQueue(queueRef.current.map((queued) =>
      queued.clientMessageId === entry.clientMessageId ? { ...message, state: "sending" as const } : queued));
    startSend({ message });
  };
  const dispatchNext = () => dispatchEntry(queueRef.current[0]);

  // Drain the local queue whenever it *can* be drained, rather than on the
  // moment the session becomes sendable. See `queue-drain.ts`: the edge this
  // used to wait for stopped happening the day a busy resident started
  // accepting messages, and a queued message would then sit there until
  // somebody pressed ▶.
  useEffect(() => {
    if (
      shouldDrainQueue({
        queued: queue.length,
        canSend,
        failed,
        sendFailed: sendRefused,
        sending: send.isPending,
        // Never past a message whose fate is unknown, or one waiting on a decision.
        headBlocked: !headSendable(queue),
        held,
      })
    ) {
      dispatchNext();
    }
  });

  const { anyFailed } = attachmentState;
  useUnsavedState("session-draft", attachments.length > 0 || sendQueued || send.isPending || queue.length > 0);

  // A press (no `batch`), or a pressed one whose uploads have landed (`queue`: it may not go past the queue;
  // `answer`: it goes now as the answer, or not yet): whether it went.
  const submit = (batch?: { text: string; attachments: ComposerAttachment[]; queue: boolean; answer: boolean }): boolean => {
    const submittedText = batch?.text ?? textRef.current;
    const message = submittedText.trim();
    // As of the last change, not the last render: a second press before the
    // next render finds the attachments the first one took already gone.
    const attached = batch?.attachments ?? attachmentState.latest();
    if (
      (!message && attached.length === 0) ||
      send.isPending ||
      shut ||
      !stateIn ||
      questionPending ||
      anyFailed
    ) {
      return false;
    }
    if (attached.some((a) => a.status === "uploading")) {
      // Uploads are already racing; this message goes the moment they land.
      // As the button reads now: the answer, or a message (to the queue, or not).
      const as = gates.sendsAnswer ? { kind: "answer" as const, to: asking ?? null } : { kind: "message" as const, queue: willQueue };
      pressedSend.press({ text: submittedText, keys: attached.map((a) => a.key), as });
      return false;
    }

    const submittedAttachments = [...attached];
    const { images, files } = attachmentPaths(submittedAttachments);
    // Not while another pane has a send out: a message joins the queue; an answer (as pressed) waits in the box, for that question, never queued as a message.
    const asAnswer = batch ? batch.answer : gates.sendsAnswer;
    const immediate = asAnswer ? gates.sendsAnswer && outbox.take() : !batch?.queue && gates.typedGoesNow(queueRef.current.length) && outbox.take();
    if (asAnswer && !immediate) {
      if (!batch) pressedSend.press({ text: submittedText, keys: attached.map((a) => a.key), as: { kind: "answer", to: asking ?? null } });
      return false;
    }
    // Keep preview object URLs alive while the request is in flight so a
    // refusal can put the attachments straight back into the composer; a
    // queued message carries paths, not previews.
    attachmentState.take(submittedAttachments.map((a) => a.key), immediate);
    // Named here, once: every retry of this message is the same message.
    const out: OutgoingMessage = {
      clientMessageId: newClientMessageId(),
      text: message || t("Please look at the attached file(s)."),
      images: images.length > 0 ? images : undefined,
      files: files.length > 0 ? files : undefined,
    };
    // The outbox holds it from here on, so the draft goes: a reload mid-send
    // must find it in one place, not in the outbox *and* the composer. Not
    // what was typed after a press, though: that is the next message.
    if (!batch || textRef.current === submittedText) setTextImmediate("");
    // Busy, or already queued messages waiting: preserve order by appending.
    if (!immediate) {
      setQueue([...queueRef.current, out]);
      return true;
    }
    setQueue([...queueRef.current, { ...out, state: "sending" }]);
    startSend({ message: out, typed: true, typedText: submittedText, attachments: submittedAttachments });
    return true;
  };

  if (otherDevice) {
    return (
      <div data-testid="composer-read-only" className="pb-safe shrink-0 border-t border-border bg-panel p-3">
        <p className="font-mono text-2xs leading-4 text-muted">{t("read-only here: this session is on another device")}</p>
      </div>
    );
  }
  const block = externalSendBlock({
    scope: detail.summary.scope,
    sendBlockReason: detail.sendBlockReason,
    refusal: externalRefusal(send.error),
  });
  if (block) {
    return (
      <div className="pb-safe shrink-0 border-t border-border bg-panel p-3">
        <p data-signal="warn" className="font-mono text-2xs leading-4 text-warn-fg">
          {block.reason ?? t("this session belongs to another instance")}
        </p>
      </div>
    );
  }

  return (
    <div className="pb-safe relative shrink-0 border-t border-border bg-panel">
      <ActivityBar
        source={source}
        background={resident?.background}
        banner={banner}
        subtask={subtask}
        progress={progress}
        drafts={drafts}
        stopping={interrupt.isPending}
        onStop={bannerCanStop(banner) ? () => interrupt.mutate() : undefined}
      />
      {/* Decided only where the session can be reached: on a copy, or with its agent gone, shown and not offered. */}
      <PendingPermissions
        permissions={pendingPermissions}
        session={readOnlyCopy || agent?.state === "removed" || !stateIn ? undefined : { source, id }}
        // Not on a state that is not the session's as it is now, either; it can be read again at once.
        hold={permissionHold ?? (live ? null : { note: t("waiting for the session's state as it is now…"), retry: onQueueChanged })}
      />
      <AnswerNotice show={answering} blocked={questionPending} />
      <DroppedAnswerNotice show={pressedSend.dropped} />
      <RotationNotice source={source} id={id} rotation={detail.rotation} />
      {interrupted && (
        <div className="border-t border-border px-4 py-1 font-mono text-2xs text-muted">
          {t("message cancelled")}
        </div>
      )}
      {failure && <FailedMessage id={id} error={failure} onOpenSession={continueOffered ? onOpenSession : undefined} addAccount={addAccountOffered} />}
      {unchecked && <AutoModeNotice source={source} id={id} choice={canSend ? choice : null} />}
      {sendRefused && (
        // `errorText`, not `.message`: an `ApiError`'s message is the bare
        // machine token, so a refused send used to read `external_session` at a
        // user while the server had written a whole sentence for them.
        <div data-signal="failed" className="border-t border-border px-4 py-1 font-mono text-2xs whitespace-pre-wrap text-danger shadow-[inset_2px_0_0_var(--color-danger)]">
          {t("send failed:")} {errorText(send.error)}
        </div>
      )}
      {sendUnknown && queue.some((message) => message.state === "unknown") && (
        <div data-signal="unknown" className="border-t border-border px-4 py-1 font-mono text-2xs text-warn-fg shadow-[inset_2px_0_0_var(--color-warn)]">
          {t("no answer from the server — the message is kept below until it is clear whether it arrived")}
        </div>
      )}
      {/* The server's queue, then this tab's. They are drawn apart and named
          differently on purpose: everything below has been accepted and will
          run whether or not this browser is open, and everything above is
          still only a note to self. The order between them is also the order
          they run in — the local queue drains into the server one. */}
      <DeliveryPreviews
        messages={delivery.previews}
        // Dropped by the server: back into the queue as a new message, since
        // the old id already has an answer on file.
        onRequeue={(preview) => {
          if (!preview.resend) return;
          setQueue([...queueRef.current, { ...preview.resend, clientMessageId: newClientMessageId() }]);
          delivery.change({ type: "dismiss", id: preview.id });
        }}
        onDismiss={(previewId) => delivery.change({ type: "dismiss", id: previewId })}
      />
      <ServerQueue
        source={source}
        id={id}
        resident={residentOf(detail.summary)}
        receipts={detail.receipts}
        settings={{ cli: detail.cliChoice, picked: choice }}
        blockedByPrompt={pendingPermissions.length > 0 || detail.summary.asking === true || answering || questionPending}
        onChanged={onQueueChanged}
        onDropped={(queueId) => delivery.change({ type: "drop", queueId })}
      />
      <OutboxList
        queue={queue}
        paused={queuePaused}
        steering={codexSteering}
        headAction={queueHeadAction}
        held={held}
        checking={checkingReceipts}
        onSendHead={dispatchNext}
        onSteerHead={() => {
          setCodexSteering(true);
          interrupt.mutate(undefined, { onError: () => setCodexSteering(false) });
        }}
        onResend={(message) => {
          // The head goes now, past a refusal's pause, as ▶ always did; one
          // further back waits its turn as an ordinary queued message.
          if (message === queueRef.current[0]) dispatchEntry(message);
          else setQueue(queueRef.current.map((queued) => (queued === message ? prepareResend(message) : queued)));
        }}
        onCheck={checkReceipts}
        onRemove={(message) => setQueue(withoutMessage(queueRef.current, message.clientMessageId))}
      />
      {anyFailed && (
        <div data-signal="failed" className="border-t border-border px-4 py-1 font-mono text-2xs text-danger shadow-[inset_2px_0_0_var(--color-danger)]">
          {attachments.find((a) => a.error)?.error ?? t("upload failed")} — {t("remove the failed attachment to send")}
        </div>
      )}
      {stateIn && !chat && <PermissionPendingBar source={source} id={id} choice={unchecked && canSend ? { ...choice, permissionSaveError: null } : choice} resident={resident} hasPendingApproval={pendingPermissions.length > 0 || questionPending} turnRunning={injectionRunning} onChanged={onQueueChanged} />}
      <div className="px-4 pt-2 pb-3 max-md:px-2 max-md:pt-1.5 max-md:pb-2">
        {stateIn && <ModelChangeNotice change={choice.modelChange} onDismiss={choice.dismissModelChange} />}
        {chat && (source === "claude" || source === "codex") && (
          <p data-attachment-hint="" className="mb-1.5 px-2.5 font-mono text-2xs text-faint">
            {t("instant chats take PNG/JPEG/GIF/WebP images up to 5 MB and UTF-8 text files up to 100 KB — other files are refused")}
          </p>
        )}
        <SessionTrayStateProvider source={source} id={id} detail={detail} toolTick={toolTick} stateIn={stateIn}>
          <ComposerDraftBox
            draftKey={draftKey}
            initialText={textRef.current}
            textRef={textRef}
            readyAttachmentsRef={readyAttachmentsRef}
            draftSenderRef={draftSenderRef}
            draftApiRef={draftApiRef}
            attachments={{ ...attachmentState, heldBack: queue.some((m) => m.clientMessageId === attachmentState.heldBackFor) ? attachmentState.heldBack : 0 }}
            disabled={shut}
            onSubmit={() => void submit()}
            placeholderImportant={shut || !stateIn || questionPending || !canSend}
            placeholder={
              shut
                ? (detail.sendBlockReason ?? t("the device is offline — this is a read-only copy"))
                : !stateIn
                  ? t("loading session…")
                  : questionPending
                    ? t("answer the question above first")
                    : canSend
                      ? withSendHint(sendsAnswer ? t("type your answer…") : t("send a message to this session…"), sendHint)
                      : `${detail.sendBlockReason ?? t("session is busy")} — ${t("messages are queued")}`
            }
            tray={<SessionComposerTray />}
            chips={<>{stateIn && <ComposerChoiceChips source={source} choice={choice} permission={false} />}<SessionNarrowSummaryChip /></>}
            rightChips={stateIn && !chat && <ComposerPermissionChip source={source} choice={choice} resident={resident} hasPendingApproval={pendingPermissions.length > 0 || questionPending} turnRunning={injectionRunning} iconOnlyNarrow />}
            collapsedDanger={stateIn && !chat ? collapsedDangerLabel(choice, resident, t) : null}
            sendBase={{
              disabled: send.isPending || shut || !stateIn || questionPending || anyFailed,
              label: sendsAnswer ? t("send as your answer") : willQueue ? t("add to queue") : t("send"),
              busy: send.isPending || sendQueued,
              queues: willQueue,
            }}
          />
        </SessionTrayStateProvider>
      </div>
    </div>
  );
});
