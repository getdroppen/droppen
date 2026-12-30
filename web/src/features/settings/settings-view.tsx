import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useSearch } from "@tanstack/react-router";
import { MachineLink, useMachineNavigate } from "@/app/machine-route";
import { CaretRightIcon } from "@phosphor-icons/react";
import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { useMediaQuery } from "usehooks-ts";
import type { components } from "@/api/schema";
import { useFeedSessions, useFeedSettings } from "@/app/global-feed";
import { Input } from "@/components/ui/input";
import { Button } from "@/components/ui/button";
import { SelectField } from "@/components/ui/select";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { Tabs, TabsList, TabsTab } from "@/components/ui/tabs";
import { BreakablePath } from "@/components/breakable-path";
import { Content, Panel, PanelHeader } from "@/components/panel";
import { AccessSection } from "@/features/settings/access-section";
import { SettingsUpdatesRow } from "@/features/updates/updates-row";
import { showsForm } from "@/features/schedule/editor/schedule-address";
import { ScheduleSection } from "@/features/settings/schedule-section";
import { SECTION_LABEL, sectionsFor, settingsSection, type SectionId } from "@/features/settings/sections";
import {
  SETTINGS_PROSE_MAX_WIDTH,
  SettingField,
  SettingRow,
  SettingsColumn,
  SettingsHint,
  SettingsNote,
  SettingsSection,
  SettingsTable,
  SettingsTableRow,
} from "@/features/settings/layout";
import { IS_MAC } from "@/features/sessions/new-session-open";
import { SetupSection } from "@/features/setup/settings-section";
import { AgentsSection } from "@/features/settings/agents/agents-section";
import { DesktopAppSection } from "@/features/settings/desktop-app-section";
import { McpServersSection } from "@/features/settings/mcp/mcp-servers-section";
import { VoiceSection } from "@/features/settings/voice/voice-section";
import { cn } from "@/lib/cn";
import { isDesktopWindow } from "@/lib/desktop-app";
import { isCloud } from "@/lib/hub/config";
import { formatTime } from "@/lib/format";
import {
  installPromptAvailable,
  installState,
  isIos,
  isStandalone,
  promptInstall,
  subscribeInstall,
} from "@/lib/install";
import { disablePush, enablePush, pushState, type PushState } from "@/lib/push";
import { SettingsPage } from "@/features/settings/settings-page";
import { PluginsSection } from "@/plugins/plugins-section";
import { DevicePicker } from "@/features/machines/device-picker";
import { useApi, useHomeMachine, useMachine, useOpenMachines } from "@/lib/machines/context";
import { usePrefs as usePrefsQuery } from "@/lib/machines/queries";
import { mq } from "@/lib/machines/query";
import { useWidthChange } from "@/lib/use-width-change";

type Prefs = components["schemas"]["Prefs"];

/** A boolean setting: the one square switch (`components/ui/switch`), in the settings page's sans label voice. */
function SettingSwitch({
  on,
  label,
  disabled,
  onChange,
}: {
  on: boolean;
  label: string;
  disabled?: boolean;
  onChange: (on: boolean) => void;
}) {
  return <Switch on={on} blocked={disabled} label={label} onChange={onChange} className="font-sans-text text-xs font-medium" />;
}

/**
 * This device's `/api/prefs`, and the save that PUTs the whole object back
 * (the route replaces it). Every section that shows a pref reads this one
 * query, so a save in one is seen by the others.
 */
function usePrefs() {
  const api = useApi();
  const machine = useMachine();
  const queryClient = useQueryClient();
  const { data: prefs } = usePrefsQuery({ staleTime: 0 });
  const save = useMutation({
    mutationFn: async (next: Prefs) => {
      const res = await api.PUT("/api/prefs", { body: next });
      return res.data;
    },
    onSuccess: (data) => {
      if (data) queryClient.setQueryData(mq(machine, "prefs"), data);
    },
  });
  return { prefs, save };
}

/** A pref this browser has not loaded yet; the row keeps its height. */
function LoadingValue() {
  return (
    <SettingsNote tone="muted" className="text-xs">
      …
    </SettingsNote>
  );
}

