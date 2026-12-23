/*
 * Settings › Scheduled tasks › a task: the page a scheduled task is made and
 * changed on.
 *
 * What a run does is picked with the new session's own controls: the same
 * composer with the same chips, the same account picker, the same list of
 * directories, the same warnings. Only the button is different, so what is
 * picked is saved with the task and touches neither the new session's draft
 * nor what the next one opens with (`use-schedule-choice.ts`).
 *
 * On a desktop it reads from the top: when, what to do, where, and the rest
 * folded away. On a phone it fills the screen as a new session does: the
 * composer stays at the bottom by the thumb, cancel and save under it.
 */
import { CaretLeftIcon } from "@phosphor-icons/react";
import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useMediaQuery } from "usehooks-ts";
import { useMachineNavigate } from "@/app/machine-route";
import { requestConfirm } from "@/components/confirm-dialog";
import { Notice } from "@/components/notice";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { AccountPicker } from "@/features/accounts/account-picker";
import { accountsForProvider, useAccounts, type Account } from "@/features/accounts/use-accounts";
import { AgentSelect } from "@/features/sessions/agent-select";
import { ComposerBox, useComposerAttachments } from "@/features/sessions/composer-box";
import { ComposerChoiceChips, ComposerPermissionChip } from "@/features/sessions/composer-controls";
import { ComposerTrayTop } from "@/features/sessions/composer-tray";
import { DirectoryChip, DirectoryList } from "@/features/sessions/directory-list";
import { agentKey, parseAgentKey } from "@/features/sessions/new-session-flow";
import { StartNotices } from "@/features/sessions/start-notices";
import { useAccountChoice } from "@/features/sessions/use-account-choice";
import { useAgentChoices } from "@/features/sessions/use-agent-choices";
import { useDirectoryChoice } from "@/features/sessions/use-directory-choice";
import { agentsSearch } from "@/features/settings/agents/agents-tabs";
import { SettingsHeading } from "@/features/settings/layout";
import { useUnsavedState } from "@/lib/unsaved-state";
import type { SchedulesQueryResult, StartSessionSchedule } from "../approval-model";
import type { ScheduleSupport } from "../schedule-support";
import { momentOf, updateBody, whenProblem, type AgentPick, type EditorForm, type Filled } from "./editor-model";
import { MoreOptions } from "./more-options";
import { SaveNotices } from "./save-notices";
import { useSaveSchedule } from "./use-save-schedule";
import { useScheduleChoice, useScheduleStart } from "./use-schedule-choice";
import { WhenField } from "./when-field";

/** The settings page's column. */
const COLUMN = "mx-auto w-full max-w-3xl";

/** What a picker shows for a login a task names by id, by name or as the CLI's own; null for one that is not here. */
function accountOf(accounts: readonly Account[], source: AgentPick["source"], named: string | null): string | null {
  if (named === null || source === "acp") return null;
  const own = accountsForProvider(accounts, source);
  const found = own.find((a) => a.id === named) ?? own.find((a) => a.label === named) ?? own.find((a) => named === "local" && a.kind === "local");
  return found?.id ?? null;
}

export interface ScheduleEditorProps {
  title: string;
  /** What the form starts with. */
  initial: { form: EditorForm; cwd: string | null };
  /** The task being changed, as it was when the form opened. */
  opened: StartSessionSchedule | null;
  /** The older task a new one stands in for. */
  replaces: StartSessionSchedule | null;
  support: ScheduleSupport;
  clockDiff: number | null;
  reread: () => Promise<SchedulesQueryResult | undefined>;
  onLeave: () => void;
  /** Open the form again, on the task as it is now. */
  onReload: () => void;
  /** Start a new task from an older one, which goes off once that is saved. */
  onReplace: () => void;
}

