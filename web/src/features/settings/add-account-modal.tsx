/*
 * Two-step "Add" modal for Settings › Agents & accounts:
 *   Step 1: pick the type (Claude Code · OAuth, Claude Code · env, Codex · env,
 *           or ACP agent).
 *   Step 2: run the matching wizard or env form inline inside the same dialog
 *           (or hand off cleanly to ACP's AgentDialog).
 *
 * Conforms to docs/ui-spec.md (0px radius, no shadows, 1px borders, at most 1
 * primary button visible in the dialog, Escape closes and restores focus).
 * OAuth tokens are write-only; env blocks are sent on add and only read back
 * when explicitly opening an account's env editor (`GET /api/accounts/{id}/env`).
 */
import { ArrowLeftIcon, CaretRightIcon, CircleNotchIcon } from "@phosphor-icons/react";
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
  quotaKey,
  useAccounts,
  type AccountKind,
  type AccountProvider,
} from "@/features/accounts/use-accounts";
import { ACP_GLYPH } from "@/features/sessions/acp-agent-icons";
import { CapturePanel, useCaptureSettled, WIZARD_WIDE } from "@/features/settings/account-wizards";
import { SETTING_LABEL_CLASS, SettingField, SettingsHint, SettingsNote } from "@/features/settings/layout";
import { cn } from "@/lib/cn";
import { useApi, useMachine } from "@/lib/machines/context";

type AccountConflict = components["schemas"]["AccountConflict"];
type SetupTokenStarted = components["schemas"]["SetupTokenStarted"];

export type AddEntryType = "claude-oauth" | "claude-env" | "codex-env" | "agy-native" | "acp";

type Step = "pick" | "claude-oauth" | "claude-env" | "codex-env" | "agy-native";
/**
 * How a Claude OAuth credential gets here. The wizard is not a separate server
 * kind — it is the OAuth mode driven from this app instead of from a token the
 * user minted elsewhere. Codex has no OAuth flow here, only env.
 */
type OAuthMethod = "wizard" | "paste";

/** POST /api/accounts answered 409: the same secret is already stored. */
class DuplicateAccountError extends Error {
  readonly existingLabel: string;
  constructor(existingLabel: string) {
    super("duplicate_account");
    this.existingLabel = existingLabel;
  }
}

const MODAL_WIDTH = "w-[min(28rem,calc(100vw-2rem))]";

