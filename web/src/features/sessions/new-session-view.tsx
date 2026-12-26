/*
 * A new session: an empty session view, the same header and composer as any
 * session's, that becomes the session once its first message is sent.
 *
 * It is a route (`/sessions/new`, and `/m/<device>/sessions/new` for another
 * device) and pane content (`{kind: "new-session"}`), and on a phone it is the
 * same full-screen view as a session. The composer is the session composer
 * (`composer-box.tsx`) — attachments pasted, dropped or picked, the draft kept
 * across reloads — with two chips only a session about to start has: which
 * agent, in which directory (and, on a page with more than one device, which
 * device). Under it, the directories the device's sessions ran in.
 *
 * Laid out as a new chat is (docs/ui-spec.md §3): one column as wide as the
 * transcript's measure, the question and the composer about the middle of the
 * view and the directories right under the composer; the composer's top never
 * moves while it grows. On a phone the composer is pinned to the bottom, where
 * the keyboard is, and the directories scroll above it.
 *
 * Sending starts the session with the message and its attachments; the view
 * shows the message as pending, and once the session is listed it is replaced
 * by the session itself — the same place, the URL or the pane content swapped
 * — whose composer carries the message on as pending until the transcript has
 * it (`seedDeliveryPreview`).
 */
import { useSearch } from "@tanstack/react-router";
import { CaretLeftIcon } from "@phosphor-icons/react";
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { useMediaQuery } from "usehooks-ts";
import { MachineLink, useMachineNavigate } from "@/app/machine-route";
import { Notice } from "@/components/notice";
import { LiveDot } from "@/components/live-dot";
import { AccountPicker } from "@/features/accounts/account-picker";
import { useStartRecheck, withoutAccount } from "@/features/accounts/use-accounts";
import { canStartOn, DevicePicker, deviceNote, readOnlyHere } from "@/features/machines/device-picker";
import { errorText } from "@/api/errors";
import { cn } from "@/lib/cn";
import { useUnsavedState } from "@/lib/unsaved-state";
import { safeLocalStorage } from "@/lib/storage";
import { basename } from "@/lib/format";
import { useEnsureLive, useHomeMachine, useInfoOf, useMachine, useOpenMachines } from "@/lib/machines/context";
import { sessionKey, type MachineKey } from "@/lib/machines/key";
import {
  ComposerBox,
  restoredAttachments,
  storedAttachments,
  useComposerAttachments,
  useSendHint,
  withSendHint,
  type ComposerAttachment,
} from "./composer-box";
import { ComposerChoiceChips, ComposerPermissionChip, ModelChangeNotice, useComposerChoice, useComposerStart } from "./composer-controls";
import { ComposerTrayTop } from "./composer-tray";
import { DeliveryPreviews, seedDeliveryPreview } from "./delivery-preview-view";
import { nextDeliveryId, type DeliveryPreview } from "./delivery-preview";
import { AttachmentNotices, usePressedStart } from "./use-pressed-start";
import { DirectoryChip, DirectoryList } from "./directory-list";
import { SessionHeader } from "./session-header";
import type { NewSessionSearch } from "./new-session-open";
import {
  applyNewSessionPrefill,
  clearNewSessionDraft,
  prefillFromSearch,
  readNewSessionDraft,
  rememberDevice,
  writeNewSessionDraft,
  type NewSessionPrefill,
} from "./new-session";
import { agentKey, parseAgentKey, type CreationAttempt, type NewConversation, type SessionSource } from "./new-session-flow";
import { useCreateConversation, type AcceptedConversation } from "./use-create-conversation";
import { AgentSelect } from "./agent-select";
import { StartNotices } from "./start-notices";
import { useAccountChoice } from "./use-account-choice";
import { useAgentChoices } from "./use-agent-choices";
import { useDirectoryChoice } from "./use-directory-choice";
import { agentsSearch } from "@/features/settings/agents/agents-tabs";

/** A message on its way to becoming a session's first. */
interface Starting {
  text: string;
  images: string[];
  files: string[];
  /** The composer as it was, for a start the server refused. */
  composer: { text: string; attachments: ComposerAttachment[] };
  /** The server took it: a session is on its way. */
  accepted: boolean;
}

/** The column the view is laid out in: the transcript's 48em measure, centred (docs/ui-spec.md §3). */
const COLUMN = "mx-auto w-full max-w-[48rem]";

/**
 * The empty session view on the view's device (`useMachine()`). The caller
 * keys it by the device: everything here — the draft, the directories, the
 * accounts — is that device's.
 */
