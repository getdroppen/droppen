import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Fragment, useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import { SettingsPage } from "@/features/settings/settings-page";
import {
  SETTINGS_PROSE_MAX_WIDTH,
  SettingField,
  SettingsColumn,
  SettingsNote,
  SettingsSection,
  SettingsTable,
  SettingsTableRow,
} from "@/features/settings/layout";
import { cn } from "@/lib/cn";
import { formatClockSkewSpan, formatTime } from "@/lib/format";
import { hubWebOrigin } from "./handoff";
import { cloudKey, cloudStatusQuery, failure, useLinkFlow } from "./link-flow";
import { linkErrorText, type OpenerState } from "./opener";
import { BrowserSignInWaiting, startDroppenSignIn } from "./browser-sign-in";
import { useApi, useMachine } from "@/lib/machines/context";
import { CheckboxField } from "@/components/ui/checkbox-field";
import { Switch } from "@/components/ui/switch";

/*
 * The Droppen half of Settings → Access, on the computer's own page (never on
 * droppen.app): sign this computer in to Droppen through a droppen.app popup
 * (docs/local-aggregator.md §3.1) — or, in the Droppen desktop app and when a
 * browser blocks the popup, through a browser tab (the browser hand-off,
 * §4.9, `browser-sign-in.tsx`) — see how its link stands, disconnect it.
 * Passwords and recovery words are only ever typed into droppen.app; this
 * page hands the popup's enrollment code to the local server and nothing else.
 */

type CloudStatus = components["schemas"]["CloudStatus"];
/** How this device's identity key renewal stands (`GET /api/cloud`'s `link.rotation`). */
export type CloudRotation = components["schemas"]["CloudRotation"];

export { cloudKey };

function Fingerprint({ value }: { value: string | null | undefined }) {
  if (!value) return null;
  return <span data-testid="machine-fingerprint" className="font-mono text-xs tracking-wide text-fg">{value}</span>;
}