/** Exported for the render tests (`test/cross-device-render.test.tsx`). */
export function PreferencesSection() {
  const machine = useMachine();
  // Font size and language are applied from the main device's prefs only.
  const home = useHomeMachine();
  const onMain = machine === home;
  const { t } = useTranslation();
  const { prefs, save } = usePrefs();

  return (
    <SettingsSection title={t("preferences")}>
      <SettingRow label={t("session list grouping")} hint={t("group sessions by project directory")}>
        {prefs ? (
          <Tabs
            className="w-full"
            value={prefs.sessionGrouping}
            onValueChange={(v) => save.mutate({ ...prefs, sessionGrouping: v as Prefs["sessionGrouping"] })}
          >
            <TabsList className="w-full">
              <TabsTab value="flat">{t("flat")}</TabsTab>
              <TabsTab value="directory">{t("directory")}</TabsTab>
            </TabsList>
          </Tabs>
        ) : (
          <LoadingValue />
        )}
      </SettingRow>
      <SettingRow className="mt-3" label={t("subagent tree")} hint={t("list the subagents a session delegated to under it")}>
        {prefs ? (
          // Opt-in: the server only looks for subagents once this is on.
          <SettingSwitch
            on={prefs.subagentTree === "on"}
            disabled={save.isPending}
            label={prefs.subagentTree === "on" ? t("enabled") : t("disabled")}
            onChange={(on) => save.mutate({ ...prefs, subagentTree: on ? "on" : "off" })}
          />
        ) : (
          <LoadingValue />
        )}
      </SettingRow>
      <SettingRow className="mt-3" label={t("message display")} hint={t("chat bubbles or a flat list")}>
        {prefs ? (
          <Tabs
            className="w-full"
            value={prefs.transcriptStyle}
            onValueChange={(v) => save.mutate({ ...prefs, transcriptStyle: v as Prefs["transcriptStyle"] })}
          >
            <TabsList className="w-full">
              <TabsTab value="flat">{t("flat")}</TabsTab>
              <TabsTab value="bubble">{t("bubbles")}</TabsTab>
            </TabsList>
          </Tabs>
        ) : (
          <LoadingValue />
        )}
      </SettingRow>
      {onMain ? (
        <>
          <SettingRow className="mt-3" label={t("font size")} hint={t("scales the whole UI, synced across devices")}>
            {prefs ? (
              // Four sizes: a select, not a segmented control.
              <SelectField
                aria-label={t("font size")}
                value={prefs.fontSize}
                options={[
                  { value: "small", label: "sm" },
                  { value: "default", label: "md" },
                  { value: "large", label: "lg" },
                  { value: "xlarge", label: "xl" },
                ]}
                onValueChange={(v) => save.mutate({ ...prefs, fontSize: v as Prefs["fontSize"] })}
              />
            ) : (
              <LoadingValue />
            )}
          </SettingRow>
          <SettingRow className="mt-3" label={t("language")} hint={t("auto follows the browser language")}>
            {prefs ? (
              // Five languages: a select. An 11px segmented strip could not
              // hold 简体 / 繁體 / 日本語 without shrinking the text.
              <SelectField
                aria-label={t("language")}
                value={prefs.language}
                options={[
                  { value: "auto", label: t("auto") },
                  { value: "en", label: "EN" },
                  { value: "zh-CN", label: "简体" },
                  { value: "zh-TW", label: "繁體" },
                  { value: "ja", label: "日本語" },
                ]}
                onValueChange={(v) => save.mutate({ ...prefs, language: v as Prefs["language"] })}
              />
            ) : (
              <LoadingValue />
            )}
          </SettingRow>
        </>
      ) : (
        // The page's font size and language are the main device's prefs
        // (`PrefsSync`): set here they would be saved on this device and
        // never applied.
        <div data-appearance-on-main="">
          <SettingRow
            className="mt-3"
            hint={t("Font size and language follow the main device: change them in its settings.")}
          >
            <MachineLink
              machine={home}
              to="/settings"
              className="shrink-0 text-ui font-medium text-fg underline underline-offset-2 hover:text-muted"
            >
              {t("main device settings")}
            </MachineLink>
          </SettingRow>
        </div>
      )}
      <SettingRow className="mt-3" label={t("composer send shortcut")} hint={
        prefs?.composerSend === "modifier"
          ? t("⌘/Ctrl+Enter sends · Enter inserts a newline")
          : t("Enter sends · Shift+Enter inserts a newline")
      }>
        {prefs ? (
          <Tabs
            className="w-full"
            value={prefs.composerSend}
            onValueChange={(v) => save.mutate({ ...prefs, composerSend: v as Prefs["composerSend"] })}
          >
            <TabsList className="w-full">
              <TabsTab value="enter">{t("enter")}</TabsTab>
              {/* The keyboard is this browser's: ⌘ on a Mac, Ctrl elsewhere (the Linux app's window included). */}
              <TabsTab value="modifier">{IS_MAC ? "⌘+enter" : "ctrl+enter"}</TabsTab>
            </TabsList>
          </Tabs>
        ) : (
          <LoadingValue />
        )}
      </SettingRow>
      <SettingRow className="mt-3" label={t("delete archived data after")} hint={t("archived sessions and their transcripts · checked hourly")}>
        {prefs ? (
          <SelectField
            aria-label={t("delete archived data after")}
            value={prefs.archivedRetention ?? "never"}
            options={[
              { value: "never", label: t("never") },
              { value: "1d", label: t("1 day") },
              { value: "3d", label: t("3 days") },
              { value: "5d", label: t("5 days") },
              { value: "7d", label: t("7 days") },
              { value: "30d", label: t("30 days") },
            ]}
            onValueChange={(v) => save.mutate({ ...prefs, archivedRetention: v as Prefs["archivedRetention"] })}
          />
        ) : (
          <LoadingValue />
        )}
      </SettingRow>
      <SettingRow
        className="mt-3"
        label={t("idle agent exit")}
        hint={
          prefs?.idleExitOverrideMs !== undefined
            ? t("overridden by DROPPEN_RESIDENT_IDLE_MS={{value}}", {
                value:
                  prefs.idleExitOverrideMs === 0
                    ? t("keep running")
                    : prefs.idleExitOverrideMs % 1000 === 0
                      ? t("{{n}} seconds", { n: prefs.idleExitOverrideMs / 1000 })
                      : `${prefs.idleExitOverrideMs}ms`,
              })
            : t("stop idle agent processes after a turn · resumes on next message")
        }
      >
        {prefs ? (() => {
          const envOverrideMs = prefs.idleExitOverrideMs;
          const overridden = envOverrideMs !== undefined;
          const idleSeconds = prefs.idleExitSeconds ?? 60;
          const presets = [
            { value: "0", label: t("keep running") },
            { value: "30", label: t("30 seconds") },
            { value: "60", label: t("60 seconds") },
            { value: "300", label: t("5 minutes") },
            { value: "900", label: t("15 minutes") },
            { value: "1800", label: t("30 minutes") },
          ];
          const valueStr = overridden
            ? `env:${envOverrideMs}`
            : String(idleSeconds);
          const envLabel =
            envOverrideMs === 0
              ? t("keep running")
              : envOverrideMs !== undefined && envOverrideMs % 1000 === 0
                ? t("{{n}} seconds", { n: envOverrideMs / 1000 })
                : `${envOverrideMs}ms`;
          const options = overridden
            ? [{ value: valueStr, label: envLabel }, ...presets]
            : presets.some((o) => o.value === valueStr)
              ? presets
              : [...presets, { value: valueStr, label: t("{{n}} seconds", { n: idleSeconds }) }];
          return (
            <SelectField
              aria-label={t("idle agent exit")}
              value={valueStr}
              disabled={overridden || save.isPending}
              options={options}
              onValueChange={(v) => save.mutate({ ...prefs, idleExitSeconds: Number(v) })}
            />
          );
        })() : (
          <LoadingValue />
        )}
      </SettingRow>
      <SettingRow
        className="mt-3"
        label={t("keep pinned sessions warm")}
        hint={t("skip automatic idle exit for pinned sessions")}
      >
        {prefs ? (
          <SettingSwitch
            on={prefs.keepPinnedAlive === "on"}
            disabled={
              save.isPending ||
              (prefs.idleExitOverrideMs !== undefined
                ? prefs.idleExitOverrideMs === 0
                : (prefs.idleExitSeconds ?? 60) === 0)
            }
            label={prefs.keepPinnedAlive === "on" ? t("enabled") : t("disabled")}
            onChange={(on) => save.mutate({ ...prefs, keepPinnedAlive: on ? "on" : "off" })}
          />
        ) : (
          <LoadingValue />
        )}
      </SettingRow>
    </SettingsSection>
  );
}

