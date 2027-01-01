/**
 * Settings › Plugins: the plugins installed in this instance, whether each is
 * on, and the settings blocks the running ones contribute
 * (`docs/plugins/runtime.md` §1, §6).
 *
 * Any signed-in user of the instance may switch a plugin or install and
 * uninstall one (there are no roles); a switch the configuration pins
 * (`[plugins] enable/disable`) is read-only and says so. Switching off keeps
 * the plugin's data. Installing or uninstalling reloads the page: the plugin
 * list and the modules it loaded cannot change under a running page.
 *
 * An install asks first, and says what it means: a plugin runs unsandboxed
 * in this page, as the signed-in user (§8). A plugin switched on that this
 * host cannot run shows its switch on and its problem as a warning; switching
 * it off is how the user puts it away (§6).
 *
 * A page a hub serves has no such section (§5).
 */
import { localize } from "@droppen/plugin-sdk";
import { useMutation } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { SettingsPage } from "@/features/settings/settings-page";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { Tabs, TabsList, TabsTab } from "@/components/ui/tabs";
import { SETTINGS_PROSE_MAX_WIDTH, SettingsHint, SettingsNote, SettingsSection } from "@/features/settings/layout";
import { cn } from "@/lib/cn";
import { isCloud } from "@/lib/hub/config";
import { useApi } from "@/lib/machines/context";
import { PluginBoundary } from "./boundary";
import { requestConfirm } from "./confirm";
import { hostLocale, openFile } from "./host";
import { installPlugin, uninstallPlugin } from "./install-api";
import { ReloadNotice } from "./reload-notice";
import { usePluginRegistry } from "./registry";
import type { PluginStatus } from "./types";

/** The page after an install or uninstall: the modules already loaded cannot be replaced. */
const reloadPage = () => window.location.reload();

function PluginRow({ status }: { status: PluginStatus }) {
  const api = useApi();
  const { t } = useTranslation();
  const registry = usePluginRegistry();
  const name = localize(status.name, hostLocale());
  const toggle = useMutation({
    mutationFn: async (enabled: boolean) => {
      const res = await api.PUT("/api/plugins/{id}/enabled", { params: { path: { id: status.id } }, body: { enabled } });
      if (!res.data) {
        const body = res.error as { error?: string; message?: string } | undefined;
        throw new Error(body?.message ?? body?.error ?? `HTTP ${res.response.status}`);
      }
      return res.data;
    },
    onSuccess: (next) => registry.adopt(next),
  });
  const toggleCloud = useMutation({
    mutationFn: async (cloud: boolean) => {
      const res = await api.PUT("/api/plugins/{id}/cloud", { params: { path: { id: status.id } }, body: { cloud } });
      if (!res.data) {
        const body = res.error as { error?: string; message?: string } | undefined;
        throw new Error(body?.message ?? body?.error ?? `HTTP ${res.response.status}`);
      }
      return res.data;
    },
    onSuccess: (next) => registry.adopt(next),
  });
  const uninstall = useMutation({ mutationFn: () => uninstallPlugin(api, status.id), onSuccess: reloadPage });

  const askCloudToggle = async (next: boolean) => {
    if (next) {
      const yes = await requestConfirm(
        t(
          "Turning this on lets {{name}} run inside a sandboxed frame on droppen.app and make requests to this device over the encrypted relay. Turn this on only for plugins you trust.",
          { name },
        ),
        { title: t("show {{name}} on droppen.app?", { name }), confirmLabel: t("enable") },
      );
      if (!yes) return;
    }
    toggleCloud.mutate(next);
  };

  const askUninstall = async () => {
    const yes = await requestConfirm(
      t("uninstall the {{name}} plugin? its documents are kept for a later install", { name }),
      { danger: true, confirmLabel: t("uninstall") },
    );
    if (yes) uninstall.mutate();
  };

  const failure = registry.errors[status.id];
  const problem = uninstall.isError
    ? uninstall.error.message
    : toggle.isError
      ? toggle.error.message
      : toggleCloud.isError
        ? toggleCloud.error.message
        : null;
  // Switched on and cannot run: not the user's choice, so it is a warning.
  const stranded = status.switchedOn && !status.compatible;
  const notes = [
    !status.compatible ? { text: t("not compatible with this version of Droppen"), signal: stranded ? "warn" : null } : null,
    status.reason ? { text: status.reason, signal: stranded ? "warn" : null } : null,
    status.notice ? { text: status.notice, signal: null } : null,
    failure ? { text: t("could not start: {{error}}", { error: failure }), signal: "failed" } : null,
    problem ? { text: problem, signal: "failed" } : null,
  ].filter((note) => note !== null);
  return (
    <div
      className="flex flex-col items-start gap-2 px-3 py-3 md:px-4 @min-[36rem]/settings:flex-row @min-[36rem]/settings:items-center @min-[36rem]/settings:justify-between @min-[36rem]/settings:gap-4"
      data-plugin-row={status.id}
    >
      <div className="min-w-0">
        <div className="flex items-baseline gap-2 text-xs">
          <span>{name}</span>
          <span className="font-mono text-2xs text-faint tabular-nums">
            {status.id} · v{status.version}
          </span>
        </div>
        {notes.map((note) => (
          <SettingsNote
            key={note.text}
            tone={note.signal === "failed" ? "danger" : note.signal === "warn" ? "warn" : "faint"}
            mono={false}
            className="block break-words"
          >
            {note.text}
          </SettingsNote>
        ))}
        {status.forced && (
          <SettingsNote tone="faint" mono={false} className="block">
            {t("set by the server configuration")}
          </SettingsNote>
        )}
        <label className="mt-1.5 inline-flex cursor-pointer items-center gap-1.5 font-mono text-2xs text-muted select-none">
          <input
            type="checkbox"
            checked={Boolean(status.cloud)}
            disabled={!status.compatible || toggleCloud.isPending || uninstall.isPending}
            onChange={(e) => void askCloudToggle(e.target.checked)}
            className="size-3 accent-fg"
          />
          <span>{t("Show on droppen.app")}</span>
        </label>
      </div>
      <div className="flex max-w-full shrink-0 items-center gap-2">
        <Tabs
          className="max-w-full"
          value={status.switchedOn ? "on" : "off"}
          onValueChange={(v) => {
            if (!status.forced && !toggle.isPending) toggle.mutate(v === "on");
          }}
        >
          <TabsList
            className={cn("w-40", (status.forced || !status.compatible) && "opacity-50")}
            aria-label={t("{{name}} plugin", { name })}
          >
            <TabsTab value="off" disabled={status.forced || toggle.isPending}>
              {t("disabled")}
            </TabsTab>
            <TabsTab value="on" disabled={status.forced || !status.compatible || toggle.isPending}>
              {t("enabled")}
            </TabsTab>
          </TabsList>
        </Tabs>
        <Button variant="danger" disabled={uninstall.isPending || toggle.isPending} onClick={() => void askUninstall()}>
          {uninstall.isPending ? t("uninstalling…") : t("uninstall")}
        </Button>
      </div>
    </div>
  );
}

