import ReactMarkdown, { defaultUrlTransform } from "react-markdown";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useFeedSettings } from "@/app/global-feed";
import { updateVersion, useDesktopUpdate, type UpdateStatus } from "@/app/desktop-update";
import { gfm } from "@/components/markdown-gfm";
import { Content } from "@/components/panel";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { Tabs, TabsList, TabsTab } from "@/components/ui/tabs";
import {
  SETTINGS_GROUP_BOX_CLASS,
  SETTINGS_PROSE_MAX_WIDTH,
  SettingRow,
  SettingsHeading,
  SettingsSection,
  SettingsTable,
  SettingsTableRow,
} from "@/features/settings/layout";
import { SettingsPage } from "@/features/settings/settings-page";
import { cn } from "@/lib/cn";
import { formatRelative } from "@/lib/format";

/*
 * The update page: what Droppen is about to install (or the newest version it
 * has), what changed in it, and the one action that restarts into it. The
 * rail's entry opens it and never restarts by itself (`app/desktop-update.tsx`).
 *
 * The notes are the release body's two "what's new" sections, English and
 * Chinese, read by the app for its update check
 * (`desktop/core/src/update.rs`, `whats_new`): the page picks the reader's
 * language and offers the other. A release without them (a snapshot) links to
 * GitHub instead.
 *
 * Nothing here is a dialog, and nothing interrupts: the app updates quietly
 * at the next quit, and the page is where the quiet entry explains itself.
 */

const releasePage = (version: string) => `https://github.com/getdroppen/droppen/releases/tag/v${version}`;

/** The whole point of the page, in the app's terms. */
export function problemLine(problem: UpdateStatus["problem"]): string {
  switch (problem) {
    case "offline":
      return "Could not check for updates: no network.";
    case "service":
      return "The update service answered with something Droppen could not read.";
    case "signature":
      return "The download did not verify, so it was thrown away.";
    case "location":
      return "Droppen cannot update where it runs from.";
    case "install":
      return "The update did not install; Droppen is as it was.";
    default:
      return "The update check failed.";
  }
}

/**
 * Where it runs from, when that is why it cannot update: the app's menu item
 * says the same (`desktop/src-tauri/src/updater/words.rs`), as a sentence.
 */
function placeLine(place: UpdateStatus["place"]): string | null {
  if (place === "translocated" || place === "readOnly") return "Move Droppen to Applications to update.";
  if (place === "symlinked" || place === "notABundle") return "This copy of Droppen cannot update itself.";
  // Linux: an AppImage in a folder this user cannot write, and the .deb.
  if (place === "notWritable") return "Move Droppen to a folder you can write to, so it can update.";
  if (place === "package") return "This copy of Droppen was installed from a package: install a newer package to update.";
  return null;
}

/** The notes for the version in hand, and which language to show. */
function notesFor(status: UpdateStatus, version: string, chinese: boolean): { text: string; both: boolean; shown: "en" | "zh" } | null {
  if (!status.notes || status.notes.version !== version) return null;
  const { english, chinese: zh } = status.notes;
  if (!english && !zh) return null;
  const shown = chinese && zh ? "zh" : english ? "en" : "zh";
  return { text: shown === "zh" ? zh : english, both: !!english && !!zh, shown };
}

/** Links in a release body are read, not fetched: only the projects' own pages. */
function releaseUrl(url: string): string {
  const allowed = /^https:\/\/(?:github\.com|(?:www\.)?droppen\.app)\//i.test(url);
  return allowed ? defaultUrlTransform(url) : "";
}

const notesComponents: React.ComponentProps<typeof ReactMarkdown>["components"] = {
  h2: () => null,
  h3: ({ children }) => <h3 className="text-ui mt-4 mb-1 font-semibold text-fg first:mt-0">{children}</h3>,
  h4: ({ children }) => <h4 className="mt-3 mb-1 text-xs font-semibold text-fg">{children}</h4>,
  p: ({ children }) => <p className="my-1.5 first:mt-0 last:mb-0">{children}</p>,
  ul: ({ children }) => <ul className="my-1 list-[square] space-y-1 pl-4 marker:text-faint">{children}</ul>,
  ol: ({ children }) => <ol className="my-1 list-decimal space-y-1 pl-5 marker:font-mono marker:text-faint">{children}</ol>,
  li: ({ children }) => <li className="[&>p]:my-0">{children}</li>,
  a: ({ href, children }) => (
    <a
      href={href}
      target="_blank"
      rel="noreferrer"
      className="text-fg underline decoration-border-strong underline-offset-[3px] hover:decoration-fg"
    >
      {children}
    </a>
  ),
  img: () => null,
  blockquote: ({ children }) => <blockquote className="my-1.5 border-l border-border-strong pl-3 text-muted">{children}</blockquote>,
  hr: () => <hr className="my-3 border-border" />,
  code: ({ children }) => (
    <code className="rounded-xs bg-raised px-1 py-px font-mono text-2xs text-fg shadow-[inset_0_0_0_1px_var(--color-border)]">{children}</code>
  ),
  pre: ({ children }) => <pre className="my-2 overflow-x-auto rounded-md border border-border bg-raised px-2.5 py-2 font-mono text-2xs">{children}</pre>,
};

