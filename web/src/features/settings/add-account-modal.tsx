/*
 * Two-step "Add" modal for Settings › Agents & accounts:
 *   Step 1: pick the provider & auth type:
 *     - Claude Code: local login, account login (OAuth), env
 *     - Antigravity: local login, account login
 *     - Codex: local login, env
 *     - External agents: ACP agent
 *   Step 2: run the matching local/wizard/env form inline inside the same dialog
 *           (or hand off cleanly to ACP's AgentDialog).
 *
 * Conforms to docs/ui-spec.md (0px radius, no shadows, 1px borders, at most 1
 * primary button visible in the dialog, Escape closes and restores focus).
 * OAuth tokens are write-only; env blocks are sent on add and only read back
 * when explicitly opening an account's env editor (`GET /api/accounts/{id}/env`).
 */
import { ArrowLeftIcon, ArrowRightIcon, CircleNotchIcon } from "@phosphor-icons/react";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { GlyphIcon } from "@/components/glyph";
import { SourceIcon } from "@/components/source-icon";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { parseEnvBlock } from "@/features/accounts/env-block";
import { EnvBlockField } from "@/features/accounts/env-block-field";
import {
  accountsKey,
  localAccountFor,
  quotaKey,
  useAccounts,
  useLocalAccountSupport,
  withAddedAccount,
  type AccountKind,
  type AccountList,
  type AccountProvider,
} from "@/features/accounts/use-accounts";
import { ACP_GLYPH } from "@/features/sessions/acp-agent-icons";
import { CapturePanel, useCaptureSettled, WIZARD_WIDE } from "@/features/settings/account-wizards";
import { SettingField, SettingsHint, SettingsNote } from "@/features/settings/layout";
import { cn } from "@/lib/cn";
import { useApi, useMachine } from "@/lib/machines/context";
import { PROVIDER_NAME } from "@/lib/provider-name";

type AccountConflict = components["schemas"]["AccountConflict"];
type SetupTokenStarted = components["schemas"]["SetupTokenStarted"];

export type AddEntryType =
  | "claude-local"
  | "claude-oauth"
  | "claude-env"
  | "agy-local"
  | "agy-native"
  | "codex-local"
  | "codex-env"
  | "acp";

type AccountStep = Exclude<AddEntryType, "acp">;
export type AddAccountStep = "pick" | AccountStep;
type Step = AddAccountStep;
/**
 * How a Claude OAuth credential gets here. The wizard is not a separate server
 * kind — it is the OAuth mode driven from this app instead of from a token the
 * user minted elsewhere. Codex has no OAuth flow here, only local login or env.
 */
type OAuthMethod = "wizard" | "paste";

/** POST /api/accounts answered 409: the same credential or local login is already stored. */
class DuplicateAccountError extends Error {
  readonly existingLabel: string;
  constructor(existingLabel: string) {
    super("duplicate_account");
    this.existingLabel = existingLabel;
  }
}

const MODAL_PICK_WIDTH = "w-[min(42rem,calc(100vw-2rem))]";
const MODAL_FORM_WIDTH = "w-[min(28rem,calc(100vw-2rem))]";

function providerOfStep(step: Step): AccountProvider {
  if (step === "codex-local" || step === "codex-env") return "codex";
  if (step === "agy-local" || step === "agy-native") return "agy";
  return "claude";
}

function kindOfStep(step: Step): AccountKind {
  if (step === "claude-local" || step === "agy-local" || step === "codex-local") return "local";
  if (step === "claude-oauth") return "oauth_token";
  if (step === "agy-native") return "native_login";
  return "env";
}

