import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { CheckIcon, CopyIcon, CircleNotchIcon } from "@phosphor-icons/react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { SettingField, SettingsNote } from "@/features/settings/layout";
import { EnvBlockField } from "@/features/accounts/env-block-field";
import { parseEnvBlock } from "@/features/accounts/env-block";
import {
  accountsKey,
  accountProvider,
  quotaKey,
  useAccounts,
  type Account,
} from "@/features/accounts/use-accounts";
import { XtermPane } from "@/features/terminals/lazy-xterm-pane";
import { useCopy } from "@/lib/clipboard";
import { useApi, useMachine } from "@/lib/machines/context";
import { mq } from "@/lib/machines/query";

type SetupTokenStatus = components["schemas"]["SetupTokenStatus"];
type SetupTokenStarted = components["schemas"]["SetupTokenStarted"];

export const WIZARD_WIDE = "w-[min(48rem,calc(100vw-2rem))]";
const WIDE = WIZARD_WIDE;
const TERMINAL_BOX = "h-[min(50vh,22rem)] overflow-hidden rounded border border-border";

/** The URL to authorize, as text to copy. Nothing here opens a browser. */
function AuthUrlBlock({ url }: { url: string }) {
  const { t } = useTranslation();
  const { copied, copy } = useCopy();

  return (
    <div className="flex flex-col gap-1">
      <span className="text-2xs text-faint">{t("open this url yourself to authorize")}</span>
      <div className="flex items-center gap-1.5">
        <Input readOnly value={url} onFocus={(e) => e.currentTarget.select()} className="flex-1 font-mono" />
        <Button onClick={() => copy(url)} className="shrink-0 px-2">
          {copied ? <CheckIcon className="size-3" /> : <CopyIcon className="size-3" />}
          {copied ? t("copied") : t("copy")}
        </Button>
      </div>
    </div>
  );
}

/** The code the authorization page showed, typed into the wizard for the user. */
function CodeBox({ captureId }: { captureId: string }) {
  const api = useApi();
  const { t } = useTranslation();
  const [code, setCode] = useState("");
  const [sent, setSent] = useState(false);

  const submit = useMutation({
    mutationFn: async () => {
      const res = await api.POST("/api/accounts/setup-token/{captureId}/code", {
        params: { path: { captureId } },
        body: { code: code.trim() },
      });
      if (res.error) throw new Error(res.error.error);
    },
    onSuccess: () => {
      // Never keep it around: it is single-use, and the server has it now.
      setCode("");
      setSent(true);
    },
  });

  return (
    <div className="flex flex-col gap-1">
      <span className="text-2xs text-faint">{t("paste the code the page gave you")}</span>
      <div className="flex items-center gap-1.5">
        <Input
          value={code}
          autoComplete="off"
          spellCheck={false}
          onChange={(e) => {
            setCode(e.target.value);
            setSent(false);
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter" && code.trim() !== "") submit.mutate();
          }}
          placeholder={t("authorization code")}
          className="flex-1 font-mono"
        />
        <Button
          variant="primary"
          disabled={code.trim() === "" || submit.isPending}
          onClick={() => submit.mutate()}
          className="shrink-0"
        >
          {submit.isPending && <CircleNotchIcon className="size-3 animate-spin" />}
          {t("submit code")}
        </Button>
      </div>
      {submit.isError && <SettingsNote tone="danger">{submit.error.message}</SettingsNote>}
      {sent && !submit.isError && <SettingsNote tone="faint">{t("code sent — waiting for the token…")}</SettingsNote>}
    </div>
  );
}

/**
 * A running capture: the URL to copy, the code to paste back, and what became
 * of the token.
 *
 * The wizard's terminal is still there and still attachable, but it is no longer
 * how the flow is driven — it runs at a fixed width so nothing it prints gets
 * wrapped, which makes it awkward to read in a narrow pane. So it is folded away
 * behind a disclosure, for when something has gone wrong and the output matters.
 */