export function NewSessionView({
  prefill = null,
  paneActions,
  onCreated,
  onDevice,
}: {
  /**
   * A directory, a first message or an agent to open with ("new session here",
   * the desktop app's first run), over the draft's. Taken when the view mounts,
   * and again each time a new object is passed.
   */
  prefill?: NewSessionPrefill | null;
  /** Split-pane controls, in the title row as a session's are. */
  paneActions?: ReactNode;
  /** The session is listed: show it in this view's place. */
  onCreated: (source: SessionSource, id: string) => void;
  /** Start on another device instead; the device chip is offered only with it. */
  onDevice?: (machine: MachineKey) => void;
}) {
  const { t } = useTranslation();
  const machine = useMachine();
  const info = useInfoOf(machine);
  const openMachines = useOpenMachines();
  const several = openMachines.length > 1;
  const writableDevices = openMachines.filter((m) => !readOnlyHere(m)).length;
  // Starting a session is using the device itself, not reading its copy.
  useEnsureLive();

  const [draft] = useState(() => applyNewSessionPrefill(readNewSessionDraft(safeLocalStorage(), machine), prefill));
  const [text, setText] = useState(draft.text);
  const [pickedSource, setSourceState] = useState<SessionSource>(draft.source);
  const [pickedAcpAgent, setAcpAgent] = useState<string | null>(draft.source === "acp" ? (draft.acpAgent ?? null) : null);
  // null while untouched (automatic rotation); an account UUID when explicitly picked.
  const [accountChoice, setAccountChoice] = useState<string | null>(draft.account || null);
  const attachments = useComposerAttachments(() => restoredAttachments(draft.attachments));
  // The composer as of the latest render, for a start accepted after it.
  const composerNow = useRef({ text, attachments: attachments.attachments });
  composerNow.current = { text, attachments: attachments.attachments };
  const attempt = useRef<CreationAttempt | null>(draft.attempt);
  const [starting, setStarting] = useState<Starting | null>(null);
  const composerRegion = useRef<HTMLDivElement>(null);
  const wide = useMediaQuery("(min-width: 768px)");
  const directory = useDirectoryChoice({ initial: draft.cwd, composerRegion, wide });
  const { cwd, cwdPick, setCwdPick } = directory;

  const { source, acpAgent, acp, choices, failing } = useAgentChoices(pickedSource, pickedAcpAgent);
  const manage = useMachineNavigate();
  const startQuery = useComposerStart(source);
  const { start: startAccount } = startQuery;
  const {
    accounts,
    quota,
    picked,
    pickedLegacyLocal,
    effectiveAccountId,
    effectiveAccountKind,
    noAccounts,
    localSignedOut,
    picker,
    accountReady,
  } = useAccountChoice({
    source,
    value: accountChoice,
    onChange: setAccountChoice,
    startQuery,
  });
  // A start left to the server is sent on an answer asked again at the press.
  const startCheck = useStartRecheck(startQuery);
  // The models on offer follow the account picked here: this is the one
  // surface where the credentials are chosen before the session exists.
  const choice = useComposerChoice(
    source,
    undefined,
    null,
    effectiveAccountId,
    picked === null && !pickedLegacyLocal ? (startAccount?.model ?? null) : null,
    acpAgent,
    undefined,
    undefined,
    accountReady,
    { kind: effectiveAccountKind },
  );

  // The draft, kept as it changes — except while a start is in flight, when
  // the composer is empty only because the message is on its way: a reload
  // then finds the message still in the draft, with the attempt it went under.
  const ready = storedAttachments(attachments.attachments);
  const readyKey = JSON.stringify(ready);
  useEffect(() => {
    if (starting) return;
    writeNewSessionDraft(safeLocalStorage(), machine, {
      text, attachments: ready, source, ...(acpAgent ? { acpAgent } : {}), cwd: cwdPick, account: accountChoice, attempt: attempt.current,
    });
    // `ready` is read through its key: a new array every render, the same list.
  }, [machine, text, readyKey, source, acpAgent, cwdPick, accountChoice, starting]);

  const setSource = (next: SessionSource, nextAcpAgent: string | null = null) => {
    setSourceState(next);
    setAcpAgent(next === "acp" ? nextAcpAgent : null);
    // A pick made for the other CLI names an account this one cannot use.
    setAccountChoice(null);
    // And a start pressed for one CLI is not sent to another once its answer lands.
    dropPressed();
  };

  // A prefill passed to a view already open (the address names one again):
  // what it names replaces what is there, as on a first open.
  const appliedPrefill = useRef(prefill);
  useEffect(() => {
    if (!prefill || prefill === appliedPrefill.current) return;
    appliedPrefill.current = prefill;
    if (prefill.cwd) setCwdPick(prefill.cwd);
    if (prefill.source && (prefill.source !== source || (prefill.acpAgent && prefill.acpAgent !== acpAgent))) {
      setSource(prefill.source, prefill.acpAgent ?? null);
    }
    if (prefill.text !== undefined) {
      setText(prefill.text);
      attachments.clear();
      attempt.current = null;
    }
    // Only a new prefill is acted on; the rest is read as it is then.
  }, [prefill]);

  const input = (message: string, images: string[], files: string[]): NewConversation => ({
    kind: "session", source, acpAgent, cwd, text: message, model: choice.activeModel.id, effort: choice.activeEffort,
    permission: choice.activePermission, images, files,
    // Only a pick is sent; untouched, the server's start rule decides — unless
    // the pair shown is one no model-less start reaches, which has to be named.
    ...(acp ? {} : pickedLegacyLocal
      ? { accountId: null }
      : picked !== null
        ? { accountId: picked }
        : startAccount?.placed === false && startAccount.accountId
          ? { accountId: startAccount.accountId, accountFrom: "start" as const }
          : {}),
  });

  const onAccepted = ({ submitted, id, clientMessageId }: AcceptedConversation) => {
    if (submitted.kind !== "session") return;
    choice.resetRememberedModel();
    // Anything written or added after the press is what the draft keeps now —
    // read as the composer is now, not as it was when the start was sent.
    const laterText = composerNow.current.text;
    const later = storedAttachments(composerNow.current.attachments);
    const storage = safeLocalStorage();
    if (laterText.trim() || later.length) {
      writeNewSessionDraft(storage, machine, { ...readNewSessionDraft(storage, machine), text: laterText, attachments: later, attempt: null });
    } else {
      clearNewSessionDraft(storage, machine);
    }
    if (several) rememberDevice(storage, machine);
    // The session's own composer takes the message on as pending, thumbnails
    // and all, until its transcript has it.
    const images = submitted.images ?? [];
    const files = submitted.files ?? [];
    seedDeliveryPreview(sessionKey({ machine, source: submitted.source, id }), {
      id: nextDeliveryId(), text: submitted.text, after: 0, sending: false, clientMessageId,
      attachments: images.length + files.length,
      resend: { text: submitted.text, ...(images.length ? { images } : {}), ...(files.length ? { files } : {}) },
    });
    setStarting((now) => {
      now?.composer.attachments.forEach((a) => a.preview && URL.revokeObjectURL(a.preview));
      return now ? { ...now, accepted: true } : now;
    });
  };
  const onAttempt = useCallback((next: CreationAttempt | null) => {
    attempt.current = next;
    // Written at once, not with the rest: the composer is empty right now.
    const storage = safeLocalStorage();
    writeNewSessionDraft(storage, machine, { ...readNewSessionDraft(storage, machine), attempt: next });
  }, [machine]);
  const start = useCreateConversation(input(text.trim(), [], []), onAccepted, onCreated, { attempt: draft.attempt, onAttempt });

  const busy = starting !== null || start.isPending;
  const canStart = canStartOn(info);
  const empty = !text.trim() && attachments.attachments.length === 0;

  const { sendQueued, noRoom, press: submit, drop: dropPressed, putBack } = usePressedStart({
    text,
    attachments,
    recheck: startCheck,
    needsRecheck: picked === null && !pickedLegacyLocal,
    canPress: !busy && !empty && !!cwd.trim() && canStart && !noAccounts && !choice.modelLoading,
    canProceed: !empty && !!cwd.trim() && canStart && !noAccounts,
    paused: busy,
    modelLoading: choice.modelLoading,
    modelFromFallbackMemory: choice.modelFromFallbackMemory,
    modelId: choice.activeModel.id,
    onSend: ({ text: pressedText, keys, held, images, files, unplaced }) => {
      const message = pressedText.trim() || t("Please look at the attached file(s).");
      const composer = { text: pressedText, attachments: held };
      setStarting({ text: message, images, files, composer, accepted: false });
      // What went out leaves the composer; what was typed or added after the
      // press stays: the text only clears if it is still what was pressed, and
      // only the attachments the message carries are taken.
      setText((now) => (now === pressedText ? "" : now));
      attachments.take(keys);
      // As the composer stands once these land — an answer can beat the render.
      composerNow.current = {
        text: text === pressedText ? "" : text,
        attachments: attachments.attachments.filter((a) => !keys.includes(a.key)),
      };
      const request = input(message, images, files);
      start.mutate(unplaced ? withoutAccount(request) : request, {
        // Refused: nothing started, so the message goes back where it was typed,
        // in front of anything written since.
        onError: () => {
          setStarting(null);
          setText((now) => (!now.trim() ? composer.text : now.includes(composer.text) ? now : `${composer.text}\n${now}`));
          putBack(composer.attachments);
        },
      });
    },
  });

  useUnsavedState("new-session-draft", !empty || busy || sendQueued);

  // What was typed goes along to the other device, unless something is
  // already typed there; the attachments stay, uploaded where they are.
  const switchDevice = (next: MachineKey) => {
    // A start pressed for this device is not sent from here once it moves.
    dropPressed();
    const storage = safeLocalStorage();
    const there = readNewSessionDraft(storage, next);
    if (text.trim() && !there.text.trim()) writeNewSessionDraft(storage, next, { ...there, text, source, ...(acpAgent ? { acpAgent } : {}) });
    onDevice?.(next);
  };

  const preview: DeliveryPreview[] = starting
    ? [{
        id: "new-session", text: starting.text, after: 0, sending: !starting.accepted,
        attachments: starting.images.length + starting.files.length,
        resend: { text: starting.text, images: starting.images, files: starting.files },
      }]
    : [];
  const offline = !canStart ? deviceNote(info, t, { forStarting: true }) : null;
  const sendHint = useSendHint();
  const title = (
    <h2 className="text-[1.25rem] leading-[1.625rem] font-semibold tracking-[-0.02em] text-fg max-md:text-[1.125rem] max-md:leading-6">
      {t("Where do you want to start?")}
    </h2>
  );

  return (
    <div
      data-new-session={machine}
      onKeyDown={(event) => directory.onKeyDown(event, { busy, untyped: text === "" })}
      className="flex min-h-0 min-w-0 flex-1 flex-col"
    >
      <SessionHeader
        paneActions={paneActions}
        titleRow={<>
          {!paneActions && (
            <MachineLink
              to="/sessions"
              title={t("back")}
              className="flex size-9 shrink-0 items-center justify-center text-muted hover:bg-hover md:hidden"
            >
              <CaretLeftIcon className="size-4" />
            </MachineLink>
          )}
          <span className="min-w-0 flex-1 truncate text-[13px] font-semibold max-md:text-[15px]">{t("new session")}</span>
        </>}
      />
      {/* Desktop: the question, about the middle of the view. Its height is
          the view's, never the composer's, so typing or pasting moves nothing
          above the composer. A phone asks above the directories instead. */}
      <div aria-hidden="true" className="shrink-0 max-md:hidden" style={{ height: "max(1rem, calc(50% - 12rem))" }} />
      <div data-new-session-title="" className="shrink-0 px-4 pb-3 max-md:hidden">
        <div className={COLUMN}>{title}</div>
      </div>
      {/* The composer: under the question on a desktop, pinned to the bottom on a phone. */}
      <div
        ref={composerRegion}
        data-new-session-composer=""
        className="pb-safe shrink-0 bg-panel px-4 max-md:order-last max-md:border-t max-md:border-border max-md:px-2 max-md:pt-2"
      >
        {/* The gap under the composer is the column's: `.pb-safe` owns this one's bottom padding. */}
        <div className={cn(COLUMN, "pb-3 max-md:pb-2")}>
          {offline && <Notice signal="offline">{offline}</Notice>}
          {start.isError && !starting && (
            <Notice signal="failed">
              {t("could not start the session:")} {errorText(start.error)}
              {!acp && (noAccounts || /no .*account|add an account/i.test(errorText(start.error))) && (
                <>
                  {" · "}
                  <MachineLink to="/settings" search={agentsSearch(source)} className="underline hover:text-fg">
                    {t("add account in Settings")}
                  </MachineLink>
                </>
              )}
            </Notice>
          )}
          <AttachmentNotices noRoom={noRoom} attachments={attachments} />
          {sendQueued && picked === null && !pickedLegacyLocal && !attachments.anyUploading && (
            <div data-choosing-account="" className="mb-1.5 px-2.5 py-1 font-mono text-2xs text-faint">
              {t("choosing account…")}
            </div>
          )}
          {!starting && (
            <>
              <StartNotices source={source} noAccounts={noAccounts} localSignedOut={localSignedOut} others={accounts.length > 1} failing={failing} />
              <ModelChangeNotice change={choice.modelChange} onDismiss={choice.dismissModelChange} />
            </>
          )}
          <ComposerBox
            tray={(() => {
              const accountProps = picker ? { ...picker, disabled: busy } : undefined;
              return (
                <ComposerTrayTop
                  deviceControl={
                    onDevice && writableDevices >= 2 ? (
                      <DevicePicker tray forStarting writable value={machine} onSelect={switchDevice} disabled={busy} />
                    ) : undefined
                  }
                  directoryControl={<DirectoryChip cwd={cwd} onShow={directory.showList} disabled={busy} />}
                  extra={accountProps ? <AccountPicker tray {...accountProps} /> : undefined}
                  summary={{ kind: "new", account: accountProps, quota }}
                />
              );
            })()}
            attachments={attachments}
            text={text}
            onText={setText}
            disabled={busy}
            autoFocus={wide}
            onSubmit={submit}
            placeholder={withSendHint(t("what should the agent do?"), sendHint)}
            chips={<>
              <AgentSelect
                value={agentKey({ source, acpAgent })}
                choices={choices}
                onChange={(v) => {
                  const next = parseAgentKey(v);
                  if (next) setSource(next.source, next.acpAgent);
                }}
                onManage={() => void manage({ to: "/settings", search: agentsSearch(source) })}
              />
              <ComposerChoiceChips source={source} choice={choice} permission={false} hideModelIcon />
            </>}
            rightChips={<ComposerPermissionChip source={source} choice={choice} />}
            send={{
              disabled: busy || empty || !cwd.trim() || !canStart || noAccounts || choice.modelLoading || attachments.anyFailed,
              label: t("start session"),
              busy: busy || sendQueued,
            }}
          />
        </div>
      </div>
      {/* The directories: under the composer on a desktop, scrolling on their
          own so the composer stays put; above it on a phone, by the thumb. */}
      <div className="transcript-scroll min-h-0 flex-1 overflow-x-hidden overflow-y-auto px-4 max-md:px-2">
        <div className={cn(COLUMN, "pb-6 max-md:flex max-md:min-h-full max-md:flex-col max-md:justify-end max-md:pt-4 max-md:pb-3")}>
          <div className="mb-3 md:hidden">{title}</div>
          {starting ? (
            // The message on its way, where the directories were: the composer
            // above (on a phone, below) stays where it is.
            <>
              <DeliveryPreviews messages={preview} className="" />
              <div data-starting="" className="flex items-center gap-1.5 pt-2 font-mono text-2xs text-faint">
                <span data-signal="working" className="flex shrink-0 text-ok">
                  <LiveDot />
                </span>
                <span>{t("starting the session in {{dir}}…", { dir: basename(cwd) || cwd })}</span>
              </div>
              {/* Late, not failed: the session was started, so nothing is put
                  back to press again; it still opens the moment it is listed. */}
              {start.stalled && (
                <p data-starting-slow="" className="pt-1 pl-3 font-mono text-2xs text-faint">
                  {t("taking longer than usual — it opens here as soon as it appears")}
                  {" · "}
                  <button type="button" onClick={start.openStalled} className="underline hover:text-fg">
                    {t("open it now")}
                  </button>
                </p>
              )}
            </>
          ) : (
            <DirectoryList {...directory.list} />
          )}
        </div>
      </div>
    </div>
  );
}