export function AddAccountModal({
  open,
  onOpenChange,
  initialStep = "pick",
  allowBack,
  onSelectAcp,
  onAdded,
  onStartAgyLogin,
  supportsLocalAccounts: supportsLocalProp,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** Skip the type picker and open straight onto a single flow (e.g. `/welcome` setup-token). */
  initialStep?: Step;
  /** Show the back button to return to the type picker even when opened directly onto a flow. */
  allowBack?: boolean;
  /** Hand off to ACP's existing add-agent flow when the person picks "ACP agent". */
  onSelectAcp?: () => void;
  /** Called with the newly added account id (when known) so the list can highlight it. */
  onAdded?: (accountId: string | null) => void;
  /** Hand off directly to the Antigravity PTY login dialog once the native-login account is created. */
  onStartAgyLogin?: (account: components["schemas"]["Account"]) => void;
  /** Override whether the connected server supports `kind: "local"` accounts (defaults to `useSupportsLocalAccounts()`). */
  supportsLocalAccounts?: boolean;
}) {
  const { t } = useTranslation();
  const api = useApi();
  const machine = useMachine();
  const queryClient = useQueryClient();
  const { data: accountList } = useAccounts();
  const detectedSupport = useLocalAccountSupport();
  const localSupportReady = supportsLocalProp !== undefined ? true : detectedSupport.ready;
  const localAccountsSupported = supportsLocalProp ?? detectedSupport.supported;
  const localUnsupported = localSupportReady && !localAccountsSupported;

  const [step, setStep] = useState<Step>(initialStep);
  const [oauthMethod, setOauthMethod] = useState<OAuthMethod>("wizard");
  const [label, setLabel] = useState("");
  const [secret, setSecret] = useState("");
  const [env, setEnv] = useState("");
  const [capture, setCapture] = useState<SetupTokenStarted | null>(null);
  const [unverified, setUnverified] = useState<string | null>(null);
  const lastChoiceRef = useRef<AddEntryType>("claude-oauth");
  const returningToPickRef = useRef(false);
  // Suppress Base UI's finalFocus restoration when handing off directly to ACP's
  // AgentDialog so closing this modal does not steal focus back to `+ add`.
  const handingOffRef = useRef(false);

  const settled = useCaptureSettled(() => onOpenChange(false));

  const startWizard = useMutation({
    mutationFn: async () => {
      const res = await api.POST("/api/accounts/setup-token", { body: { label: label.trim() } });
      if (res.error) throw new Error(res.error.error);
      return res.data;
    },
    onSuccess: (data) => setCapture(data),
  });

  const provider: AccountProvider = providerOfStep(step);
  const kind: AccountKind = kindOfStep(step);
  // Parsed on every keystroke: the server applies the same rules, and a line
  // number is only useful while the line is still on screen.
  const block = parseEnvBlock(env, provider);
  const accounts = accountList?.accounts ?? [];

  const addAccount = useMutation({
    mutationFn: async () => {
      const res = await api.POST("/api/accounts", {
        body: {
          label: label.trim(),
          provider,
          kind,
          // One or the other, never both: env takes a block, OAuth takes a
          // token, native_login signs in interactively next, and local uses the
          // CLI's own login on this device with no stored credential.
          ...(kind === "env" ? { env } : kind === "oauth_token" ? { secret: secret.trim() } : {}),
        },
      });
      if (res.error) {
        if (res.response.status === 409) {
          throw new DuplicateAccountError((res.error as AccountConflict).existingLabel ?? "");
        }
        throw new Error(res.error.error);
      }
      return res.data;
    },
    onSuccess: (data) => {
      // Never keep the secret around once the server has it.
      setSecret("");
      setEnv("");
      setLabel("");
      if (data) {
        queryClient.setQueryData<AccountList>(accountsKey(machine), (list) =>
          list ? withAddedAccount(list, data) : list,
        );
      }
      void queryClient.invalidateQueries({ queryKey: accountsKey(machine) });
      void queryClient.invalidateQueries({ queryKey: quotaKey(machine) });
      onAdded?.(data?.id ?? null);
      if (kind === "native_login" && data) {
        handingOffRef.current = true;
        onOpenChange(false);
        onStartAgyLogin?.(data);
        return;
      }
      // The account is in the list above either way; the dialog stays open only
      // to say that nothing proved the credential works.
      if (data?.unverified) {
        setUnverified(data.unverified);
        return;
      }
      onOpenChange(false);
    },
    onError: (err) => {
      if (err instanceof DuplicateAccountError) {
        void queryClient.invalidateQueries({ queryKey: accountsKey(machine) });
      }
    },
  });

  const resetFormState = (defaultLabel = "") => {
    setOauthMethod("wizard");
    setLabel(defaultLabel);
    setSecret("");
    setEnv("");
    setCapture(null);
    setUnverified(null);
    startWizard.reset();
    addAccount.reset();
  };

  useEffect(() => {
    if (!open) return;
    handingOffRef.current = false;
    setStep(initialStep);
    if (initialStep !== "pick") lastChoiceRef.current = initialStep;
    returningToPickRef.current = false;
    resetFormState(kindOfStep(initialStep) === "local" ? t("Local login") : "");
  }, [open, initialStep]);

  // Restore focus to the choice button when backing out from Step 2 to Step 1.
  useEffect(() => {
    if (!open || step !== "pick" || !returningToPickRef.current) return;
    returningToPickRef.current = false;
    const btn = document.querySelector<HTMLButtonElement>(`[data-add-type="${lastChoiceRef.current}"]`);
    if (btn && !btn.disabled) btn.focus();
  }, [open, step]);

  const pickType = (choice: AddEntryType) => {
    lastChoiceRef.current = choice;
    if (choice === "acp") {
      handingOffRef.current = true;
      onOpenChange(false);
      onSelectAcp?.();
      return;
    }
    const nextKind = kindOfStep(choice);
    if (nextKind === "local" && (localUnsupported || localAccountFor(accounts, providerOfStep(choice)))) {
      return;
    }
    resetFormState(nextKind === "local" ? t("Local login") : "");
    setStep(choice);
  };

  const goBack = () => {
    returningToPickRef.current = true;
    resetFormState();
    setStep("pick");
  };

  const title =
    step === "pick"
      ? t("add account or agent")
      : step === "claude-local"
        ? t("add Claude Code · local login")
        : step === "claude-oauth"
          ? t("add Claude Code · account login")
          : step === "claude-env"
            ? t("add Claude Code · env")
            : step === "agy-local"
              ? t("add Antigravity · local login")
              : step === "agy-native"
                ? t("add Antigravity · account login")
                : step === "codex-local"
                  ? t("add Codex · local login")
                  : t("add Codex · env");

  const existingLocalForStep = kind === "local" ? localAccountFor(accounts, provider) : null;
  const localRequiresUpdate = kind === "local" && localUnsupported;
  const credentialReady =
    kind === "local"
      ? !existingLocalForStep && !localRequiresUpdate
      : kind === "native_login"
        ? true
        : kind === "env"
          ? block.issue === null
          : secret.trim() !== "";
  const formReady = label.trim() !== "" && credentialReady && !addAccount.isPending;

  const providerGroups: Array<{
    provider: AccountProvider;
    name: string;
    cols: string;
    choices: Array<{
      id: AccountStep;
      method: string;
      badge?: string;
      description: string;
      capabilities: string;
      existingLocalLabel?: string;
    }>;
  }> = [
    {
      provider: "claude",
      name: PROVIDER_NAME.claude,
      cols: "sm:grid-cols-3",
      choices: [
        {
          id: "claude-local",
          method: t("local login"),
          badge: t("Recommended"),
          description: t("Use your existing Claude Code login on this device (~/.claude). API key or gateway in your shell? Use env instead."),
          capabilities: t("quota · auto-rotation"),
          existingLocalLabel: localAccountFor(accounts, "claude")?.label,
        },
        {
          id: "claude-oauth",
          method: t("account login"),
          description: t("Authorize via setup wizard or paste an OAuth token."),
          capabilities: t("quota · auto-rotation"),
        },
        {
          id: "claude-env",
          method: "env",
          description: t("Inject ANTHROPIC_API_KEY, base URL, or custom gateway variables."),
          capabilities: t("API key · gateway"),
        },
      ],
    },
    {
      provider: "agy",
      name: PROVIDER_NAME.agy,
      cols: "sm:grid-cols-2",
      choices: [
        {
          id: "agy-local",
          method: t("local login"),
          description: t("Use your existing Antigravity login on this device (~/.gemini/antigravity-cli)."),
          capabilities: t("quota · auto-rotation"),
          existingLocalLabel: localAccountFor(accounts, "agy")?.label,
        },
        {
          id: "agy-native",
          method: t("account login"),
          description: t("Sign in via agy in an isolated account directory."),
          capabilities: t("quota · auto-rotation"),
        },
      ],
    },
    {
      provider: "codex",
      name: PROVIDER_NAME.codex,
      cols: "sm:grid-cols-2",
      choices: [
        {
          id: "codex-local",
          method: t("local login"),
          description: t("Use your existing Codex login on this device (~/.codex). API key or custom endpoint in your shell? Use env instead."),
          capabilities: t("quota"),
          existingLocalLabel: localAccountFor(accounts, "codex")?.label,
        },
        {
          id: "codex-env",
          method: "env",
          description: t("Inject OPENAI_API_KEY / CODEX_API_KEY and optional endpoint variables."),
          capabilities: t("API key · endpoint"),
        },
      ],
    },
  ];

  const isLocalCard = (id: AccountStep) => kindOfStep(id) === "local";
  const firstEnabledId = providerGroups
    .flatMap((group) => group.choices)
    .find((choice) => !choice.existingLocalLabel && !(isLocalCard(choice.id) && localUnsupported))?.id;

  const localHintText =
    provider === "codex"
      ? t("Uses your existing Codex CLI login on this device (~/.codex). Removing this account later only removes it from Droppen and never deletes your local CLI directory.")
      : provider === "agy"
        ? t("Uses your existing Antigravity CLI login on this device (~/.gemini/antigravity-cli). Removing this account later only removes it from Droppen and never deletes your local CLI directory.")
        : t("Uses your existing Claude Code CLI login on this device (~/.claude). Removing this account later only removes it from Droppen and never deletes your local CLI directory.");

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        title={title}
        className={capture ? WIZARD_WIDE : step === "pick" ? MODAL_PICK_WIDTH : MODAL_FORM_WIDTH}
        finalFocus={() => (handingOffRef.current ? false : true)}
      >
        {step === "pick" ? (
          <div data-add-modal-step="pick" className="flex flex-col gap-3.5">
            {providerGroups.map((group) => (
              <div key={group.provider} data-add-provider-group={group.provider} className="flex flex-col gap-1.5">
                <div className="flex items-center gap-2">
                  <SourceIcon source={group.provider} className="size-3.5 shrink-0 text-fg" />
                  <span data-label="" className="block text-xs font-medium text-muted first-letter:uppercase">
                    {group.name}
                  </span>
                </div>
                <div className={cn("grid grid-cols-1 gap-2", group.cols)}>
                  {group.choices.map((choice) => {
                    const alreadyAdded = Boolean(choice.existingLocalLabel);
                    const requiresUpdate = isLocalCard(choice.id) && localUnsupported;
                    const cardDisabled = alreadyAdded || requiresUpdate;
                    return (
                      <button
                        key={choice.id}
                        type="button"
                        autoFocus={choice.id === firstEnabledId}
                        disabled={cardDisabled}
                        data-add-type={choice.id}
                        data-already-added={alreadyAdded ? "true" : undefined}
                        data-requires-update={requiresUpdate ? "true" : undefined}
                        onClick={() => pickType(choice.id)}
                        className={cn(
                          "group flex min-h-24 w-full min-w-0 flex-col justify-between rounded-md border border-border bg-bg p-2.5 text-left transition-colors",
                          cardDisabled ? "cursor-not-allowed opacity-55" : "hover:bg-hover",
                        )}
                      >
                        <div className="flex flex-col gap-1.5">
                          <div className="flex items-center justify-between gap-2">
                            <span className="text-xs font-semibold leading-4 text-fg">{choice.method}</span>
                            {alreadyAdded ? (
                              <Badge variant="outline" className="shrink-0">
                                {t("added")}
                              </Badge>
                            ) : requiresUpdate ? (
                              <Badge variant="outline" className="shrink-0">
                                {t("update required")}
                              </Badge>
                            ) : choice.badge ? (
                              <Badge variant="outline" className="shrink-0">
                                {choice.badge}
                              </Badge>
                            ) : null}
                          </div>
                          <p className="text-2xs leading-4 text-muted">{choice.description}</p>
                        </div>
                        <div className="mt-2.5 flex items-center justify-between gap-2 border-t border-border pt-1.5 font-mono text-2xs text-faint">
                          <span className="truncate">
                            {alreadyAdded
                              ? t("Already added as {{label}}", { label: choice.existingLocalLabel })
                              : requiresUpdate
                                ? t("Update Droppen on this device first")
                                : choice.capabilities}
                          </span>
                          {!cardDisabled && (
                            <ArrowRightIcon
                              aria-hidden="true"
                              className="size-3.5 shrink-0 text-faint transition-transform group-hover:translate-x-0.5 group-hover:text-fg"
                            />
                          )}
                        </div>
                      </button>
                    );
                  })}
                </div>
              </div>
            ))}

            {onSelectAcp && (
              <div className="flex flex-col gap-1.5">
                <div className="flex flex-wrap items-baseline justify-between gap-2">
                  <span data-label="" className="block text-xs font-medium text-muted first-letter:uppercase">
                    {t("external agents")}
                  </span>
                  <span className="text-2xs text-faint">{t("shown in the ACP section below")}</span>
                </div>
                <button
                  type="button"
                  data-add-type="acp"
                  onClick={() => pickType("acp")}
                  className="group flex w-full min-w-0 items-center gap-3 rounded-md border border-border bg-bg p-2.5 text-left transition-colors hover:bg-hover"
                >
                  <span className="flex size-8 shrink-0 items-center justify-center rounded-sm border border-border bg-raised text-fg transition-colors group-hover:border-border-strong">
                    <GlyphIcon glyph={ACP_GLYPH} className="size-4" />
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className="flex flex-wrap items-center gap-1.5">
                      <span className="text-xs font-semibold leading-4 text-fg">{t("ACP agent")}</span>
                      <Badge variant="default">stdio</Badge>
                    </span>
                    <span className="mt-0.5 block text-2xs leading-4 text-muted">
                      {t("connect an external stdio agent that speaks the Agent Client Protocol")}
                    </span>
                  </span>
                  <ArrowRightIcon
                    aria-hidden="true"
                    className="size-3.5 shrink-0 text-faint transition-transform group-hover:translate-x-0.5 group-hover:text-fg"
                  />
                </button>
              </div>
            )}
          </div>
        ) : (
          <div data-add-modal-step={step} className="flex flex-col gap-3">
            {(allowBack ?? initialStep === "pick") && (
              <div>
                <Button variant="ghost" data-add-back="" onClick={goBack} className="-ml-1.5 px-1.5">
                  <ArrowLeftIcon className="size-3.5" />
                  {t("back")}
                </Button>
              </div>
            )}

            {step === "claude-oauth" && !capture && (
              <div role="group" aria-label={t("how it authenticates")} className="flex items-stretch gap-4 border-b border-border">
                {(
                  [
                    { id: "wizard", label: t("setup-token wizard") },
                    { id: "paste", label: t("paste token") },
                  ] as const
                ).map((tab) => {
                  const active = oauthMethod === tab.id;
                  return (
                    <button
                      key={tab.id}
                      type="button"
                      aria-pressed={active}
                      data-oauth-method={tab.id}
                      onClick={() => {
                        setOauthMethod(tab.id);
                        setUnverified(null);
                        startWizard.reset();
                        addAccount.reset();
                      }}
                      className={cn(
                        "flex h-8 items-center text-xs font-medium transition-colors",
                        active ? "text-fg shadow-[inset_0_-2px_0_0_var(--color-fg)]" : "text-muted hover:text-fg",
                      )}
                    >
                      {tab.label}
                    </button>
                  );
                })}
              </div>
            )}

            {step === "claude-oauth" && oauthMethod === "wizard" ? (
              capture ? (
                <CapturePanel
                  capture={capture}
                  reusedLabel={(id) => accountList?.accounts.find((a) => a.id === id)?.label}
                  capturedText={t("token captured · account added")}
                  onCaptured={(status) => {
                    onAdded?.(status.accountId ?? null);
                    settled(status.unverified ? null : 1500);
                  }}
                  onRestart={() => setCapture(null)}
                />
              ) : (
                <div className="flex flex-col gap-2.5">
                  <SettingsHint>
                    {t(
                      "Runs `claude setup-token` in a terminal here. Nothing opens a browser: copy the URL it prints, authorize it yourself, and paste the code back — the token is then stored as a new account.",
                    )}
                  </SettingsHint>
                  <SettingField label={t("label")}>
                    <Input
                      autoFocus
                      value={label}
                      onChange={(e) => setLabel(e.target.value)}
                      placeholder={t("work account")}
                    />
                  </SettingField>
                  {startWizard.isError && (
                    <SettingsNote mono={false} tone="danger" className="text-xs">
                      {startWizard.error.message}
                    </SettingsNote>
                  )}
                  <div className="flex items-center gap-1.5 pt-1">
                    <Button
                      variant="primary"
                      disabled={label.trim() === "" || startWizard.isPending}
                      onClick={() => startWizard.mutate()}
                    >
                      {startWizard.isPending && <CircleNotchIcon className="size-3 animate-spin" />}
                      {t("start wizard")}
                    </Button>
                    <Button onClick={() => onOpenChange(false)}>{t("cancel")}</Button>
                  </div>
                </div>
              )
            ) : (
              <div className="flex flex-col gap-2.5">
                <SettingField label={t("label")}>
                  <Input
                    autoFocus
                    value={label}
                    onChange={(e) => setLabel(e.target.value)}
                    placeholder={kind === "local" ? t("Local login") : t("work account")}
                  />
                </SettingField>
                {kind === "local" ? (
                  <>
                    <SettingsHint>{localHintText}</SettingsHint>
                    {(provider === "claude" || provider === "codex") && (
                      <SettingsHint>
                        {provider === "codex"
                          ? t("API key or custom endpoint set in your shell? Droppen doesn't take keys from your shell settings — ")
                          : t("API key or gateway set in your shell? Droppen doesn't take keys from your shell settings — ")}
                        <span className="inline max-md:block">
                          <button
                            type="button"
                            data-switch-to-env={provider}
                            onClick={() => pickType(provider === "codex" ? "codex-env" : "claude-env")}
                            className="inline-flex cursor-pointer items-center font-medium text-fg underline underline-offset-2 hover:text-fg/80 pointer-coarse:min-h-11 max-md:min-h-11"
                          >
                            {provider === "codex" ? t("add a Codex · env account") : t("add a Claude Code · env account")}
                          </button>
                        </span>
                      </SettingsHint>
                    )}
                  </>
                ) : kind === "native_login" ? (
                  <SettingsHint>
                    {t(
                      "Creates an isolated Antigravity account directory and opens `agy acp --login` here so you can sign in with Google. Supports quota monitoring and auto-rotation.",
                    )}
                  </SettingsHint>
                ) : kind === "env" ? (
                  <EnvBlockField
                    provider={provider}
                    value={env}
                    onChange={setEnv}
                    issue={block.issue}
                    warning={block.warning}
                  />
                ) : (
                  <SettingField label={t("oauth token")} hint={<>· {t("stored on the server, never shown again")}</>}>
                    <Input
                      type="password"
                      autoComplete="off"
                      value={secret}
                      onChange={(e) => setSecret(e.target.value)}
                      placeholder="sk-ant-oat…"
                      className="font-mono"
                    />
                  </SettingField>
                )}
                {localRequiresUpdate && (
                  <SettingsNote mono={false} tone="warn" className="text-xs">
                    {t("Update Droppen on this device first to add local login as an account")}
                  </SettingsNote>
                )}
                {existingLocalForStep && !(kind === "local" && addAccount.isError && addAccount.error instanceof DuplicateAccountError) && (
                  <SettingsNote mono={false} tone="warn" className="text-xs">
                    {t("Local login is already added as {{label}}", { label: existingLocalForStep.label })}
                  </SettingsNote>
                )}
                {unverified && (
                  <SettingsNote mono={false} tone="warn" className="text-xs">
                    {t("saved, but it could not be checked: {{why}}", { why: unverified })}
                  </SettingsNote>
                )}
                {addAccount.isError && (
                  <SettingsNote mono={false} tone="danger" className="text-xs">
                    {addAccount.error instanceof DuplicateAccountError
                      ? kind === "local"
                        ? addAccount.error.existingLabel
                          ? t("Local login is already added as {{label}}", { label: addAccount.error.existingLabel })
                          : t("Local login is already added for {{provider}}", { provider: PROVIDER_NAME[provider] })
                        : t("Already registered as {{label}}", { label: addAccount.error.existingLabel })
                      : addAccount.error.message}
                  </SettingsNote>
                )}
                <div className="flex items-center gap-1.5 pt-1">
                  <Button variant="primary" disabled={!formReady} onClick={() => addAccount.mutate()}>
                    {addAccount.isPending && <CircleNotchIcon className="size-3 animate-spin" />}
                    {kind === "native_login" ? t("add & sign in") : t("add account")}
                  </Button>
                  <Button onClick={() => onOpenChange(false)}>{t("cancel")}</Button>
                </div>
              </div>
            )}
          </div>
        )}
      </DialogContent>
    </Dialog>
  );
}
