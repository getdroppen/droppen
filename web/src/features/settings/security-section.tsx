import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { SignOutIcon, TrashIcon } from "@phosphor-icons/react";
import { Fragment, useState } from "react";
import { useTranslation } from "react-i18next";
import type { ApiClient } from "@/api/client";
import { ApiError } from "@/api/errors";
import type { components } from "@/api/schema";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { List, ListRow, ListState } from "@/components/ui/list";
import { Spinner } from "@/components/ui/spinner";
import { FirstAccountForm, OWNER_EXPLANATION } from "@/features/auth/setup-view";
import { authIsOff, isLocalOwner, LOGIN_PATH, logout } from "@/lib/auth";
import { formatRelative, formatTime, formatUntil } from "@/lib/format";
import { droppenCommand } from "@/lib/droppen-command";
import { cn } from "@/lib/cn";
import { disablePushOnSignOut } from "@/lib/push";
import { SettingsPage } from "@/features/settings/settings-page";
import {
  SETTINGS_COLUMN_MAX_WIDTH,
  SETTINGS_GROUP_BOX_CLASS,
  SETTINGS_PROSE_MAX_WIDTH,
  SettingField,
  SettingsColumn,
  SettingsHeading,
  SettingsHint,
  SettingsNote,
  SettingsSection,
} from "@/features/settings/layout";
import { useApi, useMachine } from "@/lib/machines/context";
import type { MachineKey } from "@/lib/machines/key";
import { mq } from "@/lib/machines/query";

type AuthSession = components["schemas"]["AuthSession"];

const authSessionsKey = (machine: MachineKey) => mq(machine, "auth-sessions");

/**
 * This tab's `GET /api/auth/status`: the answer, or the failure as an error —
 * never nothing, which the tab would have to guess about.
 */
export async function askAuthStatus(api: ApiClient) {
  const res = await api.GET("/api/auth/status");
  if (!res.data) throw new ApiError(res.error);
  return res.data;
}

/** The desktop app's own account (`desktop/core/src/accounts.rs`, `APP_ACCOUNT`). */
const DESKTOP_APP_ACCOUNT = "droppen-app";

/**
 * Whether `user` is somebody's own account on this server: not the desktop
 * app's, not this device's owner by a local-open session, not a device
 * reached through Droppen.
 */
function isPersonsAccount(user: string | null | undefined): boolean {
  return !!user && user !== DESKTOP_APP_ACCOUNT && !isLocalOwner(user) && !user.startsWith("cloud:");
}

/** Whichever sentence the server wrote, or the code it sent, for a user to read. */
function refusal(error: unknown, wrongPassword: string): string {
  if (error instanceof ApiError) {
    return error.code === "invalid credentials" ? wrongPassword : (error.hint ?? error.code);
  }
  return error instanceof Error ? error.message : String(error);
}

/** Who this browser is signed in as, and the way out. */
function AccountSection({ user }: { user: string }) {
  const { t } = useTranslation();
  const [busy, setBusy] = useState(false);

  const signOut = async () => {
    setBusy(true);
    // While the token still works: this browser's notifications stop with the sign-in (the device's row, then the subscription).
    await disablePushOnSignOut();
    await logout();
    // A document load, not a router navigation: it is the one way to be sure
    // nothing carries on running with the token that was just revoked.
    location.replace(LOGIN_PATH);
  };

  return (
    <SettingsSection title={t("signed in")}>
      <SettingsColumn className="flex items-center justify-between gap-4 px-3 py-3 md:px-4">
        <div className="min-w-0">
          <div className="font-mono text-xs">{user}</div>
          <div className="text-xs text-muted">{t("this browser's account")}</div>
        </div>
        <Button disabled={busy} onClick={() => void signOut()}>
          <SignOutIcon className="size-3" />
          {t("sign out")}
        </Button>
      </SettingsColumn>
    </SettingsSection>
  );
}