/**
 * How what an agent writes is drawn, one row per feature a reader may want
 * off: kept apart from the preferences above, which are about the app rather
 * than about a message's content. Each row is a server pref, like those.
 *
 * Exported for the render tests (`test/cross-device-render.test.tsx`).
 */
export function MessageRenderingSection() {
  const { t } = useTranslation();
  const { prefs, save } = usePrefs();
  const rows = [
    {
      key: "math" as const,
      label: t("LaTeX math"),
      hint: t("$…$ and $$…$$ in messages · code stays as written"),
      value: prefs?.math,
    },
    {
      key: "diagrams" as const,
      label: t("Mermaid diagrams"),
      hint: t("```mermaid blocks in messages · other code stays as written"),
      value: prefs?.diagrams,
    },
  ];
  return (
    <SettingsSection title={t("message rendering")}>
      {rows.map((row, i) => (
        <SettingRow
          key={row.key}
          className={i > 0 ? "mt-3" : undefined}
          label={row.label}
          hint={row.hint}
        >
          {prefs ? (
            <Tabs
              className="w-full"
              // A server from before the pref sends none, and typesets.
              value={row.value ?? "rendered"}
              onValueChange={(v) => save.mutate({ ...prefs, [row.key]: v as Prefs["math"] })}
            >
              <TabsList className="w-full">
                <TabsTab value="rendered">{t("rendered")}</TabsTab>
                <TabsTab value="source">{t("source")}</TabsTab>
              </TabsList>
            </Tabs>
          ) : (
            <LoadingValue />
          )}
        </SettingRow>
      ))}
    </SettingsSection>
  );
}