export function DroppenSection({ embedded = false }: { embedded?: boolean } = {}) {
  const machine = useMachine();
  const api = useApi();
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  // The access tab frames this below the local login (`access-section.tsx`);
  // on its own it stays a page, as the tests mount it.
  const Page = embedded ? Fragment : SettingsPage;
  // The page's one sign-in: the first-run card may have started it (`link-flow.ts`).
  const { flow, setFlow, opener } = useLinkFlow();
  const [hubInput, setHubInput] = useState("");
  const [advanced, setAdvanced] = useState(false);
  const [deleteCopies, setDeleteCopies] = useState(false);
  const [confirmUnlink, setConfirmUnlink] = useState(false);

  const busy =
    flow.kind === "starting" || flow.kind === "waiting" || flow.kind === "finishing" || flow.kind === "enrolling" || flow.kind === "blocked" || flow.kind === "browser";
  const { data: status, isPending, error } = useQuery({
    ...cloudStatusQuery(machine, api),
    refetchInterval: (q) => (busy || q.state.data?.state === "enrolling" ? 1000 : 5000),
  });

  // Linked while the flow waited (the popup's `done` may never come if it was
  // closed; a browser hand-off's answer may be missed between two looks): the flow is over.
  useEffect(() => {
    if (status?.state === "linked" && (flow.kind === "enrolling" || flow.kind === "done" || flow.kind === "closed" || flow.kind === "browser" || flow.kind === "finishing" || flow.kind === "expired"))
      setFlow({ kind: "idle" });
  }, [status?.state, flow.kind, setFlow]);

  const unlink = useMutation({
    mutationFn: async () => {
      const res = await api.POST("/api/cloud/unlink", { body: { deleteCopies } });
      if (!res.data) throw await failure(res);
      return res.data;
    },
    onSuccess: (data) => {
      queryClient.setQueryData(cloudKey(machine), data);
      setConfirmUnlink(false);
      setFlow({ kind: "idle" });
    },
  });

  // Which local accounts see the other devices here (S1-7, §4.6).
  const access = useMutation({
    mutationFn: async ({ user, remote }: { user: string; remote: boolean }) => {
      const res = await api.PUT("/api/cloud/access", { body: { user, remote } });
      if (!res.data) throw await failure(res);
      return res.data;
    },
    onSuccess: (data) => queryClient.setQueryData(cloudKey(machine), data),
  });

  // "I added this device": the owner of a link enrolled from the command line (S1-7).
  const claim = useMutation({
    mutationFn: async () => {
      const res = await api.POST("/api/cloud/claim");
      if (!res.data) throw await failure(res);
      return res.data;
    },
    onSuccess: (data) => queryClient.setQueryData(cloudKey(machine), data),
  });

  // The aggregator (S1-4): this computer controlling the other devices with its one identity.
  const aggregator = useMutation({
    mutationFn: async (enabled: boolean) => {
      const res = await api.POST("/api/cloud/aggregator", { body: { enabled } });
      if (!res.data) throw await failure(res);
      return res.data;
    },
    onSuccess: (data) => queryClient.setQueryData(cloudKey(machine), data),
  });

  // Its identity key renewed elsewhere, and only the retired key left here (docs/host-identity-rotation.md §3.8
  // 「只剩退役钥时」): its key put aside for good, a fresh one made, and it signs in again under a new id.
  const fresh = useMutation({
    mutationFn: async () => {
      const res = await api.POST("/api/cloud/re-enroll-fresh");
      if (!res.data) throw await failure(res);
      return res.data;
    },
    onSuccess: () => {
      setFlow({ kind: "idle" });
      void queryClient.invalidateQueries({ queryKey: cloudKey(machine) });
    },
  });

  const typedHub = advanced && hubInput.trim() ? hubWebOrigin(hubInput) : null;
  const hubWeb = typedHub ?? status?.hubWeb ?? null;
  const signIn = () => {
    // Synchronously, in the click: a popup blocker lets only these through.
    if (!hubWeb) return;
    startDroppenSignIn(opener, hubWeb, { hub: typedHub ?? undefined });
  };

  if (isPending) {
    return (
      <div className="p-3">
        <Spinner />
      </div>
    );
  }
  if (!status) {
    return <div data-signal="failed" className="p-3 font-mono text-2xs text-danger">{error instanceof Error ? error.message : t("something went wrong")}</div>;
  }

  const isLinkedView =
    status.localAuth &&
    !(busy || flow.kind === "closed" || flow.kind === "expired" || (flow.kind === "error" && status.state === "none")) &&
    (status.state === "linked" || status.state === "not_hosting" || status.state === "enrolling");

  return (
    <Page>
      <SettingsSection title="Droppen" data-testid="droppen-section" data-state={status.state} data-flow={flow.kind}>
        {isLinkedView ? (
          <Linked status={status} onAggregator={(enabled) => aggregator.mutate(enabled)} aggregatorBusy={aggregator.isPending} />
        ) : (
          <SettingsColumn className="flex flex-col gap-3 p-3 md:p-4">
            {!status.localAuth ? (
              <NoLocalAccount />
            ) : busy || flow.kind === "closed" || flow.kind === "expired" || (flow.kind === "error" && status.state === "none") ? (
              <InProgress
                flow={flow}
                status={status}
                onReopen={() => opener.reopen()}
                onCancel={() => opener.cancel()}
                onRetry={signIn}
                onContinueInBrowser={() => opener.continueInBrowser()}
              />
            ) : status.state === "removed" ? (
              <Removed onRejoin={signIn} canManage={status.canManage} />
            ) : status.state === "broken" ? (
              <p data-signal="failed" className={cn("font-mono text-2xs break-words text-danger", SETTINGS_PROSE_MAX_WIDTH)}>{status.link?.error ?? t("this device's Droppen state does not load")}</p>
            ) : (
              <SignedOut
                status={status}
                done={flow.kind === "done" ? flow : null}
                advanced={advanced}
                setAdvanced={setAdvanced}
                hubInput={hubInput}
                setHubInput={setHubInput}
                hubValid={!advanced || !hubInput.trim() || typedHub !== null}
                onSignIn={signIn}
              />
            )}
          </SettingsColumn>
        )}
        {status.link?.rotation && (
          <div className="p-3 md:p-4">
            <RotationNote
              rotation={status.link.rotation}
              canManage={status.canManage}
              busy={fresh.isPending}
              error={fresh.isError ? fresh.error.message : null}
              onFresh={() => fresh.mutate()}
            />
          </div>
        )}
      </SettingsSection>
      {(status.state === "linked" || status.state === "not_hosting") && status.localAuth && (
        <SettingsSection title={t("who sees your other devices here")}>
          <div className="p-3 md:p-4">
            <RemoteAccess
              status={status}
              busy={access.isPending || claim.isPending}
              onSet={(user, remote) => access.mutate({ user, remote })}
              onClaim={() => claim.mutate()}
              error={access.isError ? access.error.message : claim.isError ? claim.error.message : null}
            />
          </div>
        </SettingsSection>
      )}
      {(status.state === "linked" ||
        status.state === "not_hosting" ||
        status.state === "enrolling" ||
        status.state === "removed" ||
        status.state === "broken") &&
        status.localAuth && (
        <SettingsSection title={t("disconnect this device")}>
          <SettingsColumn className="flex flex-col gap-2 p-3 md:p-4">
            <p className={cn("text-xs text-muted", SETTINGS_PROSE_MAX_WIDTH)}>
              {t("Stops its Droppen link and deletes its Droppen keys here. It keeps working locally exactly as before. Remove it on droppen.app too, if it is still listed there.")}
            </p>
            {!status.canManage ? (
              <p className={cn("text-xs text-muted", SETTINGS_PROSE_MAX_WIDTH)}>{t("Only {{owner}}, who signed this device in, can disconnect it.", { owner: status.owner ?? "—" })}</p>
            ) : !confirmUnlink ? (
              <div>
                <Button data-testid="droppen-unlink" onClick={() => setConfirmUnlink(true)}>
                  {t("disconnect this device")}
                </Button>
              </div>
            ) : (
              <div className="flex flex-col gap-2">
                {status.state === "linked" && (
                  <CheckboxField
                    checked={deleteCopies}
                    onCheckedChange={setDeleteCopies}
                    className="items-center text-2xs text-muted"
                    label={t("also delete its encrypted copy on droppen.app")}
                  />
                )}
                <div className="flex items-center gap-2">
                  <Button variant="primary" disabled={unlink.isPending} data-testid="droppen-unlink-confirm" onClick={() => unlink.mutate()}>
                    {unlink.isPending ? t("disconnecting…") : t("disconnect")}
                  </Button>
                  <Button onClick={() => setConfirmUnlink(false)}>{t("cancel")}</Button>
                </div>
                {unlink.isError && <SettingsNote tone="danger" className="break-words">{unlink.error.message}</SettingsNote>}
              </div>
            )}
          </SettingsColumn>
        </SettingsSection>
      )}
    </Page>
  );
}