export function ScheduleEditor({
  title,
  initial,
  opened,
  replaces,
  support,
  clockDiff,
  reread,
  onLeave,
  onReload,
  onReplace,
}: ScheduleEditorProps) {
  const { t } = useTranslation();
  const navigate = useMachineNavigate();
  const wide = useMediaQuery("(min-width: 768px)");
  const composerRegion = useRef<HTMLDivElement>(null);
  const [form, setForm] = useState(initial.form);
  // An end that has passed already keeps the task from being saved: it is not left folded away.
  const [more, setMore] = useState(() => initial.form.expiresAt !== "" && !(Date.parse(initial.form.expiresAt) > Date.now()));
  const change = (part: Partial<EditorForm>) => setForm((now) => ({ ...now, ...part }));
  const legacy = opened?.legacyStart === true;

  const directory = useDirectoryChoice({ initial: initial.cwd, composerRegion, wide });
  // A saved task's agent stays its agent, on this device or not, until another is picked.
  const ownAgent = initial.cwd !== null && form.agent === initial.form.agent;
  const { source, acpAgent, acp, choices, failing, gone } = useAgentChoices(form.agent.source, form.agent.acpAgent, ownAgent);
  // While the form still names the agent the task has, what was not picked over stays.
  const { action } = opened ?? {};
  const same = action !== undefined && action.source === source && (action.acpAgent ?? null) === acpAgent;
  const kept = same ? { model: action.model ?? null, effort: action.effort ?? null, permission: action.permission ?? null, legacy } : null;

  const { data: accountList } = useAccounts();
  const pickedAccount = accountOf(accountList?.accounts ?? [], source, form.account);
  const accountGone = !acp && form.account !== null && accountList !== undefined && pickedAccount === null;
  const startQuery = useScheduleStart(source, form.picks, kept);
  const { accounts, quota, picked, pickedLegacyLocal, effectiveAccountId, noAccounts, localSignedOut, picker } = useAccountChoice({
    source,
    value: pickedAccount,
    onChange: (account) => change({ account: account === "__legacy_local__" ? "local" : account }),
    startQuery,
  });
  const { choice, model, effort, permission, dangerous } = useScheduleChoice({
    source,
    acpAgent,
    accountId: effectiveAccountId,
    startModel: picked === null && !pickedLegacyLocal ? (startQuery.start?.model ?? null) : null,
    picks: form.picks,
    onPick: (picks) => change({ picks }),
    kept,
  });
  const attachments = useComposerAttachments(() => []);

  const filled: Filled = { form: { ...form, agent: { source, acpAgent } }, cwd: directory.cwd.trim(), model, effort, permission };
  const saving = useSaveSchedule({ opened, replaces, reread, onDone: onLeave });
  const dirty = JSON.stringify(form) !== JSON.stringify(initial.form) || directory.cwdPick !== initial.cwd;
  useUnsavedState("settings-form", dirty);

  const nowMs = Date.now();
  const end = form.expiresAt ? momentOf(form.expiresAt) : null;
  // A one-time task's own moment, unchanged, is not for this form to refuse: it may be paused past it.
  const whenIsWrong = whenProblem(form.when, nowMs) !== null && (form.when.kind !== "once" || JSON.stringify(form.when) !== JSON.stringify(initial.form.when));
  const lacks = !form.prompt.trim()
    ? t("say what to do first")
    : !filled.cwd
      ? t("pick a directory first")
      : whenIsWrong || (form.when.kind !== "once" && form.expiresAt !== "" && (end === null || Date.parse(end) <= nowMs))
        ? t("pick a time that is still ahead")
        : null;
  // Saved already, but for the old one still on: once more would make a third.
  const saved = saving.trouble?.kind === "both-on";
  const canSave = lacks === null && !saving.saving && !saved;

  /** A mode that asks nobody is a person's to choose, and once is said out loud. */
  const agreed = async () => {
    if (!dangerous) return true;
    // Another time or name for a task that already runs so is no new choice of it.
    if (opened && updateBody(filled, opened, opened)?.action === undefined) return true;
    const mode = choice.permissionOptions.find((o) => o.value === permission)?.label ?? permission;
    return requestConfirm(t("Every run of this task uses {{permission}}: nothing it does is asked about first.", { permission: mode }), {
      danger: true,
      confirmLabel: t("save all the same"),
      cancelLabel: t("go back"),
    });
  };
  const submit = async () => {
    if (canSave && (await agreed())) await saving.save(filled);
  };
  /** Away from the form: what was filled in is kept nowhere. */
  const leave = async (go: () => void) => {
    const sure =
      !dirty ||
      saved ||
      (await requestConfirm(t("Leave without saving? What you changed here is lost."), {
        danger: true,
        confirmLabel: t("leave"),
        cancelLabel: t("keep editing"),
      }));
    if (sure) go();
  };

  const accountProps = picker && !legacy ? { ...picker, disabled: saving.saving } : undefined;
  return (
    <div
      data-schedule-editor={opened ? "edit" : "new"}
      onKeyDown={(event) => directory.onKeyDown(event, { busy: saving.saving, untyped: form.prompt === "" })}
      className="flex min-h-0 flex-1 flex-col"
    >
      <header className="shrink-0 border-b border-border px-3 max-md:px-1 md:px-6">
        <div className={`${COLUMN} flex h-11 items-center gap-1`}>
          <button
            type="button"
            data-schedule-back=""
            aria-label={t("back to scheduled tasks")}
            onClick={() => void leave(onLeave)}
            className="flex h-8 min-w-8 shrink-0 items-center gap-1 rounded-sm text-ui text-muted hover:bg-hover hover:text-fg max-md:size-11 max-md:justify-center md:-ml-1.5 md:px-1.5"
          >
            <CaretLeftIcon aria-hidden="true" className="size-4 shrink-0" />
            <span className="first-letter:uppercase max-md:hidden">{t("scheduled tasks")}</span>
          </button>
          <span aria-hidden="true" className="mr-1.5 text-faint max-md:hidden">
            /
          </span>
          <h1 className="min-w-0 truncate text-sm font-semibold text-fg first-letter:uppercase max-md:text-[15px]">{title}</h1>
        </div>
      </header>

      <div
        data-settings-page=""
        className="min-h-0 flex-1 overflow-y-auto px-3 py-4 [scrollbar-gutter:stable_both-edges] max-md:scroll-pb-40 max-md:pb-0 md:px-6 md:py-6"
      >
        <div data-settings-column="" className={`${COLUMN} flex flex-col gap-6 max-md:min-h-full`}>
          <section>
            <SettingsHeading>{t("when")}</SettingsHeading>
            <WhenField when={form.when} onChange={(when) => change({ when })} clockDiff={clockDiff} nowMs={nowMs} />
          </section>

          {/* The composer: in the flow on a desktop, held at the bottom of the
              screen on a phone while the rest scrolls under it. */}
          <section
            ref={composerRegion}
            data-schedule-composer=""
            className="max-md:sticky max-md:bottom-0 max-md:z-10 max-md:order-last max-md:-mx-3 max-md:mt-auto max-md:border-t max-md:border-border max-md:bg-panel max-md:px-2 max-md:pt-2 max-md:pb-2"
          >
            <SettingsHeading className="max-md:hidden">{t("what to do")}</SettingsHeading>
            {legacy && (
              <p data-schedule-legacy="" className="mb-2 px-0.5 text-xs leading-[18px] text-muted">
                {t("Tasks made in an older version cannot name an account.")}{" "}
                <button type="button" onClick={() => void leave(onReplace)} className="relative text-fg underline underline-offset-2 after:absolute after:inset-x-0 after:-inset-y-3">
                  {t("copy it to a new task")}
                </button>
              </p>
            )}
            {gone && (
              <Notice signal="failed">
                {t("This task runs on {{agent}}, which this device does not have any more, so its runs fail: pick another.", { agent: acpAgent })}
              </Notice>
            )}
            {accountGone && (
              <Notice signal="warn">{t("The account this task names is not on this device any more, so its runs fail: pick another.")}</Notice>
            )}
            <StartNotices source={source} noAccounts={noAccounts} localSignedOut={localSignedOut} others={!legacy && accounts.length > 1} failing={failing} />
            <ComposerBox
              tray={
                <ComposerTrayTop
                  directoryControl={<DirectoryChip cwd={directory.cwd} onShow={directory.showList} disabled={saving.saving} />}
                  extra={accountProps ? <AccountPicker tray {...accountProps} /> : undefined}
                  summary={{ kind: "new", account: accountProps, quota }}
                />
              }
              attachments={attachments}
              allowAttach={false}
              text={form.prompt}
              onText={(prompt) => change({ prompt })}
              disabled={saving.saving}
              autoFocus={wide && opened === null}
              onSubmit={() => void submit()}
              placeholder={t("what should the agent do each time?")}
              chips={
                <>
                  <AgentSelect
                    value={agentKey({ source, acpAgent })}
                    choices={legacy ? choices.filter((c) => c.group === "cli") : choices}
                    onChange={(key) => {
                      const next = parseAgentKey(key);
                      // The next agent has other models, other modes and other logins.
                      if (next) change({ agent: { source: next.source, acpAgent: next.acpAgent }, picks: {}, account: null });
                    }}
                    onManage={() => void leave(() => void navigate({ to: "/settings", search: agentsSearch(source) }))}
                  />
                  <ComposerChoiceChips source={source} choice={choice} permission={false} hideModelIcon />
                </>
              }
              rightChips={<ComposerPermissionChip source={source} choice={choice} />}
              send={null}
            />
          </section>

          <section>
            <SettingsHeading className="md:hidden">{t("where")}</SettingsHeading>
            <DirectoryList {...directory.list} />
          </section>

          <MoreOptions
            form={form}
            onChange={change}
            opened={opened}
            legacy={legacy}
            support={support}
            open={more}
            onOpenChange={setMore}
            nowMs={nowMs}
          />
        </div>
      </div>

      <footer data-schedule-footer="" className="pb-safe shrink-0 border-t border-border bg-panel px-3 md:px-6">
        <div className={`${COLUMN} flex flex-col gap-2 py-2 md:py-3`}>
          <SaveNotices
            trouble={saving.trouble}
            saving={saving.saving}
            onReload={onReload}
            onMine={() => {
              const { trouble } = saving;
              if (trouble?.kind === "changed" && trouble.latest) void saving.saveMine(filled, trouble.latest);
            }}
            onSaveAsNew={() => void saving.saveAsNew(filled)}
            onRetryRetire={() => void saving.retryRetire()}
            onLeave={onLeave}
          />
          <div className="flex items-center gap-2">
            <p data-schedule-lacks="" className="min-w-0 flex-1 text-xs leading-[18px] text-muted">
              {lacks ??
                (opened?.state === "needs_approval"
                  ? t("Saving is not approving: it still waits for you.")
                  : replaces
                    ? t("Once this is saved, the old one is switched off.")
                    : null)}
            </p>
            <Button variant="secondary" onClick={() => void leave(onLeave)} className="h-8 px-4 max-md:h-11 max-md:px-5">
              {t("cancel")}
            </Button>
            <Button variant="primary" data-schedule-save="" disabled={!canSave} onClick={() => void submit()} className="h-8 px-4 max-md:h-11 max-md:px-5">
              {saving.saving && <Spinner />}
              {t("save")}
            </Button>
          </div>
        </div>
      </footer>
    </div>
  );
}