/**
 * `/sessions/new` (`/m/<device>/sessions/new`): the view as the page. The
 * session it starts replaces it in the history, so Back leaves the session
 * rather than returning to a form that has already been sent.
 */
export function NewSessionRoute() {
  const machine = useMachine();
  const home = useHomeMachine();
  const navigate = useMachineNavigate();
  const { cwd, draft, agent } = useSearch({ strict: false }) as NewSessionSearch;
  // Another device shown read-only here (the local app's gateway, S1-7):
  // nothing starts there — the view is this device's instead.
  const readOnly = useInfoOf(machine).readOnly === true;
  useEffect(() => {
    if (readOnly && machine !== home) void navigate({ to: "/sessions/new", machine: home, replace: true });
  }, [readOnly, machine, home, navigate]);
  // A prefill ("new session here", the desktop app's first run) is named in
  // the address once: the view takes it into its draft, and a reload must not
  // undo what was changed since. A new one arriving while the view is open is
  // a new object, which the view takes again.
  const prefill = useMemo(() => prefillFromSearch({ cwd, draft, agent }), [cwd, draft, agent]);
  useEffect(() => {
    if (prefill) void navigate({ to: "/sessions/new", replace: true });
  }, [prefill, navigate]);
  return (
    <NewSessionView
      key={machine}
      prefill={prefill}
      onCreated={(source, id) => void navigate({ to: "/sessions/$source/$id", params: { source, id }, replace: true })}
      onDevice={(next) => void navigate({ to: "/sessions/new", machine: next, replace: true })}
    />
  );
}