/** Whether this page came over the network unencrypted (`http://` to an address that is not this computer's own). */
export function unencryptedOverNetwork(loc: { protocol: string; hostname: string } | null = typeof window === "undefined" ? null : window.location): boolean {
  if (!loc || loc.protocol !== "http:") return false;
  const host = loc.hostname.replace(/^\[|\]$/g, "");
  return !(host === "localhost" || host.endsWith(".localhost") || host === "::1" || /^127\./.test(host));
}

/** The short warning beside who sees the other devices, on a page that came over the network unencrypted. */
function UnencryptedNote() {
  const { t } = useTranslation();
  if (!unencryptedOverNetwork()) return null;
  return (
    <p data-testid="droppen-remote-unencrypted" data-signal="warn" className={cn("w-full font-mono text-xs text-warn-fg", SETTINGS_PROSE_MAX_WIDTH)}>
      {t("This page is open over the network without encryption (http://): others on the network can read what it shows, your other devices' sessions included.")}
    </p>
  );
}

/**
 * Which local accounts of this device see your other devices in its app
 * (S1-7, `docs/local-aggregator.md` §4.6; the user's decision of
 * 2026-10-19): the owner — the one that signed this device in — always
 * does; any other only once allowed here. A device with no owner here (it
 * joined from the command line, or its owner's account is gone) shows them
 * to nobody until one who manages it says "I added this device". Only
 * whoever manages the link sees this list and can change it; any other
 * account is told whether it sees them, and who can allow it.
 */