export function CapturePanel({
  capture,
  onCaptured,
  onRestart,
  reusedLabel,
  capturedText,
}: {
  capture: SetupTokenStarted;
  /** The capture stored a token; `accountId` names where it landed. */
  onCaptured: (status: SetupTokenStatus) => void;
  /** Start over after the CLI gave up. */
  onRestart: () => void;
  /** Names the account a token already on file belongs to. */
  reusedLabel?: (accountId: string | undefined) => string | undefined;
  /** What to say when a token lands: an account was added, or replaced. */
  capturedText: string;
}) {
  const api = useApi();
  const machine = useMachine();
  const { t } = useTranslation();
  const [showTerminal, setShowTerminal] = useState(false);
  const handled = useRef(false);

  const { data: status } = useQuery({
    queryKey: mq(machine, "setup-token", capture.captureId),
    queryFn: async () => {
      const res = await api.GET("/api/accounts/setup-token/{captureId}", {
        params: { path: { captureId: capture.captureId } },
      });
      if (res.error) throw new Error(res.error.error);
      return res.data;
    },
    // Polling stops the moment the capture settles, which also keeps the
    // "captured" result stable for the effect below.
    refetchInterval: (query) => (query.state.data?.status === "pending" ? 1500 : false),
  });

  useEffect(() => {
    if (status?.status !== "captured" || handled.current) return;
    handled.current = true;
    onCaptured(status);
  }, [status, onCaptured]);

  const pending = status?.status === "pending" || status === undefined;
  // A reused token minted nothing new: the CLI handed back one an account
  // already holds, so name that account rather than claim an add.
  const already = status?.reused ? reusedLabel?.(status.accountId) : undefined;

  return (
    <div className="flex flex-col gap-2">
      {status?.authUrl && <AuthUrlBlock url={status.authUrl} />}
      {pending && status?.authUrl && <CodeBox captureId={capture.captureId} />}
      {pending && !status?.authUrl && (
        <SettingsNote tone="faint" className="flex items-center gap-1.5">
          <CircleNotchIcon className="size-3 animate-spin" />
          {t("waiting for the authorization url…")}
        </SettingsNote>
      )}
      {status?.status === "captured" && (
        <SettingsNote tone={status.reused ? "muted" : "ok"} className="flex items-center gap-1.5">
          <CheckIcon className="size-3.5" />
          {!status.reused
            ? capturedText
            : already
              ? t("Token already registered as {{label}}", { label: already })
              : t("Token already registered")}
        </SettingsNote>
      )}
      {status?.unverified && (
        <SettingsNote tone="warn">
          {t("saved, but it could not be checked: {{why}}", { why: status.unverified })}
        </SettingsNote>
      )}
      {(status?.status === "exited" || status?.status === "error") && (
        <div className="flex flex-wrap items-center gap-2">
          <SettingsNote tone="warn">
            {status.error ?? t("the wizard exited before a token appeared — try again")}
            {/* -1 is the wizard being killed rather than exiting itself. */}
            {status.exitCode !== undefined && ` (exit ${status.exitCode})`}
          </SettingsNote>
          <Button onClick={onRestart}>{t("try again")}</Button>
        </div>
      )}
      <Button
        variant="ghost"
        onClick={() => setShowTerminal((on) => !on)}
        className="h-auto self-start px-0 font-mono text-2xs text-faint hover:bg-transparent hover:text-muted"
      >
        {showTerminal ? t("hide the wizard's terminal") : t("show the wizard's terminal")}
      </Button>
      {showTerminal && (
        <div className={TERMINAL_BOX}>
          <XtermPane id={capture.terminalId} visible />
        </div>
      )}
    </div>
  );
}

/**
 * Both wizard flows end the same way: re-read the account list and the quota
 * that hangs off it, then let the result stand for a moment before closing.
 */