/** Change the password, which also evicts every other device. */
function PasswordSection() {
  const machine = useMachine();
  const api = useApi();
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [confirm, setConfirm] = useState("");

  const change = useMutation({
    mutationFn: async () => {
      const res = await api.POST("/api/auth/password", {
        body: { currentPassword: current, newPassword: next },
      });
      if (!res.data) throw new ApiError(res.error);
      return res.data;
    },
    onSuccess: () => {
      setCurrent("");
      setNext("");
      setConfirm("");
      // The server revoked every other session; the list on this page is stale.
      void queryClient.invalidateQueries({ queryKey: authSessionsKey(machine) });
    },
  });

  const mismatch = confirm !== "" && next !== confirm;
  const ready = current !== "" && next !== "" && next === confirm && !change.isPending;

  return (
    <SettingsSection title={t("password")}>
      <SettingsColumn className="flex flex-col gap-2 p-3 md:p-4">
        <SettingField label={t("current password")}>
          <Input
            type="password"
            autoComplete="current-password"
            value={current}
            onChange={(e) => setCurrent(e.target.value)}
          />
        </SettingField>
        <SettingField label={t("new password")}>
          <Input
            type="password"
            autoComplete="new-password"
            value={next}
            onChange={(e) => setNext(e.target.value)}
          />
        </SettingField>
        <SettingField label={t("confirm new password")}>
          <Input
            type="password"
            autoComplete="new-password"
            value={confirm}
            onChange={(e) => setConfirm(e.target.value)}
            aria-invalid={mismatch || undefined}
            data-signal={mismatch ? "failed" : undefined}
            className={cn(mismatch && "border-danger")}
          />
        </SettingField>
        <div className="flex items-center gap-2">
          <Button variant="primary" disabled={!ready} onClick={() => change.mutate()}>
            {change.isPending ? t("saving…") : t("change password")}
          </Button>
          {change.isSuccess && <SettingsNote tone="ok">{t("password changed")}</SettingsNote>}
        </div>
        {mismatch && <SettingsNote tone="warn">{t("the two do not match")}</SettingsNote>}
        {change.isError && (
          <SettingsNote tone="danger" className="break-words">
            {refusal(change.error, t("that is not the current password"))}
          </SettingsNote>
        )}
        <SettingsHint>{t("Changing it signs out every other device, but not this one.")}</SettingsHint>
      </SettingsColumn>
    </SettingsSection>
  );
}

/** One live login: what it is, when it was last used, and a way to end it. */
function SessionRow({ session, onRevoke, busy }: { session: AuthSession; onRevoke: () => void; busy: boolean }) {
  const { t } = useTranslation();
  const deviceLabel = session.label ?? t("unknown device");
  const actionLabel = session.current ? t("sign this device out") : t("revoke this session");
  return (
    <ListRow
      data-auth-session={session.id}
      title={
        <span className="inline-flex min-w-0 max-w-full items-center gap-1.5">
          <span className="truncate" title={session.label ?? ""}>
            {deviceLabel}
          </span>
          {session.current && (
            <Badge variant="outline" className="shrink-0">
              {t("this device")}
            </Badge>
          )}
        </span>
      }
      secondary={t("since {{when}}", { when: formatTime(session.createdAt) })}
      status={
        <span data-session-seen="" className="font-mono text-2xs text-muted">
          {t("seen {{ago}} ago", { ago: formatRelative(session.lastSeenAt) })}
        </span>
      }
      meta={t("expires in {{left}}", { left: formatUntil(session.expiresAt) })}
      actions={
        <Button
          variant="ghost"
          size="sm"
          disabled={busy}
          title={actionLabel}
          aria-label={`${actionLabel}: ${deviceLabel}`}
          onClick={onRevoke}
          data-signal="failed"
          className="size-7 p-0 text-muted hover:text-danger pointer-coarse:size-9"
        >
          <TrashIcon aria-hidden="true" className="size-3.5" />
        </Button>
      }
    />
  );
}

/** Every device holding a live token for this account. */
function SessionsSection() {
  const machine = useMachine();
  const api = useApi();
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const { data, isPending } = useQuery({
    queryKey: authSessionsKey(machine),
    queryFn: async () => (await api.GET("/api/auth/sessions")).data?.sessions ?? [],
  });

  const revoke = useMutation({
    mutationFn: async (ids: string[]) => {
      for (const id of ids) {
        await api.DELETE("/api/auth/sessions/{id}", { params: { path: { id } } });
      }
      return ids;
    },
    onSuccess: () => void queryClient.invalidateQueries({ queryKey: authSessionsKey(machine) }),
  });

  const others = (data ?? []).filter((s) => !s.current);

  const revokeOne = (session: AuthSession) => {
    revoke.mutate([session.id]);
    // Revoking the session this page is using kills the token it is holding;
    // there is nowhere to stay.
    if (session.current) location.replace(LOGIN_PATH);
  };

  return (
    <section className="@container/security flex flex-col">
      <div className="mb-2 flex items-center justify-between gap-4 px-0.5">
        <SettingsHeading className="mb-0 px-0">{t("signed-in devices")}</SettingsHeading>
        {others.length > 0 && (
          <Button disabled={revoke.isPending} onClick={() => revoke.mutate(others.map((s) => s.id))}>
            {t("sign out everywhere else")}
          </Button>
        )}
      </div>
      <div data-settings-group-box="" className={SETTINGS_GROUP_BOX_CLASS}>
        <List
          data-sessions-list=""
          label={t("signed-in devices")}
          density="compact"
          state={
            isPending ? (
              <ListState kind="loading">{t("loading…")}</ListState>
            ) : data && data.length === 0 ? (
              <ListState kind="empty">{t("no other logins")}</ListState>
            ) : null
          }
        >
          {data?.map((session) => (
            <SessionRow
              key={session.id}
              session={session}
              busy={revoke.isPending}
              onRevoke={() => revokeOne(session)}
            />
          ))}
        </List>
      </div>
      {revoke.isError && (
        <SettingsNote as="p" tone="danger" className="mt-2">
          {refusal(revoke.error, "")}
        </SettingsNote>
      )}
    </section>
  );
}