export function AddAccountModal({
  open,
  onOpenChange,
  onSelectAcp,
  onAdded,
  onStartAgyLogin,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** Hand off to ACP's existing add-agent flow when the person picks "ACP agent". */
  onSelectAcp?: () => void;
  /** Called with the newly added account id (when known) so the list can highlight it. */
  onAdded?: (accountId: string | null) => void;
  /** Hand off directly to the Antigravity PTY login dialog once the native-login account is created. */
  onStartAgyLogin?: (account: components["schemas"]["Account"]) => void;
}) {
  const { t } = useTranslation();
  const api = useApi();
  const machine = useMachine();
  const queryClient = useQueryClient();
  const { data: accountList } = useAccounts();

  const [step, setStep] = useState<Step>("pick");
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

  const provider: AccountProvider = step === "codex-env" ? "codex" : step === "agy-native" ? "agy" : "claude";
  const kind: AccountKind = step === "claude-oauth" ? "oauth_token" : step === "agy-native" ? "native_login" : "env";
  // Parsed on every keystroke: the server applies the same rules, and a line
  // number is only useful while the line is still on screen.
  const block = parseEnvBlock(env, provider);

  const addAccount = useMutation({
    mutationFn: async () => {
      const res = await api.POST("/api/accounts", {
        body: {
          label: label.trim(),
          provider,
          kind,
          // One or the other, never both: the block is the credential for an
          // env account, the token is for an OAuth one, and native_login signs
          // in interactively in its own directory next.
          ...(kind === "env" ? { env } : kind === "oauth_token" ? { secret: secret.trim() } : {}),
        },
      });
      if (res.error) {
        if (res.response.status === 409) {
          throw new DuplicateAccountError((res.error as AccountConflict).existingLabel);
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
  });

  const resetFormState = () => {
    setOauthMethod("wizard");
    setLabel("");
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
    setStep("pick");
    returningToPickRef.current = false;
    resetFormState();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  // Restore focus to the choice button when backing out from Step 2 to Step 1.
  useEffect(() => {
    if (!open || step !== "pick" || !returningToPickRef.current) return;
    returningToPickRef.current = false;
    const btn = document.querySelector<HTMLElement>(`[data-add-type="${lastChoiceRef.current}"]`);
    btn?.focus();
  }, [open, step]);

  const pickType = (choice: AddEntryType) => {
    lastChoiceRef.current = choice;
    if (choice === "acp") {
      handingOffRef.current = true;
      onOpenChange(false);
      onSelectAcp?.();
      return;
    }
    resetFormState();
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
      : step === "claude-oauth"
        ? t("add Claude Code · OAuth")
        : step === "claude-env"
          ? t("add Claude Code · env")
          : step === "agy-native"
            ? t("add Antigravity · login")
            : t("add Codex · env");

  const credentialReady = kind === "native_login" ? true : kind === "env" ? block.issue === null : secret.trim() !== "";
  const formReady = label.trim() !== "" && credentialReady && !addAccount.isPending;

  const choices: Array<{
    id: AddEntryType;
    title: string;
    badge?: string;
    description: string;
    icon: "claude" | "codex" | "agy" | "acp";
  }> = [
    {
      id: "claude-oauth",
      title: "Claude Code · OAuth",
      badge: t("Recommended"),
      description: t("authorize via wizard or paste an OAuth token; supports quota monitoring and auto-rotation"),
      icon: "claude",
    },
    {
      id: "claude-env",
      title: "Claude Code · env",
      description: t("provide ANTHROPIC_API_KEY, ANTHROPIC_BASE_URL, or gateway variables"),
      icon: "claude",
    },
    {
      id: "codex-env",
      title: "Codex · env",
      description: t("provide OPENAI_API_KEY / CODEX_API_KEY and optional endpoint variables"),
      icon: "codex",
    },
    {
      id: "agy-native",
      title: "Antigravity · login",
      description: t("sign in via agy in an isolated account directory; supports quota monitoring and auto-rotation"),
      icon: "agy",
    },
    ...(onSelectAcp
      ? [
          {
            id: "acp" as const,
            title: t("ACP agent"),
            description: t("connect an external stdio agent that speaks the Agent Client Protocol"),
            icon: "acp" as const,
          },
        ]
      : []),
  ];

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        title={title}
        className={capture ? WIZARD_WIDE : MODAL_WIDTH}
        finalFocus={() => (handingOffRef.current ? false : true)}
      >
        {step === "pick" ? (
          <div data-add-modal-step="pick" className="flex flex-col gap-2">
            <SettingsHint>{t("Choose what to add. Managed accounts appear in the unified list; ACP agents appear below.")}</SettingsHint>
            <div className="flex flex-col">
              {choices.map((choice, idx) => (
                <button
                  key={choice.id}
                  type="button"
                  autoFocus={idx === 0}
                  data-add-type={choice.id}
                  onClick={() => pickType(choice.id)}
                  className="relative -mt-px flex min-h-12 w-full min-w-0 items-center gap-2.5 border border-border bg-bg px-2.5 py-2 text-left first:mt-0 hover:bg-hover"
                >
                  {choice.icon === "acp" ? (
                    <GlyphIcon glyph={ACP_GLYPH} className="size-4 shrink-0 text-fg" />
                  ) : (
                    <SourceIcon source={choice.icon} className="size-4 shrink-0 text-fg" />
                  )}
                  <span className="min-w-0 flex-1">
                    <span className="flex flex-wrap items-center gap-1.5">
                      <span className={SETTING_LABEL_CLASS}>{choice.title}</span>
                      {choice.badge && <Badge variant="outline">{choice.badge}</Badge>}
                    </span>
                    <span className="mt-0.5 block text-2xs leading-4 text-faint">{choice.description}</span>
                  </span>
                  <CaretRightIcon aria-hidden="true" className="size-3 shrink-0 text-faint" />
                </button>
              ))}
            </div>
          </div>
        ) : (
          <div data-add-modal-step={step} className="flex flex-col gap-3">
            <div>
              <Button variant="ghost" data-add-back="" onClick={goBack} className="-ml-1.5 px-1.5">
                <ArrowLeftIcon className="size-3.5" />
                {t("back")}
              </Button>
            </div>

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
                    placeholder={t("work account")}
                  />
                </SettingField>
                {kind === "native_login" ? (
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
                {unverified && (
                  <SettingsNote mono={false} tone="warn" className="text-xs">
                    {t("saved, but it could not be checked: {{why}}", { why: unverified })}
                  </SettingsNote>
                )}
                {addAccount.isError && (
                  <SettingsNote mono={false} tone="danger" className="text-xs">
                    {addAccount.error instanceof DuplicateAccountError
                      ? t("Already registered as {{label}}", { label: addAccount.error.existingLabel })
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