export function useCaptureSettled(onDone: () => void) {
  const machine = useMachine();
  const queryClient = useQueryClient();
  // `null` re-reads the caches but leaves the dialog open, for the one outcome
  // the user has to actually read: stored without anything vouching for it.
  return (delay: number | null = 1500) => {
    void queryClient.invalidateQueries({ queryKey: accountsKey(machine) });
    void queryClient.invalidateQueries({ queryKey: quotaKey(machine) });
    if (delay !== null) setTimeout(onDone, delay);
  };
}

/**
 * `claude setup-token` in a terminal here: the CLI prints an authorization URL,
 * which is shown as text to copy — nothing opens a browser on the machine
 * running remote-hand, which for a phone on the other end of it would be a
 * window nobody is looking at. The code comes back through this dialog, and the
 * server lifts the token off the stream. The browser only ever sees the
 * capture's status.
 */
export function SetupTokenDialog({
  open,
  onOpenChange,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const api = useApi();
  const { t } = useTranslation();
  const [label, setLabel] = useState("");
  const [capture, setCapture] = useState<SetupTokenStarted | null>(null);
  // Refetched by the invalidation below, so a reused token can be named.
  const { data: accountList } = useAccounts();
  const settled = useCaptureSettled(() => onOpenChange(false));

  useEffect(() => {
    if (!open) return;
    setLabel("");
    setCapture(null);
  }, [open]);

  const start = useMutation({
    mutationFn: async () => {
      const res = await api.POST("/api/accounts/setup-token", { body: { label: label.trim() } });
      if (res.error) throw new Error(res.error.error);
      return res.data;
    },
    onSuccess: (data) => setCapture(data),
  });

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent title={t("run setup-token wizard")} className={capture ? WIDE : undefined}>
        {!capture ? (
          <div className="flex flex-col gap-2">
            <p className="text-2xs text-faint">
              {t(
                "Runs `claude setup-token` in a terminal here. Nothing opens a browser: copy the URL it prints, authorize it yourself, and paste the code back — the token is then stored as a new account.",
              )}
            </p>
            <SettingField label={t("label")} tone="faint">
              <Input
                autoFocus
                value={label}
                onChange={(e) => setLabel(e.target.value)}
                placeholder={t("work account")}
                className="font-mono"
              />
            </SettingField>
            {start.isError && <SettingsNote tone="danger">{start.error.message}</SettingsNote>}
            <Button
              variant="primary"
              disabled={label.trim() === "" || start.isPending}
              onClick={() => start.mutate()}
            >
              {start.isPending && <CircleNotchIcon className="size-3 animate-spin" />}
              {t("start wizard")}
            </Button>
          </div>
        ) : (
          <CapturePanel
            capture={capture}
            // A reused token minted nothing new: the CLI handed back a token an
            // account already holds, so name that account instead of claiming an
            // add. The list is refetched by the invalidation, so by the time this
            // renders the label is there.
            reusedLabel={(id) => accountList?.accounts.find((a) => a.id === id)?.label}
            capturedText={t("token captured · account added")}
            // A token nothing could vouch for is the one outcome worth reading,
            // so the dialog stays open on it instead of closing on a tick.
            onCaptured={(status) => settled(status.unverified ? null : 1500)}
            onRestart={() => setCapture(null)}
          />
        )}
      </DialogContent>
    </Dialog>
  );
}

/**
 * A new credential for an account that already exists.
 *
 * The account keeps its id, and with it every session bound to it — which is
 * the point: an account whose quota ran out is re-authorized and the sessions
 * running under it carry on, rather than being re-pointed one at a time.
 *
 * Two ways in, because there are two ways to hold a credential: run the OAuth
 * wizard here, or paste one in. An env account — either CLI's — has no OAuth
 * flow at all, so for those the block is the only offer. The block is read
 * back from the server first, so this opens on what is stored: a value can be
 * corrected without every other line being retyped. Saving still replaces the
 * whole block, which is what the box says.
 */