export type PushUnsupportedKind = "ios-tab" | "generic";

/**
 * Which explanation to show under Push notifications when Web Push is
 * unavailable. iOS only exposes `PushManager` to an app opened from the home
 * screen on a secure context, so a regular iPhone/iPad tab on https (or
 * localhost) gets the home-screen recipe; an insecure page (such as LAN or
 * Tailscale http) or any other unsupported browser gets the generic note.
 */
export function pushUnsupportedKind(
  state: PushState | "loading",
  env: { ios: boolean; standalone: boolean; secure: boolean },
): PushUnsupportedKind | null {
  if (state !== "unsupported") return null;
  return env.ios && !env.standalone && env.secure ? "ios-tab" : "generic";
}

/**
 * Web Push opt-in. The subscription belongs to this browser, not the account,
 * so the switch only ever speaks for the device it is being tapped on.
 *
 * Exported for the render tests (`test/notifications-push-wording.test.tsx`).
 */
export function NotificationsSection() {
  const machine = useMachine();
  const { t } = useTranslation();
  const [state, setState] = useState<PushState | "loading">("loading");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    let alive = true;
    void pushState().then((s) => {
      if (alive) setState(s);
    });
    return () => {
      alive = false;
    };
  }, []);

  const toggle = async () => {
    setBusy(true);
    setError("");
    try {
      if (state === "on") await disablePush(machine);
      else await enablePush(machine);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
      setState(await pushState());
    }
  };

  const unsupportedKind = pushUnsupportedKind(state, {
    ios: isIos(),
    standalone: isStandalone(),
    secure: Boolean(window.isSecureContext),
  });

  return (
    <SettingsSection title={t("notifications")}>
      <SettingRow
        label={t("push notifications")}
        hint={t("Ping this browser when a session finishes a turn or asks for input.")}
        labelExtra={
          <>
            {state === "denied" && (
              <SettingsNote tone="warn" mono={false} className={cn("mt-0.5 block", SETTINGS_PROSE_MAX_WIDTH)}>
                {t("Blocked for this site — re-allow notifications in the browser's site settings.")}
              </SettingsNote>
            )}
            {unsupportedKind === "ios-tab" && (
              <SettingsNote tone="muted" mono={false} className={cn("mt-0.5 block", SETTINGS_PROSE_MAX_WIDTH)}>
                {t(
                  "On an iPhone or iPad, notifications need Droppen on your home screen. Tap Share, then “Add to Home Screen”. Open Droppen from there (you may have to sign in again), then turn on push notifications in Settings.",
                )}
              </SettingsNote>
            )}
            {unsupportedKind === "generic" && (
              <SettingsNote tone="muted" mono={false} className={cn("mt-0.5 block", SETTINGS_PROSE_MAX_WIDTH)}>
                {t(
                  "Not available here. Notifications need a browser that supports web push, on an https page or on localhost.",
                )}
              </SettingsNote>
            )}
            {error !== "" && (
              <SettingsNote tone="danger" className="mt-0.5 block">
                {error}
              </SettingsNote>
            )}
          </>
        }
      >
        {state === "loading" ? (
          <LoadingValue />
        ) : state === "on" || state === "off" ? (
          // A boolean, so a square switch, not a 24px button with a verb.
          <SettingSwitch
            on={state === "on"}
            disabled={busy}
            label={state === "on" ? t("enabled") : t("disabled")}
            onChange={() => void toggle()}
          />
        ) : (
          <SettingsNote tone="muted" className="shrink-0 text-xs">
            {t("unavailable")}
          </SettingsNote>
        )}
      </SettingRow>
      <PhoneNotificationsDisclosure />
    </SettingsSection>
  );
}

