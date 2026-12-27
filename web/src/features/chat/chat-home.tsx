import { useQuery } from "@tanstack/react-query";
import { CaretLeftIcon, CpuIcon, RobotIcon, SparkleIcon, TerminalIcon } from "@phosphor-icons/react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { MachineLink } from "@/app/machine-route";
import { agentsSearch } from "@/features/settings/agents/agents-tabs";
import { Notice } from "@/components/notice";
import { Tabs, TabsList, TabsTab } from "@/components/ui/tabs";
import { AccountPicker, LocalLoginHint } from "@/features/accounts/account-picker";
import {
  accountsForProvider,
  isLocalAccountSignedOut,
  knowsStartRule,
  localLoginOf,
  localLoginSignedOut,
  useAccounts,
  useLocalAccountSupport,
  useQuota,
  useStartRecheck,
  useWatchEmptyAccounts,
  withoutAccount,
} from "@/features/accounts/use-accounts";
import { errorText } from "@/api/errors";
import { PROVIDER_NAME } from "@/lib/provider-name";
import {
  ComposerBox,
  restoredAttachments,
  storedAttachments,
  useComposerAttachments,
  type ComposerAttachment,
} from "@/features/sessions/composer-box";
import { AttachmentNotices, usePressedStart } from "@/features/sessions/use-pressed-start";
import {
  ComposerChoiceChips,
  ComposerSelect,
  ModelChangeNotice,
  useComposerChoice,
  useComposerStart,
} from "@/features/sessions/composer-controls";
import { useShowingCopy } from "@/features/machines/copy-mode";
import { isAccountChoiceReady } from "@/features/sessions/use-account-choice";
import { SessionHeader } from "@/features/sessions/session-header";
import { useCreateConversation } from "@/features/sessions/use-create-conversation";
import type { NewConversation } from "@/features/sessions/new-session-flow";
import { cn } from "@/lib/cn";
import { safeLocalStorage } from "@/lib/storage";
import { useUnsavedState } from "@/lib/unsaved-state";
import { useApi, useMachine } from "@/lib/machines/context";
import { mq } from "@/lib/machines/query";
import { readChatHomeDraft, textAfterSend, writeChatHomeDraft, type ChatBackend as Backend } from "./chat-home-draft";

/** The column the view is laid out in: the transcript's 48em measure, centred (docs/ui-spec.md §3). */
const COLUMN = "mx-auto w-full max-w-[48rem]";