export function ReauthDialog({
  account,
  onOpenChange,
}: {
  /** The account to re-authorize or edit; null keeps the dialog closed. */
  account: Account | null;
  onOpenChange: (open: boolean) => void;
}) {
  const machine = useMachine();
  const api = useApi();
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const [capture, setCapture] = useState<SetupTokenStarted | null>(null);
  const [secret, setSecret] = useState("");
  // `null` until the stored block arrives: the box must not open empty and
  // then fill under somebody who has started typing.
  const [env, setEnv] = useState<string | null>(null);
  const [unverified, setUnverified] = useState<string | null>(null);
  const settled = useCaptureSettled(() => onOpenChange(false));
  const provider = account ? accountProvider(account) : "claude";
  const kind = account?.kind ?? "oauth_token";
  const oauth = kind === "oauth_token";
  // The list carries the names only; this is the one read that brings the
  // values back, and only for the account being edited.
  const stored = useQuery({
    queryKey: mq(machine, "account-env", account?.id ?? ""),
    queryFn: async () => {
      const res = await api.GET("/api/accounts/{id}/env", { params: { path: { id: account!.id } } });
      if (res.error) throw new Error(res.error.error);
      return res.data;
    },
    enabled: account !== null && !oauth,
  });

  useEffect(() => {
    setCapture(null);
    setSecret("");
    setEnv(null);
    setUnverified(null);
  }, [account]);

  useEffect(() => {
    // Filling it again when the same account is reopened is wanted; filling it
    // over edits in progress is not, so this follows the account object and
    // the data it read, not every refetch.
    if (!oauth && stored.data) setEnv(stored.data.env ?? "");
  }, [account, oauth, stored.data]);

  const block = parseEnvBlock(env ?? "", provider);

  const start = useMutation({
    mutationFn: async (id: string) => {
      const res = await api.POST("/api/accounts/{id}/setup-token", { params: { path: { id } } });
      if (res.error) throw new Error(res.error.error);
      return res.data;
    },
    onSuccess: (data) => setCapture(data),
  });

  const paste = useMutation({
    mutationFn: async (id: string) => {
      const res = await api.PATCH("/api/accounts/{id}", {
        params: { path: { id } },
        // The block replaces the whole previous one; an OAuth account takes a
        // token instead. Never both.
        body: oauth ? { secret: secret.trim() } : { env: env ?? "" },
      });
      if (res.error) throw new Error(res.error.error);
      return res.data;
    },
    onSuccess: (data) => {
      // Never keep the token around once the server has it. The block stays
      // on screen: it is what was just saved, and the dialog may stay open to
      // report an unverified save.
      setSecret("");
      // Opening the editor again shows the saved text, not the pre-edit one.
      if (!oauth && env !== null) queryClient.setQueryData(mq(machine, "account-env", account?.id ?? ""), { env });
      // Stored, but no check ran: say so and stay open rather than close on a
      // green tick the server never earned.
      setUnverified(data?.unverified ?? null);
      settled(data?.unverified ? null : 600);
    },
  });

  return (
    <Dialog open={account !== null} onOpenChange={onOpenChange}>
      <DialogContent title={t(oauth ? "re-authorize account" : "edit environment variables")} className={capture ? WIDE : undefined}>
        {capture ? (
          <CapturePanel
            capture={capture}
            capturedText={t("token captured · account updated")}
            onCaptured={(status) => settled(status.unverified ? null : 1500)}
            onRestart={() => setCapture(null)}
          />
        ) : (
          <div className="flex flex-col gap-2">
            <p className="text-2xs text-faint">
              {t(
                oauth
                  ? "Replaces this account's credential in place. The account keeps its id, so every session already running under it carries on."
                  : "Shown as stored. Saving replaces the whole block; the account keeps its id, so every session already running under it carries on.",
              )}
            </p>
            {oauth && (
              <>
                {start.isError && <SettingsNote tone="danger">{start.error.message}</SettingsNote>}
                <Button
                  variant="primary"
                  disabled={!account || start.isPending}
                  onClick={() => account && start.mutate(account.id)}
                >
                  {start.isPending && <CircleNotchIcon className="size-3 animate-spin" />}
                  {t("run setup-token wizard")}
                </Button>
                <div className="text-center font-mono text-2xs text-faint">{t("or")}</div>
              </>
            )}
            {oauth ? (
              <SettingField
                label={t("oauth token")}
                hint={<>· {t("checked against Anthropic before it is stored")}</>}
                tone="faint"
              >
                <Input
                  type="password"
                  autoComplete="off"
                  value={secret}
                  onChange={(e) => setSecret(e.target.value)}
                  placeholder="sk-ant-oat…"
                  className="font-mono"
                />
              </SettingField>
            ) : stored.isPending ? (
              <SettingsNote tone="faint" className="flex items-center gap-1.5">
                <CircleNotchIcon className="size-3 animate-spin" />
                {t("reading this account's environment variables…")}
              </SettingsNote>
            ) : stored.isError ? (
              <div className="flex flex-wrap items-center gap-2">
                <SettingsNote tone="danger">{stored.error.message}</SettingsNote>
                <Button onClick={() => void stored.refetch()}>{t("try again")}</Button>
              </div>
            ) : (
              <EnvBlockField
                provider={provider}
                value={env ?? ""}
                onChange={setEnv}
                issue={block.issue}
                warning={block.warning}
                hint={t("this is the block as stored; saving replaces it whole")}
              />
            )}
            {paste.isError && <SettingsNote tone="danger">{paste.error.message}</SettingsNote>}
            {unverified && (
              <SettingsNote tone="warn">
                {t("saved, but it could not be checked: {{why}}", { why: unverified })}
              </SettingsNote>
            )}
            <Button
              variant={oauth ? "secondary" : "primary"}
              disabled={!account || (oauth ? secret.trim() === "" : env === null || block.issue !== null) || stored.isError || paste.isPending}
              onClick={() => account && paste.mutate(account.id)}
            >
              {paste.isPending && <CircleNotchIcon className="size-3 animate-spin" />}
              {paste.isPending ? t("checking the token…") : t(oauth ? "save token" : "save environment variables")}
            </Button>
          </div>
        )}
      </DialogContent>
    </Dialog>
  );
}