/**
 * Bark: the channel a *session* reaches for when it decides something is worth
 * interrupting you for. Folded under NotificationsSection so General stays
 * scannable while keeping this server-scoped channel right beside Web Push.
 *
 * The device key is write-only from here. The server answers with a mask
 * (`https://api.day.app/••••Wc31`), so a page that has been left open, or
 * anything that scrapes it, cannot send to the user's phone.
 */
function PhoneNotificationsDisclosure() {
  const api = useApi();
  const machine = useMachine();
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const { data: config } = useQuery({
    queryKey: mq(machine, "notify-config"),
    queryFn: async () => (await api.GET("/api/notify/config")).data,
  });
  const [endpoint, setEndpoint] = useState("");
  const [baseUrl, setBaseUrl] = useState<string | null>(null);
  const [sent, setSent] = useState(false);

  const save = useMutation({
    mutationFn: async (patch: components["schemas"]["NotifyConfigUpdate"]) => {
      const res = await api.PUT("/api/notify/config", { body: patch });
      if (res.error) throw new Error(res.error.error);
      return res.data;
    },
    onSuccess: (data) => {
      if (data) queryClient.setQueryData(mq(machine, "notify-config"), data);
      setEndpoint("");
      setBaseUrl(null);
    },
  });

  const test = useMutation({
    mutationFn: async () => {
      const res = await api.POST("/api/notify/test", {});
      if (res.error) throw new Error(res.error.error);
    },
    onSuccess: () => setSent(true),
  });

  const dirty = endpoint.trim() !== "" || baseUrl !== null;
  const armed = config?.hasEndpoint ?? false;

  return (
    <details data-testid="bark-notifications" className="group px-3 py-3 md:px-4">
      <summary className="flex cursor-pointer list-none items-center gap-1.5 text-xs font-medium text-fg select-none [&::-webkit-details-marker]:hidden">
        <CaretRightIcon className="size-3 shrink-0 text-muted transition-transform group-open:rotate-90" />
        <span>{t("phone notifications")}</span>
        <span className="ml-auto font-mono text-2xs font-normal text-muted">
          {armed ? (config?.enabled ? t("enabled") : t("disabled")) : "Bark"}
        </span>
      </summary>
      <SettingsColumn className="mt-2.5 flex flex-col gap-2">
        <SettingsHint>
          {t(
            "Lets a session interrupt you on purpose — when it is blocked on a decision, has found something you would want to stop for, or has finished. Delivered by Bark on iOS; the device key stays on the server and is never given to the agent.",
          )}
        </SettingsHint>
        <SettingField
          label={t("bark device key or endpoint")}
          hint={armed ? t("· saved (enter a new one to replace)") : undefined}
        >
          <Input
            type="password"
            value={endpoint}
            onChange={(e) => setEndpoint(e.target.value)}
            placeholder={config?.endpointMask || "https://api.day.app/…"}
            className="font-mono"
          />
        </SettingField>
        <SettingField label={t("address your phone opens")}>
          <Input
            value={baseUrl ?? config?.baseUrl ?? ""}
            onChange={(e) => setBaseUrl(e.target.value)}
            placeholder={window.location.origin}
            className="font-mono"
          />
        </SettingField>
        <SettingsHint>{t("Tapping a notification opens the session it came from. Leave it empty for no link.")}</SettingsHint>
        <div className="flex flex-wrap items-center gap-2">
          <Button
            variant="secondary"
            disabled={!dirty || save.isPending}
            onClick={() => {
              setSent(false);
              save.mutate({
                ...(endpoint.trim() !== "" ? { endpoint: endpoint.trim() } : {}),
                ...(baseUrl !== null ? { baseUrl } : {}),
                // Saving a key for the first time is the moment somebody means
                // to turn this on; asking them to flip a second switch
                // afterwards is a step whose only outcome is being forgotten.
                ...(!armed && endpoint.trim() !== "" ? { enabled: true } : {}),
              });
            }}
          >
            {save.isPending ? t("saving…") : t("save")}
          </Button>
          <Button
            disabled={!armed || dirty || test.isPending}
            onClick={() => {
              setSent(false);
              test.mutate();
            }}
            title={dirty ? t("save first") : undefined}
          >
            {test.isPending ? t("sending…") : t("send test")}
          </Button>
          {armed && (
            <span className="ml-auto">
              <SettingSwitch
                on={config?.enabled ?? false}
                disabled={save.isPending}
                label={config?.enabled ? t("enabled") : t("disabled")}
                onChange={() => {
                  setSent(false);
                  save.mutate({ enabled: !config?.enabled });
                }}
              />
            </span>
          )}
        </div>
        {armed && !config?.enabled && (
          <SettingsNote tone="warn" className={SETTINGS_PROSE_MAX_WIDTH}>{t("Turned off — sessions are not offered the notification skill.")}</SettingsNote>
        )}
        {sent && <SettingsNote tone="ok">{t("test notification sent")}</SettingsNote>}
        {save.isError && <SettingsNote tone="danger">{save.error.message}</SettingsNote>}
        {test.isError && <SettingsNote tone="danger">{test.error.message}</SettingsNote>}
      </SettingsColumn>
    </details>
  );
}