export function RemoteAccess({
  status,
  busy,
  onSet,
  onClaim,
  error = null,
}: {
  status: CloudStatus;
  busy: boolean;
  onSet: (user: string, remote: boolean) => void;
  onClaim?: () => void;
  error?: string | null;
}) {
  const { t } = useTranslation();
  if (!status.canManage) {
    return (
      <SettingsColumn className="flex flex-col gap-2">
        <p data-testid="droppen-remote-self" data-remote={status.seesOtherDevices ? "on" : "off"} className={cn("text-xs text-muted", SETTINGS_PROSE_MAX_WIDTH)}>
          {status.seesOtherDevices
            ? t("This local account sees your other devices here.")
            : status.owner
              ? t("This local account does not see your other devices here. {{owner}}, who signed this device in, can allow it here.", { owner: status.owner })
              : t("Nobody sees your other devices here until whoever added this device says so in these settings.")}
        </p>
        {status.seesOtherDevices && <UnencryptedNote />}
      </SettingsColumn>
    );
  }
  if (status.canClaim) {
    return (
      <SettingsColumn data-testid="droppen-remote-claim" className="flex flex-col gap-2">
        <p className={cn("text-xs text-muted", SETTINGS_PROSE_MAX_WIDTH)}>
          {t("Nobody sees your other devices here yet: this device joined Droppen without signing in here (or the local account that did is gone). If you added it, say so: then you see them here, and decide who else does.")}
        </p>
        <div>
          <Button data-testid="droppen-claim" disabled={busy} onClick={onClaim}>
            {t("I added this device")}
          </Button>
        </div>
        <UnencryptedNote />
        {error && <SettingsNote as="p" tone="danger" className="break-words">{error}</SettingsNote>}
      </SettingsColumn>
    );
  }
  const accounts = status.accounts ?? [];
  return (
    <SettingsColumn data-testid="droppen-remote-access" className="flex flex-col gap-2">
      <p className={cn("text-xs text-muted", SETTINGS_PROSE_MAX_WIDTH)}>
        {t("Your other devices' sessions show in this device's app only to these local accounts. Anyone using one of them sees what those devices copy here.")}
      </p>
      <UnencryptedNote />
      <ul className="flex flex-col border-t border-border">
        {accounts.map((account) => (
          <li key={account.user} data-remote-user={account.user} className="flex min-h-9 flex-wrap items-center gap-x-4 border-b border-border py-0.5">
            <span className="min-w-0 flex-1 truncate font-mono text-xs text-fg">{account.user}</span>
            {account.owner ? (
              <span className="font-mono text-xs text-muted">{t("signed this device in: always sees them")}</span>
            ) : (
              <Switch
                on={account.remote}
                blocked={busy}
                label={t("sees your other devices")}
                testId={`droppen-remote-${account.user}`}
                onChange={(on) => onSet(account.user, on)}
              />
            )}
          </li>
        ))}
      </ul>
      {error && <SettingsNote as="p" tone="danger" className="break-words">{error}</SettingsNote>}
    </SettingsColumn>
  );
}

/** The link needs a login to rest on; the login is the half of the tab above. */
function NoLocalAccount() {
  const { t } = useTranslation();
  return (
    <p className={cn("text-xs text-fg", SETTINGS_PROSE_MAX_WIDTH)} data-testid="droppen-no-local-account">
      {t("Create a local account for this device first, in Settings → Access. Once it is signed in to Droppen, your other devices are reachable through it, so it must not be open to anyone.")}
    </p>
  );
}

function SignedOut(props: {
  status: CloudStatus;
  done: { email: string; machine: string } | null;
  advanced: boolean;
  setAdvanced: (v: boolean) => void;
  hubInput: string;
  setHubInput: (v: string) => void;
  hubValid: boolean;
  onSignIn: () => void;
}) {
  const { t } = useTranslation();
  const { status } = props;
  return (
    <>
      <p className={cn("text-xs text-fg", SETTINGS_PROSE_MAX_WIDTH)}>
        {t("Sign in to use this device from your phone on droppen.app, and to see your other devices here too. Everything works without signing in as well.")}
      </p>
      {!status.canManage && status.owner && (
        <p className={cn("text-xs text-muted", SETTINGS_PROSE_MAX_WIDTH)}>{t("Only {{owner}} can sign this device in.", { owner: status.owner })}</p>
      )}
      <div className="flex flex-wrap items-center gap-2">
        <Button variant="primary" data-testid="droppen-sign-in" disabled={!status.canManage || !props.hubValid} onClick={props.onSignIn}>
          {t("Sign in to Droppen")}
        </Button>
        <Button
          variant="ghost"
          onClick={() => props.setAdvanced(!props.advanced)}
          className="text-muted hover:text-fg"
        >
          {props.advanced ? t("hide advanced") : t("advanced")}
        </Button>
      </div>
      {props.advanced && (
        <SettingField label={t("hub address")}>
          <Input
            value={props.hubInput}
            onChange={(e) => props.setHubInput(e.target.value)}
            placeholder={hubWebOrigin(status.hub) ?? status.hubWeb}
            spellCheck={false}
            aria-invalid={!props.hubValid || undefined}
            data-signal={!props.hubValid ? "failed" : undefined}
            className={cn("font-mono", !props.hubValid && "border-danger")}
          />
        </SettingField>
      )}
    </>
  );
}