interface UsageLoginErrorBody {
  error: string;
  code?: string;
}

class UsageLoginRequestError extends Error {
  readonly status: number;
  readonly code?: string;
  constructor(body: UsageLoginErrorBody, status: number) {
    super(body.error);
    this.status = status;
    this.code = typeof body.code === "string" ? body.code : undefined;
  }
}

function formatUsageLoginBusy(
  err: UsageLoginRequestError,
  phase: "start" | "verify",
  t: (key: string) => string,
): string {
  if (err.code === "login_terminal_running") {
    return t("finish signing in in the terminal first, then verify again");
  }
  if (err.code === "probe_holding_lock") {
    return phase === "start"
      ? t("a background usage or model probe is running for this account — wait a few seconds and try again")
      : t("a background usage or model probe is still running for this account — wait a few seconds and verify again");
  }
  return err.message;
}

/**
 * `claude auth login` into the account's own probe config dir, which is what
 * the quota probe later reads. The token from setup-token cannot do this: its
 * scope covers inference only.
 */
export function UsageLoginDialog({
  account,
  onOpenChange,
}: {
  /** The account to log in; null keeps the dialog closed. */
  account: Account | null;
  onOpenChange: (open: boolean) => void;
}) {
  const machine = useMachine();
  const api = useApi();
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const [terminalId, setTerminalId] = useState<string | null>(null);
  const [notYet, setNotYet] = useState(false);
  const [busyError, setBusyError] = useState<UsageLoginRequestError | null>(null);
  const [retrying, setRetrying] = useState(false);
  const startedFor = useRef<string | null>(null);
  const terminalIdRef = useRef<string | null>(null);
  const verifiedRef = useRef(false);
  const retryTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const autoRetriesRef = useRef(0);

  const clearRetryTimer = () => {
    if (retryTimerRef.current !== null) {
      clearTimeout(retryTimerRef.current);
      retryTimerRef.current = null;
    }
    setRetrying(false);
  };

  const killIfUnverified = () => {
    const tid = terminalIdRef.current;
    terminalIdRef.current = null;
    if (tid && !verifiedRef.current) {
      void api.DELETE("/api/terminals/{id}", { params: { path: { id: tid } } });
    }
  };

  const isAgy = account?.provider === "agy";

  const start = useMutation({
    mutationFn: async (id: string) => {
      const res = isAgy
        ? await api.POST("/api/accounts/{id}/agy-login", { params: { path: { id } } })
        : await api.POST("/api/accounts/{id}/usage-login", { params: { path: { id } } });
      if (res.error) throw new UsageLoginRequestError(res.error as UsageLoginErrorBody, res.response.status);
      return { id, terminalId: res.data.terminalId };
    },
    onSuccess: ({ id, terminalId: tid }) => {
      // Dialog closed or switched account while `POST usage-login` was waiting
      // for the lock: kill the late-arriving terminal immediately so it never
      // holds `ProbeLock` in the background.
      if (startedFor.current !== id) {
        void api.DELETE("/api/terminals/{id}", { params: { path: { id: tid } } });
        return;
      }
      terminalIdRef.current = tid;
      setTerminalId(tid);
    },
  });

  const verify = useMutation({
    mutationFn: async (id: string) => {
      const res = isAgy
        ? await api.POST("/api/accounts/{id}/agy-verify", { params: { path: { id } } })
        : await api.POST("/api/accounts/{id}/usage-verify", { params: { path: { id } } });
      if (res.error) throw new UsageLoginRequestError(res.error as UsageLoginErrorBody, res.response.status);
      return res.data;
    },
    onMutate: () => {
      clearRetryTimer();
      setNotYet(false);
      setBusyError(null);
    },
    onSuccess: (data) => {
      autoRetriesRef.current = 0;
      if (!data.loggedIn) {
        setNotYet(true);
        return;
      }
      verifiedRef.current = true;
      void queryClient.invalidateQueries({ queryKey: accountsKey(machine) });
      void queryClient.invalidateQueries({ queryKey: quotaKey(machine) });
      onOpenChange(false);
    },
    onError: (err, id) => {
      if (err instanceof UsageLoginRequestError && err.status === 409) {
        setBusyError(err);
        // When a background probe holds the lock (code `probe_holding_lock`),
        // retry automatically a couple of times while keeping manual Verify
        // available. Do not auto-retry `login_terminal_running`, which waits
        // on the user to finish signing in.
        if (err.code === "probe_holding_lock" && autoRetriesRef.current < 2 && startedFor.current === id) {
          autoRetriesRef.current += 1;
          setRetrying(true);
          retryTimerRef.current = setTimeout(() => {
            retryTimerRef.current = null;
            if (startedFor.current === id) verify.mutate(id);
          }, 3_000);
        }
      }
    },
  });

  // One wizard per account; closing or switching accounts kills any unverified
  // login terminal so `claude auth login` never holds `ProbeLock` behind a
  // dismissed dialog.
  useEffect(() => {
    if (!account) {
      clearRetryTimer();
      killIfUnverified();
      startedFor.current = null;
      verifiedRef.current = false;
      autoRetriesRef.current = 0;
      setTerminalId(null);
      setNotYet(false);
      setBusyError(null);
      start.reset();
      verify.reset();
      return;
    }
    if (startedFor.current === account.id) return;
    clearRetryTimer();
    killIfUnverified();
    startedFor.current = account.id;
    verifiedRef.current = false;
    autoRetriesRef.current = 0;
    setTerminalId(null);
    setNotYet(false);
    setBusyError(null);
    start.reset();
    verify.reset();
    start.mutate(account.id);
  }, [account]); // eslint-disable-line react-hooks/exhaustive-deps

  // Also kill an unverified login terminal if the parent unmounts while open.
  useEffect(() => {
    return () => {
      if (retryTimerRef.current !== null) clearTimeout(retryTimerRef.current);
      const tid = terminalIdRef.current;
      terminalIdRef.current = null;
      if (tid && !verifiedRef.current) {
        void api.DELETE("/api/terminals/{id}", { params: { path: { id: tid } } });
      }
    };
  }, [api]);

  const startBusy = start.error instanceof UsageLoginRequestError && start.error.status === 409;
  const verifyHardError =
    verify.isError && !(verify.error instanceof UsageLoginRequestError && verify.error.status === 409);

  return (
    <Dialog open={account !== null} onOpenChange={onOpenChange}>
      <DialogContent title={isAgy ? t("sign in to Antigravity") : t("enable usage")} className={terminalId ? WIDE : undefined}>
        <div className="flex flex-col gap-2">
          <p className="text-2xs text-faint">
            {isAgy
              ? t(
                  "Runs `agy acp --login` in this account's isolated directory so Droppen can run Antigravity sessions, read quota, and rotate accounts automatically. Press verify once sign-in finishes.",
                )
              : t(
                  "Optional: runs `claude auth login` in this account's own config dir so Droppen can refresh its quota while idle. Active sessions report usage on their own. Press verify once the CLI reports you are logged in.",
                )}
          </p>
          {start.isError && (
            <div className="flex flex-col gap-2">
              <SettingsNote tone={startBusy ? "warn" : "danger"}>
                {startBusy && start.error instanceof UsageLoginRequestError
                  ? formatUsageLoginBusy(start.error, "start", t)
                  : start.error.message}
              </SettingsNote>
              <div className="flex flex-wrap items-center gap-2">
                <Button
                  variant="primary"
                  disabled={!account || start.isPending}
                  onClick={() => account && start.mutate(account.id)}
                >
                  {t("try again")}
                </Button>
                <Button variant="ghost" onClick={() => onOpenChange(false)}>
                  {t("cancel")}
                </Button>
              </div>
            </div>
          )}
          {terminalId ? (
            <div className={TERMINAL_BOX}>
              <XtermPane id={terminalId} visible />
            </div>
          ) : (
            !start.isError && (
              <SettingsNote tone="faint" className="flex items-center gap-1.5">
                <CircleNotchIcon className="size-3 animate-spin" />
                {t("starting the login wizard…")}
              </SettingsNote>
            )
          )}
          <div className="flex flex-wrap items-center gap-2">
            <Button
              variant="primary"
              disabled={!account || !terminalId || verify.isPending}
              onClick={() => {
                if (!account) return;
                autoRetriesRef.current = 0;
                verify.mutate(account.id);
              }}
            >
              {verify.isPending && <CircleNotchIcon className="size-3 animate-spin" />}
              {t("verify")}
            </Button>
            {notYet && (
              <SettingsNote tone="warn">
                {t("not logged in yet — finish the login in the terminal")}
              </SettingsNote>
            )}
            {busyError && (
              <SettingsNote tone="warn">
                {formatUsageLoginBusy(busyError, "verify", t)}
                {retrying ? ` (${t("retrying…")})` : ""}
              </SettingsNote>
            )}
            {verifyHardError && <SettingsNote tone="danger">{verify.error.message}</SettingsNote>}
          </div>
        </div>
      </DialogContent>
    </Dialog>
  );
}