/**
 * Add-to-home-screen offer. Chromium fires `beforeinstallprompt` and lib/install.ts
 * has been holding it since boot; iOS has no install API at all, so the only
 * thing to offer there is the Share-sheet recipe. Anywhere else (a desktop
 * browser, or a prompt already spent) there is nothing useful to say and the
 * section is not rendered.
 */
function InstallSection() {
  const { t } = useTranslation();
  const [promptable, setPromptable] = useState(installPromptAvailable);

  useEffect(() => subscribeInstall(() => setPromptable(installPromptAvailable())), []);

  const state = installState({ standalone: isStandalone(), promptable, ios: isIos() });
  if (state === "hidden") return null;

  return (
    <SettingsSection title={t("install")}>
      <SettingRow
        label={t("home screen app")}
        hint={t("Opens full-screen with its own icon, and can badge it when a session needs you.")}
        labelExtra={
          state === "ios-hint" ? (
            <SettingsNote tone="muted" mono={false} className={cn("mt-0.5 block text-xs", SETTINGS_PROSE_MAX_WIDTH)}>
              {t("On iOS: tap the Share button in Safari, then “Add to Home Screen”.")}
            </SettingsNote>
          ) : undefined
        }
      >
        {state === "promptable" ? (
          <Button variant="primary" onClick={() => void promptInstall()}>
            {t("install app")}
          </Button>
        ) : state === "installed" ? (
          <SettingsNote tone="ok" className="shrink-0">
            {t("installed")}
          </SettingsNote>
        ) : null}
      </SettingRow>
    </SettingsSection>
  );
}