/**
 * This device's login: who you are, your password, and every device holding a
 * token for the account. The access tab (`access-section.tsx`) shows it above
 * the Droppen link, which is why `embedded` skips the page frame there; the
 * standalone default keeps it a page of its own for the tests and any caller
 * that has no frame around it.
 *
 * With authentication switched off (`auth.enabled = false`) there is nothing
 * here to configure, so the tab says why instead of drawing controls that
 * would have nothing to act on. A page opened signed in from the device itself
 * while it has no account (this device's owner) is offered the first account,
 * without the setup code — under the desktop app too, where "Open in Browser"
 * opens such a page. The desktop app's own window's login is the app's; a
 * person's own account on its server is an ordinary one.
 * A status the server did not give is said to be missing, never read as
 * authentication switched off.
 */
export function SecuritySection({ embedded = false }: { embedded?: boolean } = {}) {
  const machine = useMachine();
  const api = useApi();
  const { t } = useTranslation();
  // Inside the access tab the sheet is the caller's; a second one would nest
  // scroll areas that each carry their own frame and registration marks.
  const Page = embedded ? Fragment : SettingsPage;
  // Asked fresh rather than read from the module cache in `lib/auth`: this is
  // the page where the answer can change while it is open.
  const {
    data: status,
    isPending,
    error,
  } = useQuery({
    queryKey: mq(machine, "auth-status"),
    queryFn: () => askAuthStatus(api),
  });

  if (isPending) {
    return (
      <div className="p-3">
        <Spinner />
      </div>
    );
  }

  const command = "mt-1.5 rounded border border-border bg-raised px-2 py-1.5 font-mono text-2xs text-fg";

  if (!status) {
    return (
      <SettingsSection title={t("login")} data-testid="security-status-failed">
        <div className="p-3 md:p-4">
          <SettingsNote as="p" tone="danger" className={SETTINGS_COLUMN_MAX_WIDTH}>
            {t("Could not ask this device's server about its login.")} {error ? refusal(error, "") : null}
          </SettingsNote>
        </div>
      </SettingsSection>
    );
  }

  if (authIsOff(status)) {
    return (
      <SettingsSection title={t("login")} data-testid="security-auth-off">
        <SettingsColumn className="p-3 text-xs text-muted md:p-4">
          <div className="mb-1 text-xs text-fg">{t("switched off")}</div>
          <p className={SETTINGS_PROSE_MAX_WIDTH}>
            {t(
              "Local login is switched off on this device (auth.enabled = false), so its page answers anyone who can reach it. To require a login, remove this setting from the server's configuration and restart the server:",
            )}
          </p>
          <pre className={command}>APP_AUTH__ENABLED=false</pre>
          <div className="mt-2">{t("Then make its first account on this device:")}</div>
          <pre className={command}>{`${droppenCommand(status)} user add <name>`}</pre>
        </SettingsColumn>
      </SettingsSection>
    );
  }

  // This device's owner, by a page opened signed in from the device itself:
  // no account yet, so nothing to sign out of or change — only the first one
  // to make, which needs no code from them. Under the desktop app too: its
  // "Open in Browser" opens exactly such a page, and the app's own account
  // is not one a person signs in with.
  if (isLocalOwner(status.user)) {
    return (
      <SettingsSection title={t("login")} data-testid="security-local-owner">
        <SettingsColumn className="p-3 text-xs text-muted md:p-4">
          <div className="mb-1 text-xs text-fg">{t("no account yet")}</div>
          <p className={cn("mb-3", SETTINGS_PROSE_MAX_WIDTH)}>{t(OWNER_EXPLANATION)}</p>
          <FirstAccountForm withCode={false} size="settings" />
        </SettingsColumn>
      </SettingsSection>
    );
  }

  // Under the Droppen desktop app the window's login is the app's: it made the
  // password nobody knows and signs in again by itself, so changing the
  // password or signing out would only lead nowhere — and its account is the
  // app's own, so "no account yet" is not for this page to say either. A
  // person's own account on the app's server (made on a page "Open in
  // Browser" opened) is an ordinary one, and gets the ordinary view.
  if (status.desktopApp && !isPersonsAccount(status.user)) {
    return (
      <Page>
        <SettingsSection title={t("signed in")} data-testid="security-desktop-app">
          <div className="p-3 md:p-4">
            <SettingsHint>{t("The Droppen app signs in for you on this device.")}</SettingsHint>
          </div>
        </SettingsSection>
        <SessionsSection />
      </Page>
    );
  }

  return (
    <Page>
      {status.user && <AccountSection user={status.user} />}
      <PasswordSection />
      <SessionsSection />
    </Page>
  );
}