function InProgress({
  flow,
  status,
  onReopen,
  onCancel,
  onRetry,
  onContinueInBrowser,
}: {
  flow: OpenerState;
  status: CloudStatus;
  onReopen: () => void;
  onCancel: () => void;
  onRetry: () => void;
  onContinueInBrowser?: () => void;
}) {
  const { t } = useTranslation();
  if (flow.kind === "browser") return <BrowserSignInWaiting attempt={flow.attempt} onReopen={onReopen} onCancel={onCancel} />;
  const attempt = "attempt" in flow ? flow.attempt : undefined;
  const fingerprint = attempt?.machine.fingerprint ?? status.machine.fingerprint;
  if (flow.kind === "error" || flow.kind === "expired") {
    return (
      <>
        <p data-signal="failed" className={cn("font-mono text-2xs break-words text-danger", SETTINGS_PROSE_MAX_WIDTH)} data-testid="droppen-error">
          {flow.kind === "expired"
            ? t("The sign-in ran out of time. Sign in again — if droppen.app asked this browser to wait for approval, once it is approved.")
            : linkErrorText(t, flow.message, flow.code)}
        </p>
        <div className="flex gap-2">
          <Button variant="primary" onClick={onRetry}>{t("try again")}</Button>
          <Button onClick={onCancel}>{t("cancel")}</Button>
        </div>
      </>
    );
  }
  const line =
    flow.kind === "starting"
      ? t("opening droppen.app…")
      : flow.kind === "blocked"
        ? t("The browser blocked the droppen.app window.")
        : flow.kind === "closed"
          ? t("The droppen.app window was closed.")
          : flow.kind === "finishing"
            ? t("adding this device…")
            : flow.kind === "enrolling"
              ? t("waiting for droppen.app to add this device…")
              : t("Continue in the droppen.app window.");
  return (
    <>
      <p className="flex items-center gap-2 text-xs text-fg" data-testid="droppen-progress">
        {flow.kind !== "blocked" && flow.kind !== "closed" && <Spinner />}
        {line}
      </p>
      {fingerprint && (
        <div className="flex flex-col gap-1">
          <span className="text-xs text-muted">{t("this device's fingerprint — droppen.app shows the same")}</span>
          <Fingerprint value={fingerprint} />
        </div>
      )}
      <div className="flex flex-wrap gap-2">
        {flow.kind === "blocked" ? (
          <Button variant="primary" data-testid="droppen-open-popup" onClick={onReopen}>
            {t("open droppen.app")}
          </Button>
        ) : flow.kind === "waiting" || flow.kind === "closed" ? (
          <Button data-testid="droppen-reopen" onClick={onReopen}>
            {t("open the window again")}
          </Button>
        ) : null}
        {(flow.kind === "blocked" || flow.kind === "closed") && attempt?.handoffUrl && onContinueInBrowser && (
          <Button data-testid="droppen-continue-in-browser" onClick={onContinueInBrowser}>
            {t("continue in a browser tab instead")}
          </Button>
        )}
        {flow.kind !== "finishing" && flow.kind !== "enrolling" && (
          <Button data-testid="droppen-cancel" onClick={onCancel}>{t("cancel")}</Button>
        )}
      </div>
    </>
  );
}

function hubWebDisplay(hubWeb: string): { host: string; href: string } | null {
  const origin = hubWebOrigin(hubWeb);
  if (!origin) return null;
  return { host: new URL(origin).host, href: origin };
}