function GeneralSettings() {
  const { t } = useTranslation();
  // Server info and counts arrive over the global websocket feed.
  const data = useFeedSettings();
  const sessions = useFeedSessions();
  const isPending = !data;
  const claudeCount = sessions?.filter((s) => s.source === "claude").length ?? 0;
  const codexCount = sessions?.filter((s) => s.source === "codex").length ?? 0;

  const rows: [string, ReactNode][] = data
    ? [
        [t("hostname"), data.hostname],
        [t("platform"), data.platform],
        [t("runtime"), data.nodeVersion],
        [t("version"), data.serverVersion ?? "—"],
        [t("home directory"), <BreakablePath key="home" path={data.homeDir} />],
        [t("claude directory"), <BreakablePath key="claude" path={data.claudeDir} />],
        [t("codex directory"), <BreakablePath key="codex" path={data.codexDir} />],
        [t("claude sessions"), String(claudeCount)],
        [t("codex sessions"), String(codexCount)],
        [t("server started"), formatTime(data.serverStartedAt)],
      ]
    : [];

  return (
    <SettingsPage>
      <SetupSection />
      <PreferencesSection />
      <MessageRenderingSection />
      <NotificationsSection />
      <InstallSection />
      <SettingsUpdatesRow />
      <SettingsSection title={t("server info")}>
        {isPending && <Spinner />}
        {data && (
          <SettingsTable>
            {rows.map(([k, v]) => (
              <SettingsTableRow key={k} label={k}>
                {v}
              </SettingsTableRow>
            ))}
          </SettingsTable>
        )}
      </SettingsSection>
    </SettingsPage>
  );
}

const SECTION_VIEW: Record<SectionId, () => ReactNode> = {
  general: GeneralSettings,
  accounts: AgentsSection,
  mcp: McpServersSection,
  voice: VoiceSection,
  access: AccessSection,
  plugins: PluginsSection,
  "scheduled tasks": ScheduleSection,
  "desktop app": DesktopAppSection,
};