export function PluginsSection() {
  const { t } = useTranslation();
  const api = useApi();
  const registry = usePluginRegistry();
  const install = useMutation({ mutationFn: (file: File) => installPlugin(api, file), onSuccess: reloadPage });

  if (isCloud()) return null;

  const pickAndInstall = async () => {
    const file = await openFile([".tgz", "application/gzip", "application/x-gzip"]);
    if (!file) return;
    const yes = await requestConfirm(
      t(
        "A plugin runs inside this page with no sandbox, signed in as you: it can do anything you can do here, terminals included. Install only one you trust as much as a program you would run in this device's terminal.",
      ),
      { title: t("install {{file}}?", { file: file.name }), confirmLabel: t("install") },
    );
    if (yes) install.mutate(file);
  };

  const settings = registry.active.flatMap((plugin) =>
    (plugin.contributions.settings ?? []).map((block, index) => ({ plugin, block, key: `${plugin.id}-${index}` })),
  );
  const statuses = registry.statuses;
  return (
    <SettingsPage>
      <SettingsSection title={t("plugins")}>
        <div className="flex flex-col gap-3 p-3 md:p-4">
          {registry.reloadNeeded && <ReloadNotice />}
          <p className={cn("text-2xs text-faint", SETTINGS_PROSE_MAX_WIDTH)}>
            {t("Plugins installed on this instance. Turning one off hides it here and keeps its data.")}
          </p>
          <div className="flex flex-wrap items-center gap-2">
            <Button disabled={install.isPending} onClick={() => void pickAndInstall()}>
              {install.isPending ? t("installing…") : t("Install from file…")}
            </Button>
            {install.isError && (
              <SettingsNote tone="danger" mono={false} className="min-w-0 break-words">
                {install.error.message}
              </SettingsNote>
            )}
          </div>
        </div>
        {statuses === null ? (
          <div className="p-3 md:p-4">
            <Spinner />
          </div>
        ) : statuses.length === 0 ? (
          <div className="p-3 md:p-4">
            <SettingsHint className="text-2xs leading-4 text-faint">{t("No plugins are installed on this instance.")}</SettingsHint>
          </div>
        ) : (
          statuses.map((status) => <PluginRow key={status.id} status={status} />)
        )}
      </SettingsSection>
      {settings.map(({ plugin, block, key }) => {
        const Block = block.component;
        const title = localize(block.title, hostLocale());
        return (
          <SettingsSection key={key} title={title} data-plugin={plugin.id}>
            <div className="p-3 md:p-4">
              <PluginBoundary host={plugin.host} name={localize(plugin.status.name, hostLocale())}>
                <Block />
              </PluginBoundary>
            </div>
          </SettingsSection>
        );
      })}
    </SettingsPage>
  );
}