function Linked({ status, onAggregator, aggregatorBusy }: { status: CloudStatus; onAggregator: (enabled: boolean) => void; aggregatorBusy: boolean }) {
  const { t } = useTranslation();
  const link = status.link;
  const hubTarget = useMemo(() => hubWebDisplay(status.hubWeb), [status.hubWeb]);
  const hubClockSkew = link?.refusalCode === "clock_skew";
  const hubSkewMs = typeof link?.clockSkewMs === "number" && Number.isFinite(link.clockSkewMs) ? link.clockSkewMs : null;
  const relaySkewMs =
    link?.connected === true && typeof link?.relayClockSkewMs === "number" && Number.isFinite(link.relayClockSkewMs)
      ? link.relayClockSkewMs
      : null;
  const connection = useMemo(() => {
    if (status.state === "enrolling") return t("waiting for another device to add this one");
    // Still in the account, but a device stopped it running AI there: no
    // streams, no channels, until one makes it run AI again.
    if (status.state === "not_hosting") return t("in the account · not running AI in it");
    if (hubClockSkew) return t("clock is out of sync · trying again");
    if (link?.refused) return t("the hub refuses this device · trying again · {{why}}", { why: link.refused });
    if (!link?.running) return t("not running");
    if (link.connected) return link.sinceMs ? t("connected · since {{when}}", { when: formatTime(new Date(link.sinceMs).toISOString()) }) : t("connected");
    const since = link.sinceMs ? formatTime(new Date(link.sinceMs).toISOString()) : "—";
    return link.error ? t("disconnected · since {{when}} · {{why}}", { when: since, why: link.error }) : t("disconnected · since {{when}}", { when: since });
  }, [hubClockSkew, link, status.state, t]);
  const hubSkewNotice = useMemo(() => {
    if (!hubClockSkew) return null;
    if (hubSkewMs === null) {
      return t("This device's clock is too far off from Droppen's servers, so its sign-in was refused. Turn on automatic date and time (NTP) in system settings; it will reconnect automatically once synced.");
    }
    const { direction, span } = formatClockSkewSpan(hubSkewMs, t);
    return direction === "ahead"
      ? t("This device's clock appears to be about {{span}} ahead of Droppen's servers, so its sign-in was refused. Turn on automatic date and time (NTP) in system settings; it will reconnect automatically once synced.", { span })
      : t("This device's clock appears to be about {{span}} behind Droppen's servers, so its sign-in was refused. Turn on automatic date and time (NTP) in system settings; it will reconnect automatically once synced.", { span });
  }, [hubClockSkew, hubSkewMs, t]);
  const relaySkewNotice = useMemo(() => {
    if (relaySkewMs === null) return null;
    const { direction, span } = formatClockSkewSpan(relaySkewMs, t);
    return direction === "ahead"
      ? t("Connected to Droppen's hub, but remote relays refused sign-in because this device's clock is about {{span}} ahead (relays allow up to 1 minute). Turn on automatic date and time (NTP) in system settings so remote connections can work.", { span })
      : t("Connected to Droppen's hub, but remote relays refused sign-in because this device's clock is about {{span}} behind (relays allow up to 1 minute). Turn on automatic date and time (NTP) in system settings so remote connections can work.", { span });
  }, [relaySkewMs, t]);
  const showPhoneHint = status.state === "linked" && hubTarget !== null && (link?.devices ?? 0) <= 1;
  const phoneHintParts = useMemo(() => {
    if (!showPhoneHint) return null;
    const parts = t("On your phone, open {{app}} and sign in with the same account.", { app: "\0" }).split("\0");
    return { before: parts[0] ?? "", after: parts[1] ?? "" };
  }, [showPhoneHint, t]);
  return (
    <>
      {showPhoneHint && phoneHintParts && hubTarget && (
        <div data-testid="droppen-next-step" className="px-3 py-3 md:px-4">
          <p className={cn("text-xs leading-[18px] text-muted", SETTINGS_PROSE_MAX_WIDTH)}>
            {phoneHintParts.before}
            <a
              href={hubTarget.href}
              target="_blank"
              rel="noopener noreferrer"
              data-testid="droppen-next-step-link"
              className="inline-block py-3.5 -my-3.5 font-mono text-fg underline underline-offset-2 hover:no-underline md:inline md:m-0 md:p-0"
            >
              {hubTarget.host}
            </a>
            {phoneHintParts.after}
          </p>
        </div>
      )}
      <SettingsTable data-testid="droppen-linked">
          <SettingsTableRow label={t("account")}>
            {status.account?.email ?? status.account?.id ?? "—"}
            {status.account && <div className="text-xs text-muted">{status.account.fingerprint}</div>}
          </SettingsTableRow>
          <SettingsTableRow label={t("this device")}>
            {status.machine.hostname} · {status.machine.id ?? "—"}
            <div className="text-xs text-muted">{status.machine.fingerprint}</div>
          </SettingsTableRow>
          <SettingsTableRow label={t("link")}>
            <span data-signal={link?.connected ? "ok" : "warn"} className={link?.connected ? "text-ok" : "text-warn-fg"} data-testid="droppen-connection">
              {connection}
            </span>
          </SettingsTableRow>
          {link?.machines != null && (
            <SettingsTableRow label={t("in the account")}>{t("devices that run AI: {{machines}} · other devices: {{devices}}", { machines: link.machines, devices: link.devices ?? 0 })}</SettingsTableRow>
          )}
          <SettingsTableRow label={t("aggregator")}>
            <AggregatorLine aggregator={status.aggregator} canManage={status.canManage} busy={aggregatorBusy} onSet={onAggregator} />
          </SettingsTableRow>
          {status.owner && <SettingsTableRow label={t("signed in by")}>{status.owner}</SettingsTableRow>}
      </SettingsTable>
      {(hubSkewNotice || relaySkewNotice || (link?.alarms.length ?? 0) > 0) && (
        <div className="flex flex-col gap-2 p-3 md:p-4">
          {hubSkewNotice && (
            <SettingsNote as="div" tone="warn" mono={false} className={cn("break-words", SETTINGS_PROSE_MAX_WIDTH)}>
              <p data-testid="droppen-hub-clock-skew">{hubSkewNotice}</p>
            </SettingsNote>
          )}
          {relaySkewNotice && (
            <SettingsNote as="div" tone="warn" mono={false} className={cn("break-words", SETTINGS_PROSE_MAX_WIDTH)}>
              <p data-testid="droppen-relay-clock-skew">{relaySkewNotice}</p>
            </SettingsNote>
          )}
          {link?.alarms.map((alarm) => (
            <SettingsNote as="p" key={alarm} tone="danger" className={cn("break-words", SETTINGS_PROSE_MAX_WIDTH)}>
              {alarm}
            </SettingsNote>
          ))}
        </div>
      )}
    </>
  );
}