export function SettingsView() {
  const { t } = useTranslation();
  // `?section=plugins` opens one directly (a disabled plugin's page links here).
  const search = useSearch({ strict: false }) as { section?: string; provider?: string; schedule?: string };
  const navigate = useMachineNavigate();
  // A page a hub serves offers no Plugins tab, and an old link to one opens
  // the general tab instead (docs/plugins/runtime.md §5). Desktop app belongs
  // to the app's own window, where its bridge is.
  const cloud = isCloud();
  const desktop = isDesktopWindow();
  const sections = sectionsFor(cloud, desktop);
  const asked = settingsSection(search, cloud, desktop);
  // Whose settings these are: the address's device (`/m/<device>/settings`,
  // else the home). With more than one device, the header can go to another's.
  const machine = useMachine();
  const several = useOpenMachines().length > 1;
  const wide = useMediaQuery("(min-width: 768px)");
  const devices = several && (
    <DevicePicker
      // A phone's is at another place: open at the one, it is closed at the other.
      key={wide ? "panel" : "header"}
      writable
      ghost
      unbounded
      className="min-w-0"
      value={machine}
      onSelect={(next) => void navigate({ to: "/settings", machine: next, search: section === "general" ? {} : { section } })}
    />
  );
  const [chosen, setChosen] = useState<SectionId>(asked === "mcp" ? "general" : asked ?? "general");
  const section = asked ?? chosen;
  const setSection = (next: SectionId) => {
    if (next === "mcp" && section === "mcp") return;
    // Keep both sides of an MCP visit addressable on reload and Back/Forward.
    if (next === "mcp" || section === "mcp") {
      void navigate({ to: "/settings", search: { section: next } });
      return;
    }
    setChosen(next);
    if (search.section) void navigate({ to: "/settings", search: {}, replace: true });
  };
  const strip = useRef<HTMLDivElement>(null);
  /** Moves the strip only as far as it takes, and not at all when the category is in sight. */
  const showCategory = () => {
    const tab = strip.current?.querySelector<HTMLElement>(`[data-settings-section="${section}"]`);
    if (tab?.offsetWidth) tab.scrollIntoView({ block: "nearest", inline: "nearest" });
  };
  useWidthChange(strip, showCategory);
  useLayoutEffect(() => {
    showCategory();
    // Old provider links focused their in-page heading. Normal category navigation keeps focus on the tab.
    if (section === "mcp" && search.provider === "mcp") {
      document.getElementById("provider-heading-mcp")?.focus({ preventScroll: true });
    }
  }, [section, search.provider, machine]);
  const View = SECTION_VIEW[section];
  // On a phone an open form has the screen to itself, with its own way back.
  const formOpen = showsForm(search);
  return (
    <>
      <Panel className="max-md:hidden">
        <PanelHeader title={t("Settings")} />
        {devices && (
          <div data-settings-device-bar="" className="flex px-2.5 pb-1">
            {devices}
          </div>
        )}
        {/* Rows like the session list's: 4px corners, inset 8px from the
            panel's edges, a 1px gap instead of a rule (docs/ui-spec.md §3). */}
        <div className="flex flex-col">
          {sections.map((id) => (
            <button
              key={id}
              type="button"
              data-settings-section={id}
              onClick={() => setSection(id)}
              className={cn(
                "mx-2 mb-px flex h-8 items-center rounded-sm px-3 text-left text-ui hover:bg-hover",
                section === id ? "!bg-selected font-medium text-fg" : "text-fg",
              )}
            >
              {t(SECTION_LABEL[id])}
            </button>
          ))}
        </div>
      </Panel>
      <Content className="@container/settings">
        {/* Desktop shows the active category title; mobile shows the scrolling category strip and device picker. */}
        <header className={cn("flex min-h-8 shrink-0 flex-col justify-center gap-1 border-b border-border bg-bg px-3 py-1 md:h-8 md:flex-row md:items-center md:justify-between md:py-0", formOpen && "max-md:hidden")}>
          <span className="text-ui font-semibold max-md:hidden">{t(SECTION_LABEL[section])}</span>
          <div
            ref={strip}
            className="min-w-0 overflow-x-auto md:hidden"
            onFocus={(event) => {
              // Handle the bubbled focus after Base UI updates the active tab.
              const tab = event.target;
              if (tab instanceof HTMLElement) tab.scrollIntoView({ block: "nearest", inline: "nearest" });
            }}
          >
            <Tabs value={section} onValueChange={(v) => setSection(v as SectionId)}>
              {/* Phone category strip: 36px, one scrolling row, labels never
                  wrap or shrink (docs/ui-spec.md §4). */}
              <TabsList className="h-9 w-max min-w-full">
                {sections.map((id) => (
                  <TabsTab key={id} value={id} data-settings-section={id} className="shrink-0 whitespace-nowrap">
                    {t(SECTION_LABEL[id])}
                  </TabsTab>
                ))}
              </TabsList>
            </Tabs>
          </div>
          {devices && <span className="flex min-w-0 md:hidden">{devices}</span>}
        </header>
        <div className="flex min-h-0 flex-1 flex-col">
          <View key={section === "mcp" ? machine : undefined} />
        </div>
      </Content>
    </>
  );
}