export function ChatHome() {
  const api = useApi();
  const machine = useMachine();
  const { t } = useTranslation();
  // The draft this device's form was left with: the form is built anew on
  // coming back to it, and on a reload.
  const [draft] = useState(() => readChatHomeDraft(safeLocalStorage(), machine));
  const [backend, setBackendState] = useState<Backend>(draft.backend);
  const [text, setText] = useState(draft.text);
  const [apiModel, setApiModel] = useState("");

  // CLI backends reuse the synced composer defaults (model + effort).
  const cliSource = backend === "codex" ? "codex" : "claude";
  // Untouched, `POST /api/chats/new` names no account and the spawn follows the
  // server's start rule (automatic rotation or configured default). Picking an
  // account (including a stored `local` account) sends its UUID explicitly.
  const { data: accountList } = useAccounts();
  const { data: quota } = useQuota();
  const accounts = accountsForProvider(accountList?.accounts ?? [], cliSource);
  const startQuery = useComposerStart(cliSource);
  const { start: startAccount, ready: startReady } = startQuery;
  const { supported: localAccountsSupported, ready: localSupportReady } = useLocalAccountSupport({
    provider: backend === "api" ? undefined : cliSource,
    start: backend === "api" ? null : startQuery.serverStart,
    startNotFound: backend === "api" ? false : startQuery.notFound,
    startReady: backend === "api" ? true : startReady,
  });
  const legacyMode = localSupportReady && !localAccountsSupported;
  const noAccounts = backend !== "api" && localSupportReady && localAccountsSupported && accountList !== undefined && accounts.length === 0;
  useWatchEmptyAccounts(noAccounts);
  const [accountChoice, setAccountChoice] = useState<string | null>(null);
  const pickedLegacyLocal = legacyMode && accountChoice === "__legacy_local__";
  const picked = accountChoice && accounts.some((a) => a.id === accountChoice) ? accountChoice : null;
  const resolvedAccount =
    startAccount?.accountId ? (accounts.find((a) => a.id === startAccount.accountId) ?? null) : null;
  const effectiveAccountId = pickedLegacyLocal ? null : (picked ?? startAccount?.accountId ?? null);
  const effectiveAccount = effectiveAccountId ? (accounts.find((a) => a.id === effectiveAccountId) ?? null) : null;
  const effectiveQuota = effectiveAccount ? quota?.accounts.find((a) => a.id === effectiveAccount.id) : undefined;
  const legacyLocal = legacyMode ? localLoginOf(accountList, cliSource) : null;
  const showingCopy = useShowingCopy();
  const accountReady = isAccountChoiceReady({
    noAccountSource: backend === "api",
    showingCopy,
    accountListLoaded: accountList !== undefined,
    picked,
    pickedLegacyLocal,
    effectiveAccountId,
    legacyMode,
    startReady,
    accountCount: accounts.length,
  });
  const choice = useComposerChoice(
    cliSource,
    undefined,
    null,
    effectiveAccountId,
    picked === null && !pickedLegacyLocal ? (startAccount?.model ?? null) : null,
    undefined,
    undefined,
    undefined,
    accountReady,
  );
  // Running on a stored `local` account (or legacy local login) known to be
  // signed out: allowed, and explained with how to sign in again.
  const localSignedOut = backend !== "api" && (
    !legacyMode
      ? isLocalAccountSignedOut(effectiveAccount, effectiveQuota)
      : effectiveAccountId === null && localLoginSignedOut(legacyLocal)
  );

  const { data: provider } = useQuery({
    queryKey: mq(machine, "chat-provider"),
    queryFn: async () => (await api.GET("/api/chat-provider")).data,
  });
  const providerReady = !!provider?.baseUrl && provider.hasKey;
  const { data: apiModels } = useQuery({
    enabled: backend === "api" && providerReady,
    queryKey: mq(machine, "chat-provider-models"),
    queryFn: async () => (await api.GET("/api/chat-provider/models")).data?.models ?? [],
    staleTime: 5 * 60_000,
  });
  const effectiveApiModel = apiModel || provider?.model || "";

  // The same composer state a session's new-session view uses: each file is
  // uploaded the moment it is pasted, dropped or picked, and send waits for
  // the uploads rather than sending without them.
  const attachments = useComposerAttachments(() => restoredAttachments(draft.attachments));
  // The api backend's provider call takes text parts only, so it has no attach
  // control at all; a switch to it clears what is in the box and says so.
  const [apiCleared, setApiCleared] = useState<string[]>([]);
  // A message with attachments and no words sends the same sentence a
  // session's composer sends, rather than refusing an empty prompt.
  const attachedMessage = t("Please look at the attached file(s).");
  const message = text.trim() || (attachments.attachments.length > 0 ? attachedMessage : "");

  const chatInput: NewConversation = (
    { kind: "chat", source: backend, text: backend === "api" ? text.trim() : message, providerReady: !!providerReady,
      model: backend === "api" ? effectiveApiModel : choice.activeModel.id, effort: choice.activeEffort,
      ...(backend === "api"
        ? {}
        : pickedLegacyLocal
          ? { accountId: null }
          : picked !== null
            ? { accountId: picked }
            // A pair no model-less start would reach: the login has to be named.
            : startAccount?.placed === false && startAccount.accountId
              ? { accountId: startAccount.accountId, accountFrom: "start" as const }
              : {}) });
  // What went out leaves the box; what was typed after the press stays.
  const start = useCreateConversation(chatInput, ({ submitted }) => setText((now) => textAfterSend(now, submitted.text)));
  // The text of the start on its way, as its request carries it.
  const sent = useRef<string | null>(null);
  // What a refused start put back, kept until it is no longer needed.
  const heldBack = useRef<ComposerAttachment[]>([]);
  const recheck = useStartRecheck(startQuery);
  // Left to the server, a chat waits for its answer to what is asked now: the
  // login and model shown are that answer's.
  const leftToServer = backend !== "api" && picked === null && !pickedLegacyLocal;
  const canStart = !noAccounts && start.canStart && (!leftToServer || startReady);
  const { sendQueued, noRoom, press: send, drop: dropPressed, putBack } = usePressedStart({
    text,
    attachments,
    recheck,
    needsRecheck: leftToServer,
    canPress: canStart,
    canProceed: !noAccounts && start.canStart,
    onSend: ({ text: pressedText, keys, held, images, files, unplaced }) => {
      const request = {
        ...chatInput,
        text: pressedText.trim() || attachedMessage,
        ...(images.length ? { images } : {}),
        ...(files.length ? { files } : {}),
      };
      // What went out leaves the composer; what was typed or added after the
      // press stays.
      heldBack.current = held;
      sent.current = request.text;
      attachments.take(keys);
      const payload = unplaced ? withoutAccount(request) : { ...request, fallbackCacheAccountId: backend === "api" ? null : effectiveAccountId };
      start.mutate(payload, {
        // Refused: nothing started, so the attachments go back where they were,
        // in front of anything added since.
        onError: () => {
          putBack(heldBack.current);
          heldBack.current = [];
        },
      });
    },
  });
  // The draft, kept as the form changes. While a start is on its way, what it
  // took is already out of it — the attachments left the box at the press, the
  // words are left out here — and a refusal puts both back, so the draft has
  // them again.
  const ready = storedAttachments(attachments.attachments);
  const readyKey = JSON.stringify(ready);
  const onItsWay = start.isPending ? sent.current : null;
  useEffect(() => {
    writeChatHomeDraft(safeLocalStorage(), machine, { text: textAfterSend(text, onItsWay), attachments: ready, backend });
    // `ready` is read through its key: a new array every render, the same list.
  }, [machine, text, readyKey, backend, onItsWay]);
  useUnsavedState(
    "chat-home-draft",
    text.trim().length > 0 || attachments.attachments.length > 0 || sendQueued || start.isPending,
  );

  const setBackend = (next: Backend) => {
    setBackendState(next);
    // A pick made for one CLI names an account the other cannot use.
    setAccountChoice(null);
    // And a chat pressed for one CLI is not sent to another once its answer lands.
    dropPressed();
    // The api backend takes text only: nothing can be attached to it, so what
    // is attached is taken out, visibly rather than silently.
    if (next === "api") {
      const names = attachments.attachments.map((a) => a.name);
      if (names.length) {
        attachments.clear();
        setApiCleared(names);
      }
    } else {
      setApiCleared([]);
    }
  };

  // The explanation belongs to the backend switch, so it sits right beside it
  // rather than apart as a stray line.
  const where = backend === "api"
    ? t("any openai-compatible endpoint (openrouter…)")
    : t("runs on your {{backend}} subscription", { backend });
  const waitingForAccount = leftToServer && (!startReady || sendQueued) && !start.isPending;
  const title = (
    <h2 className="text-[1.25rem] leading-[1.625rem] font-semibold tracking-[-0.02em] text-fg max-md:text-[1.125rem] max-md:leading-6">
      {t("What do you want to chat about?")}
    </h2>
  );

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      <SessionHeader
        titleRow={<>
          <MachineLink
            to="/chat"
            title={t("back")}
            className="flex size-9 shrink-0 items-center justify-center text-muted hover:bg-hover md:hidden"
          >
            <CaretLeftIcon className="size-4" />
          </MachineLink>
          <span className="min-w-0 flex-1 truncate text-[13px] font-semibold max-md:text-[15px]">{t("new chat")}</span>
        </>}
      />
      {/* Desktop: the question, about the middle of the view, as a new session's. */}
      <div aria-hidden="true" className="shrink-0 max-md:hidden" style={{ height: "max(1rem, calc(50% - 12rem))" }} />
      <div data-chat-new-title="" className="shrink-0 px-4 pb-3 max-md:hidden">
        <div className={COLUMN}>{title}</div>
      </div>
      {/* The composer: under the question on a desktop, pinned to the bottom on a phone. */}
      <div
        data-chat-new-composer=""
        className="pb-safe shrink-0 bg-panel px-4 max-md:order-last max-md:border-t max-md:border-border max-md:px-2 max-md:pt-2"
      >
        <div data-chat-new-column="" className={cn(COLUMN, "pb-3 max-md:pb-2")}>
          <div className="mb-2 md:hidden">{title}</div>
          {start.isError && (
            <Notice signal="failed">
              {errorText(start.error)}
              {backend !== "api" && (noAccounts || /no .*account|add an account/i.test(errorText(start.error))) && (
                <>
                  {" · "}
                  <MachineLink to="/settings" search={agentsSearch(cliSource)} className="underline hover:text-fg">
                    {t("add account in Settings")}
                  </MachineLink>
                </>
              )}
            </Notice>
          )}
          <AttachmentNotices noRoom={noRoom} attachments={attachments} />
          {apiCleared.length > 0 && (
            <Notice signal="warn">{t("api chats take text only — the attachments were removed")}</Notice>
          )}
          {noAccounts && (
            <Notice signal="warn" data-no-accounts={cliSource}>
              {t("No {{provider}} accounts added yet — add an account (including local login) to start sessions.", {
                provider: PROVIDER_NAME[cliSource],
              })}
              {" · "}
              <MachineLink to="/settings" search={agentsSearch(cliSource)} className="underline hover:text-fg">
                {t("Settings")}
              </MachineLink>
            </Notice>
          )}
          {localSignedOut && (
            <Notice signal="warn" local>
              <LocalLoginHint
                provider={cliSource}
                suffix={accounts.length > 1 ? t("or pick an account below") : undefined}
              />
            </Notice>
          )}
          {backend !== "api" && (
            <ModelChangeNotice change={choice.modelChange} onDismiss={choice.dismissModelChange} />
          )}
          {backend === "api" && !providerReady && (
            <Notice signal="warn">
              {t("no API provider configured —")}{" "}
              <MachineLink to="/settings" search={agentsSearch("chat")} className="text-accent hover:underline">
                {t("set base URL and key in settings")}
              </MachineLink>
            </Notice>
          )}
          <div className="mb-2 flex flex-wrap items-center gap-x-2 gap-y-1">
            <Tabs value={backend} onValueChange={(v) => setBackend(v as Backend)}>
              <TabsList className="w-72 max-w-full">
                <TabsTab value="claude" className="gap-1.5">
                  <SparkleIcon className="size-3 shrink-0" />
                  claude
                </TabsTab>
                <TabsTab value="codex" className="gap-1.5">
                  <TerminalIcon className="size-3 shrink-0" />
                  codex
                </TabsTab>
                <TabsTab value="api" className="gap-1.5">
                  <RobotIcon className="size-3 shrink-0" />
                  api
                </TabsTab>
              </TabsList>
            </Tabs>
            <span className="font-mono text-2xs text-muted">{where}</span>
          </div>
          {waitingForAccount && (
            <div data-choosing-account="" className="mb-1.5 px-2.5 py-1 font-mono text-2xs text-faint">
              {t("choosing account…")}
            </div>
          )}
          {/* Late, not failed: the chat was started, so the send stays held
              rather than inviting a second one, and it opens once it is listed. */}
          {start.stalled && (
            <div data-starting-slow="" className="mb-1.5 px-2.5 py-1 font-mono text-2xs text-faint">
              {t("still starting the chat — it opens here as soon as it appears")}
              {" · "}
              <button type="button" onClick={start.openStalled} className="underline hover:text-fg">
                {t("open it now")}
              </button>
            </div>
          )}
          {backend !== "api" && (
            <p data-attachment-hint="" className="mb-1 px-2.5 font-mono text-2xs text-faint">
              {t("instant chats take PNG/JPEG/GIF/WebP images up to 5 MB and UTF-8 text files up to 100 KB — other files are refused")}
            </p>
          )}
          <ComposerBox
            attachments={attachments}
            allowAttach={backend !== "api"}
            text={text}
            onText={setText}
            onSubmit={send}
            enterSends
            placeholder={`${t("say something…")} (${t("Enter to send, Shift+Enter for newline")})`}
            chips={
              backend === "api" ? (
                providerReady ? (
                  apiModels?.length ? (
                    <ComposerSelect
                      ghost
                      icon={CpuIcon}
                      label={t("model")}
                      value={effectiveApiModel}
                      options={apiModels}
                      onChange={setApiModel}
                    />
                  ) : (
                    <input
                      value={effectiveApiModel}
                      onChange={(e) => setApiModel(e.target.value)}
                      placeholder={t("model id (e.g. openai/gpt-5.5)")}
                      aria-label={t("model")}
                      className="h-6 w-44 max-w-full min-w-0 border border-border bg-bg px-1.5 font-mono text-2xs text-fg placeholder:text-faint focus:border-fg focus:outline-none"
                    />
                  )
                ) : null
              ) : (
                <ComposerChoiceChips
                  source={cliSource}
                  choice={choice}
                  permission={false}
                  account={
                    accounts.length > 0 && (!legacyMode || knowsStartRule(accountList, cliSource)) ? (
                      <AccountPicker
                        ghost
                        accounts={accounts}
                        value={!legacyMode ? picked : effectiveAccountId}
                        autoAccount={!legacyMode ? resolvedAccount : null}
                        autoReason={!legacyMode ? (startAccount?.reason ?? null) : null}
                        legacyLocal={!legacyMode ? undefined : legacyLocal}
                        onSelect={(id) => setAccountChoice(legacyMode && id === null ? "__legacy_local__" : id)}
                        allowAuto={!legacyMode}
                        provider={cliSource}
                        disabled={start.isPending}
                      />
                    ) : undefined
                  }
                />
              )
            }
            send={{
              disabled: !canStart || sendQueued || attachments.anyFailed,
              label: waitingForAccount ? t("choosing account…") : t("start chat"),
              busy: start.isPending || sendQueued,
            }}
          />
        </div>
      </div>
      {/* Below the composer on a desktop, above it on a phone: the view's own space. */}
      <div className="min-h-0 flex-1" />
    </div>
  );
}