/**
 * The aggregator (S1-4): whether this computer controls the account's other
 * devices with its one identity, and the content keys it holds of the
 * devices that accept its control (an admin seals them to it; it asks for
 * what it lacks). The owner turns it off (its keys here are deleted) or on.
 */
export function AggregatorLine({
  aggregator,
  canManage,
  busy,
  onSet,
}: {
  aggregator: CloudStatus["aggregator"];
  canManage: boolean;
  busy: boolean;
  onSet: (enabled: boolean) => void;
}) {
  const { t } = useTranslation();
  const hosts = aggregator.hosts ?? [];
  const held = hosts.filter((h) => h.latestEpoch == null || h.epochs.includes(h.latestEpoch));
  const missing = hosts.filter((h) => !held.includes(h)).map((h) => h.id);
  const outdated = hosts.filter((h) => h.policy === false).map((h) => h.id);
  const line = !aggregator.enabled
    ? t("off: this device does not control other devices")
    : aggregator.state !== "on"
      ? t("on · starts once this device is in the account and connected")
      : hosts.length === 0
        ? t("on · no device accepts control from this one yet: allow it on droppen.app, in My devices")
        : t("on · content keys of {{held}} of {{total}} devices that accept its control", { held: held.length, total: hosts.length });
  return (
    <div className="flex flex-col gap-1" data-testid="droppen-aggregator" data-state={aggregator.enabled ? aggregator.state : "off"}>
      <div className="flex flex-wrap items-center gap-2">
        <span className={aggregator.enabled ? "text-fg" : "text-faint"}>{line}</span>
        {canManage && (
          <Button disabled={busy} data-testid="droppen-aggregate" onClick={() => onSet(!aggregator.enabled)}>
            {aggregator.enabled ? t("turn off") : t("turn on")}
          </Button>
        )}
      </div>
      {aggregator.enabled && missing.length > 0 && (
        <span className="text-xs text-muted" data-testid="droppen-aggregator-missing">
          {aggregator.askedMs
            ? t("missing: {{ids}} · asked the account's full devices at {{when}}", { ids: missing.join(", "), when: formatTime(new Date(aggregator.askedMs).toISOString()) })
            : t("missing: {{ids}}", { ids: missing.join(", ") })}
        </span>
      )}
      {aggregator.enabled && outdated.length > 0 && (
        <SettingsNote tone="warn" mono={false}>
          {t("update Droppen on {{ids}}: until then this device cannot control them", { ids: outdated.join(", ") })}
        </SettingsNote>
      )}
      {aggregator.enabled && aggregator.error && (
        <SettingsNote tone="warn" mono={false} className="break-words">{aggregator.error}</SettingsNote>
      )}
      {aggregator.enabled && canManage && <span className="text-xs text-muted">{t("turning it off deletes the other devices' content keys here")}</span>}
    </div>
  );
}

/**
 * This device's identity key renewal, on its own Droppen settings: the code to
 * type on the device that asked (a renewal confirmed on the device, §3.7), when
 * it last renewed, that the hub refused its sign-in while it syncs (no alarm:
 * nothing is known yet), or — in red — that its identity key was replaced
 * elsewhere, with the way back: put its key aside for good and sign it in
 * again under a new identity (§3.8 「只剩退役钥时」). Worded so as not to alarm:
 * restoring this device's own backup from before a renewal ends here too.
 *
 * `idle` and `unreadable` say nothing here: nothing is known of a renewal, or
 * the link stopped over a key that does not read (its own settings say why).
 */