export interface UpdatesPageProps {
  status: UpdateStatus | null;
  dismissed: string | null;
  onDismiss: (version: string) => void;
  onRestart: () => void;
  onCheck: () => void;
  serverVersion?: string | null;
  /** The reader's language, for which of the two notes to show first. */
  language?: string;
}

/** The page itself, given the app's status; `UpdatesView` wires the bridge. */
export function UpdatesPage({ status, dismissed, onDismiss, onRestart, onCheck, serverVersion = null, language = "en" }: UpdatesPageProps) {
  const { t } = useTranslation();
  // The reader's language decides until they choose for this visit — the
  // page can be open while the app's language preference is still loading.
  const [chosen, setChosen] = useState<"en" | "zh" | null>(null);
  const wantsChinese = chosen ? chosen === "zh" : language.toLowerCase().startsWith("zh");

  if (!status) {
    return (
      <Content className="@container/settings">
        <header className="flex h-8 shrink-0 items-center border-b border-border bg-bg px-3">
          <span className="text-ui font-semibold text-fg">{t("Updates")}</span>
        </header>
        <SettingsPage>
          <section data-settings-group="" data-testid="updates-web">
            <div data-settings-group-box="" className={cn(SETTINGS_GROUP_BOX_CLASS, "px-3 py-3 md:px-4")}>
              <p className="text-xs leading-[18px] text-muted">{t("Updates are handled by the Droppen app.")}</p>
            </div>
          </section>
        </SettingsPage>
      </Content>
    );
  }

  const version = updateVersion(status);
  const target = ["downloading", "ready", "installing", "restarting"].includes(status.state) ? status.release?.version ?? null : null;
  const ready = status.state === "ready" && status.release;
  const downloading = status.state === "downloading" && status.release;
  const checking = status.state === "checking";
  const canUpdate = status.place === "updatable";
  const cannot = placeLine(status.place);
  const notes = notesFor(status, version, wantsChinese);
  const release = releasePage(version);
  const checked = status.lastChecked
    ? formatRelative(status.lastChecked) === "now"
      ? t("checked just now")
      : t("checked {{when}} ago", { when: formatRelative(status.lastChecked) })
    : t("not checked yet");

  const statusActions = ready ? (
    <div className="flex flex-wrap items-center gap-2 @min-[36rem]/settings:justify-end">
      <Button variant="primary" data-testid="updates-restart" onClick={onRestart}>
        {t("Restart to update")}
      </Button>
      {dismissed !== ready.version && (
        <Button variant="secondary" data-testid="updates-later" onClick={() => onDismiss(ready.version)}>
          {t("Later")}
        </Button>
      )}
    </div>
  ) : canUpdate && !downloading && !checking && status.state !== "installing" && status.state !== "restarting" ? (
    <Button variant="secondary" data-testid="updates-check" disabled={checking} onClick={onCheck}>
      {status.problem ? t("Try again") : t("Check now")}
    </Button>
  ) : null;

  return (
    <Content className="@container/settings">
      <header className="flex h-8 shrink-0 items-center justify-between gap-2 border-b border-border bg-bg px-3">
        <span className="text-ui font-semibold text-fg">{t("Updates")}</span>
        <span className="font-mono text-2xs tabular-nums text-faint">{status.current}</span>
      </header>
      <SettingsPage>
        <section data-settings-group="" className="flex flex-col" data-testid="updates-state" data-state={status.state}>
          <div data-settings-group-box="" className={cn(SETTINGS_GROUP_BOX_CLASS, "divide-y divide-border")}>
            <SettingRow
              className={statusActions ? undefined : "@min-[36rem]/settings:grid-cols-1"}
              labelExtra={
                <>
                  <div className="flex flex-wrap items-baseline gap-2 font-mono text-xl text-fg tabular-nums">
                    <span>{status.current}</span>
                    {target && target !== status.current && (
                      <>
                        <span className="text-faint">→</span>
                        <span data-testid="updates-target">{target}</span>
                      </>
                    )}
                  </div>

                  {ready ? (
                    <>
                      <p className="text-ui mt-1 font-semibold text-fg" data-testid="updates-ready">
                        {t("Droppen {{version}} is ready", { version: ready.version })}
                      </p>
                      <p className="mt-0.5 text-xs leading-[18px] text-muted">{t("Downloaded and verified.")}</p>
                      <p className={cn("mt-1.5 text-2xs text-faint", SETTINGS_PROSE_MAX_WIDTH)}>
                        {t("It installs the next time you quit Droppen.")} {t("Sessions keep running while Droppen restarts.")}
                      </p>
                    </>
                  ) : downloading ? (
                    <>
                      <p className="text-ui mt-1 font-semibold text-fg">
                        {t("Downloading Droppen {{version}}", { version: downloading.version })}
                      </p>
                      <p className="mt-0.5 text-xs leading-[18px] text-muted">
                        {status.percent != null ? `${status.percent}% · ` : ""}
                        {t("It keeps going in the background.")}
                      </p>
                      {status.percent != null && (
                        <div
                          role="progressbar"
                          aria-label={t("Downloading Droppen {{version}}", { version: downloading.version })}
                          aria-valuemin={0}
                          aria-valuemax={100}
                          aria-valuenow={status.percent}
                          className="mt-3 h-1 w-full bg-border"
                        >
                          <div className="h-full bg-fg" style={{ width: `${status.percent}%` }} />
                        </div>
                      )}
                    </>
                  ) : status.state === "installing" || status.state === "restarting" ? (
                    <p className="text-ui mt-1 flex items-center gap-2 font-semibold text-fg">
                      <Spinner className="p-0" />
                      {status.state === "installing" ? t("Installing…") : t("Restarting…")}
                    </p>
                  ) : (
                    <>
                      <p className="text-ui mt-1 font-semibold text-fg" data-testid="updates-current">
                        {status.lastChecked ? t("You're on the latest version, {{version}}.", { version: status.current }) : `Droppen ${status.current}`}
                      </p>
                      {checking && (
                        <p className="mt-0.5 flex items-center gap-2 text-xs leading-[18px] text-muted">
                          <Spinner className="p-0" />
                          {t("Checking for updates…")}
                        </p>
                      )}
                    </>
                  )}

                  {cannot && (
                    <p data-testid="updates-place" className={cn("mt-2 text-xs leading-[18px] text-muted", SETTINGS_PROSE_MAX_WIDTH)}>
                      {t(cannot)}
                    </p>
                  )}
                  {status.problem && (
                    <p data-signal="failed" data-testid="updates-problem" className={cn("mt-2 font-mono text-2xs break-words text-danger", SETTINGS_PROSE_MAX_WIDTH)}>
                      {t(problemLine(status.problem))}
                    </p>
                  )}
                </>
              }
            >
              {statusActions}
            </SettingRow>
          </div>
        </section>

        <section data-settings-group="" className="flex flex-col" data-testid="updates-notes">
          <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
            <SettingsHeading className="mb-0">
              {target && target !== status.current ? t("What's new in {{version}}", { version }) : t("What changed in {{version}}", { version })}
            </SettingsHeading>
            <div className="flex flex-wrap items-center gap-3">
              {notes?.both && (
                <Tabs value={notes.shown} onValueChange={(value) => setChosen(value === "zh" ? "zh" : "en")}>
                  <TabsList>
                    <TabsTab value="en">English</TabsTab>
                    <TabsTab value="zh">中文</TabsTab>
                  </TabsList>
                </Tabs>
              )}
              <a
                href={release}
                target="_blank"
                rel="noreferrer"
                className="text-2xs text-faint underline-offset-2 hover:text-fg hover:underline"
              >
                {t("Read the release notes on GitHub")}
              </a>
            </div>
          </div>
          <div data-settings-group-box="" className={cn(SETTINGS_GROUP_BOX_CLASS, "px-3 py-3 md:px-4")}>
            {notes ? (
              <div className="max-w-[48em]" data-testid="updates-notes-body">
                <ReactMarkdown remarkPlugins={[gfm]} components={notesComponents} urlTransform={releaseUrl}>
                  {notes.text}
                </ReactMarkdown>
              </div>
            ) : (
              <p className="text-xs leading-[18px] text-muted">{t("No notes for this release are available here.")}</p>
            )}
          </div>
        </section>

        <SettingsSection title={t("Release")} data-testid="updates-facts">
          <SettingsTable>
            <SettingsTableRow label={t("App")}>{status.current}</SettingsTableRow>
            {serverVersion && <SettingsTableRow label={t("Server")}>{serverVersion}</SettingsTableRow>}
            <SettingsTableRow label={t("Checked")}>{checked}</SettingsTableRow>
            <SettingsTableRow label={t("Release page")}>
              <a href={release} target="_blank" rel="noreferrer" className="underline decoration-border-strong underline-offset-[3px] hover:decoration-fg">
                v{version}
              </a>
            </SettingsTableRow>
          </SettingsTable>
        </SettingsSection>
      </SettingsPage>
    </Content>
  );
}

/** The route: the bridge's status, kept live by `droppen:update`. */
export function UpdatesView() {
  const { i18n } = useTranslation();
  const { status, dismissed, dismiss, restart, check } = useDesktopUpdate();
  const settings = useFeedSettings();
  const asked = useRef(false);
  // A page opened before the app's first check: ask once, so it has something
  // to show rather than waiting up to six hours.
  useEffect(() => {
    if (asked.current || !status || status.place !== "updatable" || status.lastChecked || status.notes) return;
    asked.current = true;
    check();
  }, [status, check]);
  return (
    <UpdatesPage
      status={status}
      dismissed={dismissed}
      onDismiss={dismiss}
      onRestart={restart}
      onCheck={check}
      serverVersion={settings?.serverVersion ?? null}
      language={i18n.language}
    />
  );
}