export function RotationNote({
  rotation,
  canManage,
  busy,
  error,
  onFresh,
  now = Date.now(),
}: {
  rotation: CloudRotation;
  canManage: boolean;
  busy: boolean;
  error: string | null;
  onFresh: () => void;
  now?: number;
}) {
  const { t } = useTranslation();
  const [confirming, setConfirming] = useState(false);
  const when = (ms: number) => formatTime(new Date(ms).toISOString());
  if (rotation.state === "staged") {
    const live = !!rotation.code && (rotation.codeExpiresMs == null || rotation.codeExpiresMs > now);
    if (!live) return null;
    return (
      <div data-testid="droppen-rotation" data-state="staged" data-signal="warn" className="flex flex-col gap-1 border border-border p-3 shadow-[inset_2px_0_0_var(--color-warn)]">
        <span className="font-mono text-2xs text-fg">{t("a device is renewing this device's identity key")}</span>
        <span data-testid="droppen-rotation-code" className="font-mono text-2xl tracking-[0.2em] text-fg select-all">
          {rotation.code}
        </span>
        <span className={cn("text-2xs text-muted", SETTINGS_PROSE_MAX_WIDTH)}>
          {rotation.codeExpiresMs != null
            ? t("Type this code on the device that asked, to confirm it is renewing this one. Valid until {{time}}.", { time: when(rotation.codeExpiresMs) })
            : t("Type this code on the device that asked, to confirm it is renewing this one.")}
        </span>
      </div>
    );
  }
  if (rotation.state === "renewed") {
    return (
      <div data-testid="droppen-rotation" data-state="renewed" className="flex flex-col gap-0.5 text-2xs text-muted">
        <span className="font-mono">{rotation.renewedMs != null ? t("identity key renewed · {{time}}", { time: when(rotation.renewedMs) }) : t("identity key renewed")}</span>
        {rotation.previousFingerprint && <span className="font-mono text-faint">{t("previous fingerprint {{fp}}", { fp: rotation.previousFingerprint })}</span>}
      </div>
    );
  }
  if (rotation.state === "refused") {
    return (
      <p data-testid="droppen-rotation" data-state="refused" className={cn("font-mono text-2xs text-muted", SETTINGS_PROSE_MAX_WIDTH)}>
        {t("the hub refused this device's sign-in · syncing the account before trying again")}
      </p>
    );
  }
  if (rotation.state !== "foreign") return null;
  return (
    <div data-testid="droppen-rotation" data-state="foreign" data-signal="failed" className="flex flex-col gap-2 rounded-md border border-border bg-bg p-3 shadow-[inset_2px_0_0_var(--color-danger)]">
      <span className="font-mono text-xs text-danger">{t("this device's identity key was replaced elsewhere")}</span>
      <span className={cn("text-2xs leading-4 text-muted", SETTINGS_PROSE_MAX_WIDTH)}>
        {t("This device's identity key was replaced elsewhere (for example, it was restored from a backup made before a renewal, or another copy of its old key renewed it). To keep using it here, add it again under a new identity.")}
      </span>
      <span className={cn("text-2xs leading-4 text-muted", SETTINGS_PROSE_MAX_WIDTH)}>
        {t("Its key here is put aside for good, a new one is made, and you sign it in with a new registration code. Remove its old entry on droppen.app too.")}
      </span>
      {canManage &&
        (confirming ? (
          <div className="flex flex-wrap items-center gap-2">
            <Button variant="primary" data-testid="droppen-fresh-confirm" disabled={busy} onClick={onFresh}>
              {busy ? t("making a new identity…") : t("add this device again with a new identity")}
            </Button>
            <Button disabled={busy} onClick={() => setConfirming(false)}>{t("cancel")}</Button>
          </div>
        ) : (
          <div>
            <Button data-testid="droppen-fresh" onClick={() => setConfirming(true)}>
              {t("add this device again with a new identity")}
            </Button>
          </div>
        ))}
      {error && <SettingsNote as="p" tone="danger" className="break-words">{error}</SettingsNote>}
    </div>
  );
}

function Removed({ onRejoin, canManage }: { onRejoin: () => void; canManage: boolean }) {
  const { t } = useTranslation();
  return (
    <>
      <p className={cn("text-xs text-fg", SETTINGS_PROSE_MAX_WIDTH)} data-testid="droppen-removed">
        {t("This device was removed from the account on droppen.app. It keeps working locally.")}
      </p>
      <div>
        <Button variant="primary" disabled={!canManage} onClick={onRejoin}>{t("join again")}</Button>
      </div>
    </>
  );
}
