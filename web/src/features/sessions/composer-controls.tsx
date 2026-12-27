import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { CpuIcon, WarningIcon } from "@phosphor-icons/react";
import { memo, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import {
  claudeDefaultModelOption,
  isStaticFallbackCatalog,
  ModelSourceHint,
  useAccountModelContinuity,
} from "./model-continuity";
export {
  claudeDefaultModelOption,
  classifyModelTransition,
  displayedModelId,
  isModelSetByAccount,
  isStaticFallbackCatalog,
  isVerifiedFallbackModel,
  modelDisplayName,
  ModelChangeNotice,
  ModelSourceHint,
  recordVerifiedFallbackModel,
  useAccountModelContinuity,
  useVerifiedFallbackModel,
  type ModelAccountChange,
  type ModelAccountChangeReason,
  type ModelSnapshot,
} from "./model-continuity";
import { glyphValue, OptionLabel, Select, SelectContent, SelectItem, SelectTrigger, SelectValue, useLatest, useStableOptions } from "@/components/ui/select";
import type { Glyph } from "@/components/glyph";
import { ComposerEffortChip, ComposerModelChip } from "./composer-model-picker";
import { ComposerPermissionChip, usePermissionSave } from "./permission-chip";
import { DANGER_PERMISSIONS, TURBO_PERMISSION } from "./permission-status";
import { activeRests, restChipText, restTitle, restTone } from "@/features/accounts/account-rest";
import { isDynamicCatalogSource, PROVIDER_SPEC, quotaDoubtLabel } from "@/features/accounts/providers";
import { ClaudeQuotaOverview, QuotaBlock, QuotaGauges, quotaGaugesAriaLabel } from "@/features/accounts/quota-bits";
import {
  activeQuotaDoubt,
  activeWindows,
  useAccounts,
  useLocalAccountSupport,
  useQuota,
  useStartAccount,
  type AccountQuota,
} from "@/features/accounts/use-accounts";
import { cn } from "@/lib/cn";
import { isImeKeydown } from "@/lib/ime";
import type { IconComponent } from "@/lib/icon";
import { useApi, useMachine } from "@/lib/machines/context";
import { usePrefs } from "@/lib/machines/queries";
import { mq } from "@/lib/machines/query";
import { readMachineItem } from "@/lib/machines/storage";

type ModelInfo = components["schemas"]["ModelInfo"];
type ComposerChoice = components["schemas"]["ComposerChoice"];
type ComposerPrefs = components["schemas"]["ComposerPrefs"];
type CliChoice = components["schemas"]["CliChoice"];
type TurboLive = components["schemas"]["TurboLive"];
type Source = components["schemas"]["Source"];

/**
 * The built-in CLIs with managed accounts. Claude and Codex keep static
 * fallbacks; Antigravity (`agy`) discovers its live models, efforts, and
 * permission modes via ACP just like external ACP agents do.
 */
export type CliSource = "claude" | "codex" | "agy";
type StaticCliSource = "claude" | "codex";

/** Every effort each CLI accepts, for models that publish no list of their own. */
export const EFFORT_FALLBACK: Record<"claude" | "codex", string[]> = {
  claude: ["low", "medium", "high", "xhigh", "max"],
  codex: ["low", "medium", "high", "xhigh"],
};

/**
 * What the pickers offer when `/api/models` cannot be reached at all: the tier
 * aliases, which are what the CLIs themselves resolve to the newest model.
 */
export const MODEL_FALLBACK: Record<"claude" | "codex", ModelInfo[]> = {
  claude: ["fable", "opus", "sonnet", "haiku"].map((id) => ({
    id,
    label: `${id} (latest)`,
    // The haiku tier takes no `--effort` at all, which is what the server's own
    // list says about it. An offline list that disagreed would offer a rung the
    // CLI refuses, and only while the CLI is unreachable — the worst moment to
    // build a message that cannot be sent.
    efforts: id === "haiku" ? [] : EFFORT_FALLBACK.claude,
    defaultEffort: id === "haiku" ? null : "medium",
  })),
  codex: [{ id: "gpt-5.5", label: null, efforts: EFFORT_FALLBACK.codex, defaultEffort: "medium" }],
};

/** claude --permission-mode values / codex exec permission modes. */
export const PERMISSION_OPTIONS: Record<"claude" | "codex", string[]> = {
  claude: ["default", "acceptEdits", "auto", "plan", "dontAsk", "bypassPermissions"],
  codex: ["auto", "read-only", "full-access", "bypass-all"],
};

export const PERMISSION_DEFAULT: Record<"claude" | "codex", string> = {
  claude: "acceptEdits",
  codex: "auto",
};

export { ComposerPermissionChip, DANGER_PERMISSIONS, TURBO_PERMISSION };

/**
 * A mode adopted from somewhere other than the session's own pick.
 *
 * A dangerous mode is returned only when the session itself stored it (#563):
 * the bug this fixes escalated sessions by sending them a bypass they never
 * picked, so their transcripts now record `permissionMode: bypassPermissions`.
 * Adopting that reading back would make the escalation permanent; it has to
 * fall through to the CLI default instead.
 */
function unlessDangerous(value: string | null | undefined, dangerous: (value: string) => boolean = (v) => DANGER_PERMISSIONS.has(v)): string | undefined {
  return value && !dangerous(value) ? value : undefined;
}

/**
 * The permission an existing session's composer shows and sends.
 *
 * Unlike model and effort there is no source default to fall back to here: that
 * default is the latest pick from *some* session, and applying it to one the
 * user never picked for is how `bypassPermissions` chosen in one session became
 * every session's (#563). The order is the session's own stored pick, then what
 * its transcript says the last turn ran under, then this device's older
 * session-scoped pick. A new session (`existing: false`) does start from the
 * latest pick, as it always has.
 *
 * Only the session's own stored pick may be a dangerous mode. A dangerous
 * `observed` or legacy value is ignored and the answer falls through to the
 * CLI default: the sessions the bug escalated have `bypassPermissions` in
 * their transcripts but never picked it, so those readings must not keep them
 * there.
 *
 * A value the CLI's current option set no longer offers — an older stored mode,
 * or a transcript reading the composer cannot send — falls back to the CLI
 * default, exactly as before.
 */
function pickPermissionCandidate(input: {
  existing: boolean;
  stored?: string | null;
  observed?: string | null;
  sourceDefault?: string | null;
  dangerous?: (value: string) => boolean;
}): string | undefined {
  // Turbo is never where a new session starts: a default holding it is one an
  // older build wrote, and every ACP agent reads the same one.
  const notTurbo = (value: string | null | undefined) => (value === TURBO_PERMISSION ? undefined : (value ?? undefined));
  return input.existing
    ? (input.stored ?? unlessDangerous(input.observed, input.dangerous))
    : notTurbo(input.sourceDefault);
}

export function resolvePermission(input: {
  existing: boolean;
  stored?: string | null;
  observed?: string | null;
  sourceDefault?: string | null;
  cli: StaticCliSource;
}): string {
  const chosen = pickPermissionCandidate(input);
  return chosen && PERMISSION_OPTIONS[input.cli].includes(chosen) ? chosen : PERMISSION_DEFAULT[input.cli];
}

/**
 * The permission an ACP session's composer shows and sends from the modes the
 * agent itself published.
 *
 * Uses the same `#563` safety rules as [`resolvePermission`]: an existing
 * session never inherits `sourceDefault`, and a dangerous mode is adopted only
 * from the session's own stored row. Anything unlisted for the current agent
 * (for instance a default left behind by a different ACP agent) falls back to
 * `defaultPermission` when listed, else the first published mode. Returns `""`
 * when the agent offers no modes.
 */
export function resolveAcpPermission(input: {
  existing: boolean;
  stored?: string | null;
  observed?: string | null;
  sourceDefault?: string | null;
  options: readonly { value: string; label: string; danger?: boolean }[];
  defaultPermission?: string | null;
}): string {
  if (input.options.length === 0) return "";
  // A mode the agent's own list marks as dropping the guard rails is as
  // dangerous as the ones this page knows by name.
  const dangerous = (value: string) => DANGER_PERMISSIONS.has(value) || input.options.some((o) => o.value === value && o.danger);
  const chosen = pickPermissionCandidate({ ...input, dangerous });
  if (chosen && input.options.some((o) => o.value === chosen)) return chosen;
  if (input.defaultPermission && input.options.some((o) => o.value === input.defaultPermission)) {
    return input.defaultPermission;
  }
  return input.options[0]!.value;
}

/**
 * Server-stored UI prefs (settings page + composer shortcut), shared across
 * devices. The pre-sync localStorage value bridges until the query resolves.
 */
export function useEnterSendsModifier(): boolean {
  const machine = useMachine();
  const { data } = usePrefs();
  const localFallback = useMemo(
    () => (data ? false : readMachineItem(localStorage, machine, "composer.enterToSend") === "modifier"),
    [data, machine],
  );
  if (data) return data.composerSend === "modifier";
  return localFallback;
}

/**
 * The listed entry that means `id`, when `id` is not itself one of them.
 *
 * Two steps, because the server's list now names a model twice: the id is the
 * alias the CLI is asked for and the label is the concrete model that alias
 * currently resolves to. A transcript reports the concrete one, so the label is
 * matched first — that is the same row, and offering the id as an entry of its
 * own would put two options reading "claude-opus-5[1m]" in one menu. Failing
 * that it falls back to the tier ("claude-sonnet-5" → "sonnet"), whose own id
 * may carry a variant tag, which is why "opus" also answers for "opus[1m]".
 */
function claudeAliasFor(models: ModelInfo[], id: string): ModelInfo | undefined {
  const resolved = models.find((m) => m.label === id);
  if (resolved) return resolved;
  const alias = /^claude-(fable|mythos|opus|sonnet|haiku)\b/.exec(id)?.[1];
  if (!alias) return undefined;
  return models.find((m) => m.id === alias) ?? models.find((m) => m.id.startsWith(`${alias}[`));
}

/** `MODEL_PATTERN` in `drive/composer_prefs.rs`, and the same 100-char bound. */
const SENDABLE_MODEL = /^[A-Za-z0-9][\w.:-]*(?:\[[A-Za-z0-9]+\])?$/;

/**
 * Would the send routes accept this as a `--model`?
 *
 * Not every id the composer reads is one it may offer. The transcript is one of
 * the sources — and Claude Code writes `<synthetic>` as the model of an entry it
 * composed in the model's own voice, a rate-limit wall or a "Not logged in", so
 * that is exactly what the last turn reports on the sessions a user is most
 * likely to open. Showing it would put a value in the picker that the next send
 * is refused for, which is a composer that cannot send at all.
 */
function isSendable(id: string): boolean {
  return id.length <= 100 && SENDABLE_MODEL.test(id);
}

/**
 * The entry the model picker shows as current, plus the list it offers.
 *
 * A transcript reports concrete ids ("claude-opus-5") while the picker may only
 * list the tier alias, so an unlisted claude id resolves to its tier. Anything
 * still unmatched is offered as itself, appended to the list: a model we cannot
 * name is displayed as its own id, never as another model's — a composer
 * reading "fable" over a session running something else is a lie, and the id it
 * would then send with the next turn would silently switch the model.
 *
 * The one thing not offered as itself is a string that is not a model id at all
 * (see [`isSendable`]), because the id shown here is also the id sent.
 */
export function resolveModel(
  models: ModelInfo[],
  wanted: string | undefined,
  source: "claude" | "codex",
  options?: { preserveExact?: boolean; carriedModel?: ModelInfo | null },
): { options: ModelInfo[]; active: ModelInfo; custom: boolean } {
  if (wanted === "") {
    const ownDefault = models.find((m) => m.id === "");
    if (ownDefault) return { options: models, active: ownDefault, custom: false };
  }
  const exact = wanted ? models.find((m) => m.id === wanted) : undefined;
  if (exact) return { options: models, active: exact, custom: false };
  const alias = source === "claude" && wanted ? claudeAliasFor(models, wanted) : undefined;
  if (alias && !options?.preserveExact) return { options: models, active: alias, custom: false };
  // Nothing is wanted yet (a brand new session): the freshest model leads. An
  // id the send routes would refuse resolves the same way — naming the list's
  // head is a smaller lie than offering a model that cannot be sent.
  if (!wanted || !isSendable(wanted)) return { options: models, active: models[0]!, custom: false };
  // When preserving a concrete id on a fallback list (e.g. `claude-haiku-4-5`),
  // inherit the effort ladder from its tier alias so haiku keeps `efforts: []`
  // instead of offering unsupported `--effort` rungs.
  const template = options?.carriedModel ?? alias ?? null;
  const unknown: ModelInfo = {
    id: wanted,
    label: null,
    efforts: template ? (template.efforts ?? null) : null,
    defaultEffort: template ? (template.defaultEffort ?? null) : null,
  };
  return { options: [...models, unknown], active: unknown, custom: true };
}

/** What a composer asks [`resolveModel`] for: what is stored, unless it cannot be sent and the server named a model to start on. */
export function startingModel(stored: string | undefined, startModel: string | null | undefined): string | undefined {
  return stored && isSendable(stored) ? stored : (startModel ?? stored);
}

/**
 * The select value that opens the "type a model id" box rather than picking a
 * model. Two underscores each side because it shares a namespace with real
 * ids, and `__custom__` is not one the send routes would even accept.
 */
export const CUSTOM_MODEL = "__custom__";

/**
 * The id a typed custom model commits as, or null to leave the previous pick
 * alone.
 *
 * Empty is a cancel — backspacing the box clear is how someone changes their
 * mind — and so is anything the send routes would refuse (see [`isSendable`]):
 * committing it would store a model every later send is rejected for, which is
 * worse than the box having done nothing.
 */
export function commitCustomModel(raw: string): string | null {
  const id = raw.trim();
  return id !== "" && isSendable(id) ? id : null;
}

/**
 * What a model select offers: the list, the model in use when it is not on the
 * list, and the entry that opens the text box.
 *
 * `customId` is the id to mark as typed-in rather than published. It is
 * appended when the list does not already carry it — the composer's list does
 * (see [`resolveModel`]), a form holding a bare string does not — so the
 * current model is always one of the options and the select is never blank.
 */
export function modelOptions(
  models: ModelInfo[],
  customId: string | null,
  text: { custom: string; marker: string },
): { value: string; label: string }[] {
  const mark = (id: string, label: string) =>
    id === customId ? `${label} · ${text.marker}` : label;
  const items = models.map((m) => ({ value: m.id, label: mark(m.id, m.label ?? m.id) }));
  if (customId && !models.some((m) => m.id === customId)) {
    items.push({ value: customId, label: `${customId} · ${text.marker}` });
  }
  items.push({ value: CUSTOM_MODEL, label: text.custom });
  return items;
}

/**
 * The efforts a model accepts.
 *
 * `null` and `[]` are different answers and the difference is the whole point:
 * `null` is "this list says nothing about efforts" (a codex entry, or a model we
 * invented an entry for), which falls back to the CLI's whole ladder; `[]` is
 * the list stating that the model takes no `--effort` at all — claude-haiku and
 * claude-sonnet-4-5 refuse the flag outright. Treating the empty list as "said
 * nothing" is how the picker ends up offering five rungs for a model that
 * accepts none, which is exactly what the server-side ladder exists to prevent.
 */
export function effortsOf(model: ModelInfo | undefined, source: Source): string[] {
  if (isDynamicCatalogSource(source)) return model?.efforts ?? [];
  return model?.efforts ?? EFFORT_FALLBACK[source];
}

/**
 * The effort to run at when nothing usable is stored: what the model itself
 * names, else the middle of the ladder — which "medium" is on both CLIs, and
 * stays so however many rungs a future ladder grows.
 *
 * `null` when the model has no ladder: there is no rung to pick, and inventing
 * "medium" for it would send a flag the model refuses.
 */
export function defaultEffortOf(model: ModelInfo | undefined, options: string[]): string | null {
  if (options.length === 0) return null;
  const named = model?.defaultEffort;
  // A named default outside the ladder describes a flag that would be refused.
  if (named && options.includes(named)) return named;
  return options.includes("medium") ? "medium" : options[Math.floor(options.length / 2)]!;
}

/** Ids a drift verdict can be built from; `<synthetic>` and friends are not. */
const MODEL_ID = /^[a-z0-9][a-z0-9.:_-]*$/;

/**
 * A model id reduced to the segments that name it: `claude-opus-4-8[1m]` →
 * `["opus", "4", "8"]`. Null for anything that is not an id at all.
 *
 * Both `-` and `.` split, because the two CLIs disagree about which separates a
 * version: `claude-opus-5` and `gpt-5.5` name their generation the same way.
 */
function modelCore(id: string | null | undefined): string[] | null {
  if (!id) return null;
  // `claude --model claude-opus-4-8[1m]` asks for the long-context variant of a
  // model the transcript then reports without the marker: same model, and a
  // suffix that only ever describes the window is not a drift.
  let core = id.trim().toLowerCase().replace(/\[1m\]$/, "");
  // Bedrock/Vertex spell the same model with a routing prefix in front of it.
  const family = core.lastIndexOf("claude-");
  if (family >= 0) core = core.slice(family + "claude-".length);
  if (!MODEL_ID.test(core)) return null;
  const parts = core.split(/[-.]/).filter(Boolean);
  return parts.length > 0 ? parts : null;
}

/**
 * Is the session running something other than what was asked for?
 *
 * The badge this drives is an accusation — "the CLI quietly gave you a smaller
 * model" — so it is built to under-report rather than over-report. Anything it
 * cannot adjudicate is not a drift: a missing request, a missing reading, and
 * ids that are not ids (`<synthetic>`, which Claude Code writes as the model of
 * an entry it composed itself) all return false.
 *
 * Two ids are the same model when one's segments are a prefix of the other's,
 * because that is what asking for a tier means: `opus` is answered by
 * `claude-opus-5`, and `claude-opus-5` by `claude-opus-5-20260114`. A bare tier
 * word is matched anywhere in the other id rather than only at the front, so the
 * older `claude-3-5-sonnet-20241022` spelling still answers `sonnet`. What is
 * left is two ids that name different models at some segment they both have —
 * `opus-5` against `opus-4-8` — and that is a drift.
 */
export function modelDrift(
  requested: string | null | undefined,
  observed: string | null | undefined,
): boolean {
  const want = modelCore(requested);
  const got = modelCore(observed);
  if (!want || !got) return false;
  if (want.length === 1) return !got.includes(want[0]!);
  if (got.length === 1) return !want.includes(got[0]!);
  const [short, long] = want.length <= got.length ? [want, got] : [got, want];
  return !short.every((part, i) => long[i] === part);
}

/**
 * The stored request to judge a transcript reading against, or undefined when
 * the two cannot be ordered.
 *
 * A pick made after the last turn ran is intent, not a broken promise: the
 * window between changing the dropdown and sending the next message is exactly
 * when the session is legitimately running something else, and lighting a
 * warning there would make the badge fire on every model change. Same for a
 * reading with no timestamp — nothing can be said about which came first.
 */
export function judgeableRequest(
  requested: string | undefined,
  requestedAt: string | undefined,
  observedAt: string | null | undefined,
): string | undefined {
  if (!requested || !observedAt) return undefined;
  if (requestedAt && requestedAt >= observedAt) return undefined;
  return requested;
}

/**
 * The model a new composer of this CLI has stored: the synced default, else
 * this device's older pick, else none — what [`useComposerChoice`] starts
 * from before any login's list is in.
 */
export function useComposerDefaultModel(source: CliSource): string | null {
  const api = useApi();
  const machine = useMachine();
  const { data: prefs } = useQuery({
    queryKey: mq(machine, "composer-prefs"),
    queryFn: async () => (await api.GET("/api/composer-prefs")).data,
    staleTime: 5 * 60_000,
  });
  return prefs?.defaults[source]?.model ?? readMachineItem(localStorage, machine, `composer.model.${source}`) ?? null;
}

/**
 * Where a new composer's start runs when its account is left to the server,
 * and — with nothing (sendable) stored — the model it should send: the server
 * chooses the login and the model together (`useStartAccount` with
 * `chooseModel`), and that model goes to [`useComposerChoice`] as `startModel`.
 * With a model stored, the model is that one and the server only places it.
 * Either way the start, sent with the composer's model and no account, lands
 * on the login shown.
 */
export function useComposerStart(source: Source) {
  const cli: CliSource = source === "acp" ? "claude" : source;
  const stored = useComposerDefaultModel(cli);
  const named = stored && isSendable(stored) ? stored : null;
  // An ACP agent has no accounts: nothing to ask the server where a start would land.
  return useStartAccount(cli, named, !named, source !== "acp");
}

/**
 * Composer model/effort/permission, stored server-side so every device sees
 * the same choices. Pass a session id as `scope` to read/write that session's
 * entry; every write also refreshes the per-source default used for new
 * sessions. Values chosen before the server store existed are picked up from
 * localStorage until the first server-side write.
 *
 * `cliChoice` is what the session's own transcript says it last ran with.
 * It races against the stored pick: a pick made after the last turn is intent
 * not yet executed and wins; a transcript newer than the pick means the model
 * was changed elsewhere (e.g. /model in a terminal) and wins instead.
 *
 * `accountId` is the account whose credentials the run will use — null for the
 * local login. It only selects the *model list*: entitlements are per login, so
 * a picker fed the wrong account offers models the run cannot start and hides
 * ones it can. Every caller has to name it, because there is no safe default:
 * "whatever the server itself runs as" is precisely the wrong answer for a
 * session bound to an account.
 */
export function useComposerChoice(
  source: Source,
  scope?: string,
  cliChoice?: CliChoice | null,
  accountId?: string | null,
  /** The model to start on when none (sendable) is stored: the one the server paired with the login shown ([`useComposerStart`]). */
  startModel?: string | null,
  /** An ACP session's agent, by id: whose models, efforts and permission modes are offered. */
  acpAgent?: string | null,
  /**
   * An ACP session's Turbo as its process runs it now (`resident.turbo`): what
   * the composer shows, rather than the transcript's last `config` record,
   * which a long session leaves far behind. Absent when no process runs.
   */
  liveTurbo?: TurboLive | null,
  /** Live process phase, so an idle Turbo toggle can show "restarting agent…" immediately. */
  residentPhase?: components["schemas"]["ResidentPhase"] | null,
  /** False while the initial account resolution is still loading, so mount does not look like an account switch. */
  accountReady = true,
) {
  const { t } = useTranslation();
  const api = useApi();
  const machine = useMachine();
  const queryClient = useQueryClient();
  const prefsKey = scope ? `${source}/${scope}` : null;
  const permSave = usePermissionSave({ source, scope, liveTurbo, residentPhase });
  // Hooks below that only apply to built-in CLIs still run, as hooks must,
  // against a stand-in `CliSource` that ACP branches ignore.
  const acp = source === "acp";
  const dynamic = isDynamicCatalogSource(source);
  const cli: StaticCliSource = isDynamicCatalogSource(source) ? "codex" : source;

  const { data: prefs, isPending: prefsPending, refetch: refetchPrefs } = useQuery({
    queryKey: mq(machine, "composer-prefs"),
    queryFn: async () => (await api.GET("/api/composer-prefs")).data,
    // Written through this cache by the one control that changes it. The other
    // writer is the server's own pin for a session started with a permission;
    // the missing-row effect below fetches that when it matters.
    staleTime: 5 * 60_000,
  });

  const save = useMutation({
    mutationFn: async (patch: ComposerChoice) => {
      const res = scope
        ? await api.PUT("/api/composer-prefs/{source}/{id}", {
            params: { path: { source, id: scope } },
            body: patch,
          })
        : await api.PUT("/api/composer-prefs/{source}", {
            params: { path: { source } },
            body: patch,
          });
      return res.data;
    },
    onMutate: (patch) => {
      // Optimistic: selects reflect the pick immediately. The stamp goes in with
      // it because the pick is only newer than the transcript if it is dated:
      // keeping the previous entry's `updatedAt` for the length of the round
      // trip makes a just-made pick look older than the last turn, which snaps
      // the select back to the running model and flashes the drift badge.
      const stamped = { ...patch, updatedAt: new Date().toISOString() };
      // Turbo is never a default, as the server keeps it: every ACP agent
      // offers it, and they share one.
      const { permission: _neverDefault, ...withoutPermission } = stamped;
      const forDefault = stamped.permission === TURBO_PERMISSION ? withoutPermission : stamped;
      queryClient.setQueryData<ComposerPrefs>(mq(machine, "composer-prefs"), (old) => {
        const doc = old ?? { defaults: {}, sessions: {} };
        return {
          defaults: { ...doc.defaults, [source]: { ...doc.defaults[source], ...forDefault } },
          sessions: prefsKey
            ? { ...doc.sessions, [prefsKey]: { ...doc.sessions[prefsKey], ...stamped } }
            : doc.sessions,
        };
      });
      if (scope) {
        queryClient.setQueryData<ComposerChoice>(mq(machine, "composer-prefs-session", source, scope), (old) => ({
          ...old,
          ...stamped,
        }));
      }
    },
    onSuccess: (doc) => {
      if (doc) {
        queryClient.setQueryData(mq(machine, "composer-prefs"), doc);
        if (scope && prefsKey && doc.sessions[prefsKey]) {
          queryClient.setQueryData(mq(machine, "composer-prefs-session", source, scope), doc.sessions[prefsKey]);
        }
      }
    },
  });

  const bulkEntry = prefsKey ? prefs?.sessions[prefsKey] : undefined;
  const sourceDefault = prefs?.defaults[source];
  // The bulk `GET /api/composer-prefs` snapshot is capped at the newest 300
  // sessions and can also predate a freshly started/scheduled session's row.
  // When this session is absent from the bulk cache, fetch its single row
  // directly from `GET /api/composer-prefs/{source}/{id}` so older sessions
  // (>300) still display and send their persisted model/effort/permission
  // instead of falling back to defaults and overwriting server state.
  // Falls back to refetching the bulk snapshot if talking to an older server
  // without the single-session GET endpoint.
  const { data: singleEntry, isLoading: singleLoading, refetch: refetchSingleEntry } = useQuery({
    queryKey: mq(machine, "composer-prefs-session", source, scope ?? ""),
    queryFn: async (): Promise<ComposerChoice> => {
      const res = await api.GET("/api/composer-prefs/{source}/{id}", {
        params: { path: { source, id: scope! } },
      });
      if (res.data) {
        return res.data;
      }
      const bulk = (await api.GET("/api/composer-prefs")).data;
      if (bulk) {
        queryClient.setQueryData(mq(machine, "composer-prefs"), bulk);
        return prefsKey ? (bulk.sessions[prefsKey] ?? {}) : {};
      }
      return {};
    },
    enabled: !!scope && prefs !== undefined && bulkEntry === undefined,
    staleTime: 5 * 60_000,
  });
  const entry = bulkEntry ?? singleEntry;
  // Until then `activePermission` is a stand-in: not to be said to be the session's.
  const permissionLoading = prefsPending || singleLoading;
  // Turbo, as the session's process runs it when one does; else as the
  // transcript last said.
  const turboOn = liveTurbo ? liveTurbo.on : cliChoice?.permission === TURBO_PERMISSION;
  // The agent would not start with its flag: the server put the session's
  // pick back to the mode it runs in, which this cache has not seen yet.
  const turboFellBack = !!scope && liveTurbo?.unavailable === true;
  useEffect(() => {
    if (!turboFellBack) return;
    void refetchPrefs();
    if (bulkEntry === undefined) void refetchSingleEntry();
  }, [turboFellBack, bulkEntry, refetchPrefs, refetchSingleEntry]);
  // Turbo picked on the new-session screen (no `scope`): this screen's own.
  const [turboHere, setTurboHere] = useState(false);
  const cliIsFresher = !!cliChoice?.at && (!entry?.updatedAt || cliChoice.at > entry.updatedAt);
  const pick = (field: "model" | "effort"): string | undefined => {
    const actual = cliChoice?.[field] ?? null;
    if (actual && (cliIsFresher || entry?.[field] === undefined)) return actual;
    return entry?.[field] ?? sourceDefault?.[field];
  };

  // Codex has one config root and no account to pick, so its key stays
  // account-free: sending a meaningless id would split one cache entry in two.
  const modelAccount = source === "claude" || source === "agy" ? (accountId ?? null) : null;
  // Every ACP agent publishes its own list; with no agent named there is none.
  const modelAgent = acp ? (acpAgent ?? null) : null;
  const { data: modelData, isError: modelsFailed } = useQuery({
    // The account is in the key, not just the query: two accounts publish two
    // lists, and one served out of the other's entry is the bug this fixes.
    // The same goes for two ACP agents.
    queryKey: mq(machine, "models", source, acp ? modelAgent : modelAccount),
    queryFn: async () =>
      (await api.GET("/api/models", {
        params: {
          query: {
            source,
            ...(modelAccount ? { accountId: modelAccount } : {}),
            ...(modelAgent ? { acpAgent: modelAgent } : {}),
          },
        },
      })).data,
    staleTime: 5 * 60_000,
    enabled: !acp || modelAgent !== null,
  });
  // An ACP/Antigravity agent's list is the agent's own (its `model` option);
  // there is no static guess to fall back on. For Claude on a fallback list
  // (e.g. a self-hosted gateway that publishes no model list), offer "Claude
  // Code's own default" (omits `--model`) as the default when nothing was
  // promoted or explicitly picked, instead of guessing `fable (latest)`.
  const rawCatalog = modelData?.models.length ? modelData.models : dynamic ? [] : MODEL_FALLBACK[cli];
  const modelSource: components["schemas"]["ModelListSource"] | "pending" = modelData
    ? modelData.source
    : modelsFailed
      ? "fallback"
      : "pending";
  const ownDefaultOption = useMemo(
    () => claudeDefaultModelOption(t("Claude Code's own default")),
    [t],
  );
  const catalog = useMemo(() => {
    if (source !== "claude" || modelSource !== "fallback") return rawCatalog;
    return isStaticFallbackCatalog(rawCatalog)
      ? [ownDefaultOption, ...rawCatalog]
      : [...rawCatalog, ownDefaultOption];
  }, [source, modelSource, rawCatalog, ownDefaultOption]);
  const accountSlotKey = `${machine}:${source}:${acp ? (modelAgent ?? "") : (modelAccount ?? "__local__")}`;
  const [ownDefaultForSlot, setOwnDefaultForSlot] = useState<string | null>(null);
  const ownDefaultSelected = source === "claude" && modelSource === "fallback" && ownDefaultForSlot === accountSlotKey;
  const {
    models,
    activeModel,
    modelIsCustom,
    modelIsCarried,
    modelsAreFallback,
    modelChange,
    dismissModelChange,
    markUserPick,
  } = useAccountModelContinuity({
    machine,
    source,
    agentKey: acp ? `acp:${modelAgent ?? ""}` : source,
    accountKey: acp ? "" : (modelAccount ?? "__local__"),
    accountReady: accountReady && !prefsPending && !singleLoading,
    catalog,
    modelSource,
    wanted: ownDefaultSelected ? "" : (dynamic ? pick("model") : startingModel(pick("model"), startModel)),
    dynamic,
    cli,
    resolve: resolveModel,
  });
  const effortOptions = effortsOf(activeModel, source);
  const storedEffort = pick("effort") ?? "";
  // Null for a model with no ladder, and for a stored rung the current model
  // does not accept: the effort follows the model rather than outliving it.
  const activeEffort: string | null = effortOptions.includes(storedEffort)
    ? storedEffort
    : defaultEffortOf(activeModel, effortOptions);
  // The one field an existing session never inherits from the source default:
  const pickModel = (id: string) => {
    markUserPick(id);
    if (id === "") {
      setOwnDefaultForSlot(accountSlotKey);
      return;
    }
    setOwnDefaultForSlot(null);
    const next = models.find((m) => m.id === id);
    const opts = effortsOf(next, source);
    const patch: ComposerChoice = { model: id };
    const carried = activeEffort ?? storedEffort;
    const converged = opts.includes(carried) ? null : defaultEffortOf(next, opts);
    if (converged) patch.effort = converged;
    save.mutate(patch);
  };
  const setEffort = (v: string) => save.mutate({ effort: v });

  if (dynamic) {
    const acpPermissionOptions = (modelData?.permissions ?? []).map((p) => ({
      value: p.id,
      label: p.label || p.id,
      ...(p.description ? { hint: p.description, about: p.description } : {}),
      ...(p.dangerous ? { danger: true } : {}),
    }));
    const resolvedPermission = resolveAcpPermission({
      existing: !!scope,
      stored: permSave.picked ?? entry?.permission,
      observed: cliChoice?.permission,
      sourceDefault: permSave.picked ?? sourceDefault?.permission,
      options: acpPermissionOptions,
      defaultPermission: modelData?.defaultPermission,
    });
    const acpActivePermission =
      !scope && turboHere && acpPermissionOptions.some((o) => o.value === TURBO_PERMISSION) ? TURBO_PERMISSION : resolvedPermission;
    const pickAcpPermission = (v: string) => {
      if (!scope) {
        setTurboHere(v === TURBO_PERMISSION);
        if (v === TURBO_PERMISSION) return;
      }
      permSave.save(v);
    };
    return {
      models,
      activeModel,
      customModel: null,
      effortOptions: models.length ? effortOptions : [],
      activeEffort: models.length ? activeEffort : null,
      modelsAreFallback: false,
      modelsHidden: modelData?.hidden ?? 0,
      modelChange,
      dismissModelChange,
      pickModel: models.length ? pickModel : () => {},
      setEffort,
      permissionOptions: acpPermissionOptions,
      activePermission: acpActivePermission,
      setPermission: acpPermissionOptions.length ? pickAcpPermission : () => {},
      setSessionPermission: (v: string) => permSave.save(v, true),
      permissionLoading,
      ...permSave.outcome(acpActivePermission),
      turboStillOn: !!scope && turboOn && acpActivePermission !== TURBO_PERMISSION,
      turboPending: !!scope && !turboOn && !turboFellBack && acpActivePermission === TURBO_PERMISSION && (liveTurbo ? true : !!cliChoice),
      turboUnavailable: turboFellBack,
      turboRestarting: permSave.turboRestarting,
    };
  }

  const activePermission = resolvePermission({
    existing: !!scope,
    stored: permSave.picked ?? entry?.permission,
    observed: cliChoice?.permission,
    sourceDefault: permSave.picked ?? sourceDefault?.permission,
    cli,
  });
  return {
    models,
    activeModel,
    customModel: modelIsCustom && !modelIsCarried ? activeModel.id : null,
    effortOptions,
    activeEffort,
    modelsAreFallback,
    modelsHidden: 0,
    modelChange,
    dismissModelChange,
    pickModel,
    setEffort,
    permissionOptions: PERMISSION_OPTIONS[cli].map((p) => ({ value: p, label: p })),
    activePermission,
    setPermission: (v: string) => permSave.save(v),
    /** For this session alone: what a new one starts with stays. */
    setSessionPermission: (v: string) => permSave.save(v, true),
    permissionLoading,
    ...permSave.outcome(activePermission),
    turboStillOn: false,
    turboPending: false,
    turboUnavailable: false,
    turboRestarting: false,
  };
}

/**
 * A model picker that can also be typed into.
 *
 * The lists the CLIs publish are not the set of models a run may ask for: an
 * account pointed at a self-hosted endpoint answers to whatever name that
 * endpoint gave its weights, and a fixed menu is a picker that cannot reach it
 * at all. So the last entry opens a box, and what is typed there becomes the
 * active id — stored, sent and shown exactly like a listed one.
 */
export function ModelSelect({
  models,
  value,
  customId,
  onChange,
  ghost = false,
  className,
  leading,
  allowCustom = true,
  icon = ghost ? CpuIcon : undefined,
}: {
  models: ModelInfo[];
  /** The active id; `""` selects `leading`, where a form offers one. */
  value: string;
  /** The active id when it is typed-in rather than listed; null otherwise. */
  customId: string | null;
  onChange: (id: string) => void;
  ghost?: boolean;
  /** Overrides the bordered select's own sizing, for a form that sets its own. */
  className?: string;
  /** An entry before the models, e.g. a form's "CLI default". */
  leading?: { value: string; label: string };
  /** Offer the box a model id can be typed into; off for an agent that takes only what it lists. */
  allowCustom?: boolean;
  /** Optional leading icon on the closed trigger; defaults to `CpuIcon` in ghost toolbar mode (`null` hides it). */
  icon?: IconComponent | null;
}) {
  const { t } = useTranslation();
  // Null while the box is closed; the draft while it is open, which is why ""
  // has to be a state of its own rather than "not typing".
  const [draft, setDraft] = useState<string | null>(null);
  // Enter commits and then unmounts the input, and a blur on the way out would
  // otherwise commit the same text a second time.
  const settled = useRef(false);
  // Focused a task after the box mounts rather than with `autoFocus`: the list
  // the box is opened from hands focus back to its trigger as it closes, just
  // after this commit, and would take it off the box (whose blur commits it).
  const box = useRef<HTMLInputElement>(null);
  const editing = draft !== null;
  useEffect(() => {
    if (!editing) return;
    const timer = setTimeout(() => box.current?.focus(), 0);
    return () => clearTimeout(timer);
  }, [editing]);

  const finish = (raw: string | null) => {
    if (settled.current) return;
    settled.current = true;
    setDraft(null);
    const id = raw === null ? null : commitCustomModel(raw);
    // A cancel, an unsendable id and re-typing the current one all leave the
    // previous pick exactly where it was.
    if (id && id !== value) onChange(id);
  };

  if (draft !== null) {
    return (
      <input
        ref={box}
        value={draft}
        onChange={(e) => setDraft(e.target.value)}
        onKeyDown={(e) => {
          if ((e.key !== "Enter" && e.key !== "Escape") || isImeKeydown(e)) return;
          e.preventDefault();
          finish(e.key === "Enter" ? draft : null);
        }}
        onBlur={() => finish(draft)}
        autoComplete="off"
        spellCheck={false}
        data-custom-model-input=""
        aria-label={t("custom model id")}
        placeholder="GLM-4.6 / claude-opus-5 …"
        className={cn(
          "min-w-0 rounded-sm border border-fg bg-bg px-1.5 font-mono text-2xs text-fg placeholder:text-faint focus:outline-none",
          ghost ? "h-6 w-36 min-w-24 max-w-full shrink" : "h-5.5 w-44",
          className,
        )}
      />
    );
  }

  const listed = modelOptions(models, customId, { custom: t("custom…"), marker: t("custom") });
  const options = allowCustom ? listed : listed.filter((option) => option.value !== CUSTOM_MODEL);
  return (
    <ComposerSelect
      ghost={ghost}
      className={cn(className, ghost && "min-w-11 overflow-hidden")}
      label={t("model")}
      icon={icon ?? undefined}
      value={value}
      options={leading ? [leading, ...options] : options}
      onChange={(next) => {
        if (next !== CUSTOM_MODEL) {
          onChange(next);
          return;
        }
        // Opens on the id in use, so a custom model is edited rather than
        // retyped; a listed one starts empty because its name is already there.
        settled.current = false;
        setDraft(customId ?? "");
      }}
    />
  );
}

/** The composer's own pickers: independent model and effort chips, optional account, and optional permission. */
export function ComposerChoiceChips({
  source, choice, permission = true, hideModelIcon = false, account,
}: {
  source: Source;
  choice: ReturnType<typeof useComposerChoice>;
  permission?: boolean;
  hideModelIcon?: boolean;
  account?: ReactNode;
}) {
  const dynamic = isDynamicCatalogSource(source);
  const showPermission = permission && choice.permissionOptions.length > 0;
  if (dynamic && choice.models.length === 0 && !showPermission) {
    return choice.modelsHidden > 0 ? <ModelSourceHint fallback={false} hidden={choice.modelsHidden} /> : null;
  }
  return (
    <>
      {(!dynamic || choice.models.length > 0) && (
        <ComposerModelChip
          source={source}
          models={choice.models}
          value={choice.activeModel.id}
          customId={choice.customModel}
          onChange={choice.pickModel}
          allowCustom={!dynamic}
          hideIcon={hideModelIcon}
        />
      )}
      <ModelSourceHint
        fallback={choice.modelsAreFallback}
        hidden={choice.modelsHidden}
        isDefault={source === "claude" && !choice.activeModel.id}
      />
      {choice.activeEffort !== null && choice.effortOptions.length > 0 && (
        <ComposerEffortChip value={choice.activeEffort} options={choice.effortOptions} onChange={choice.setEffort} />
      )}
      {account}
      {showPermission && <ComposerPermissionChip source={source} choice={choice} />}
    </>
  );
}

/**
 * The session is running a different model than the one it was asked for.
 *
 * Permanent rather than transient, and in the header rather than the transcript,
 * because a silent downgrade is a property of the session as it stands: the
 * answers are coming back from a smaller model for as long as it lasts, and a
 * notice that scrolled away with the turn it happened on is one the reader has
 * already lost by the time they wonder why the agent got worse.
 *
 * It reads the same two facts the composer's own race resolution does, so the
 * badge and the model select can never disagree: what the stored pick asked for,
 * and what the transcript says actually ran. Every ambiguity resolves to no
 * badge — see [`modelDrift`] and [`judgeableRequest`].
 *
 * A bare mark rather than the model's name: the header is two lines on a phone
 * and a model id is long enough to spend one of them by itself. The names are
 * what the reader wants *once*, on the hover or tap that asks.
 */
export function ModelDriftBadge({
  source,
  id,
  cliChoice,
}: {
  source: Source;
  id: string;
  cliChoice?: CliChoice | null;
}) {
  const api = useApi();
  const machine = useMachine();
  const { t } = useTranslation();
  const { data: prefs } = useQuery({
    queryKey: mq(machine, "composer-prefs"),
    queryFn: async () => (await api.GET("/api/composer-prefs")).data,
    // Written through this cache by the one control that changes it, so the
    // only thing a refetch can bring is another device's choice — not worth a
    // request on every session switch.
    staleTime: 5 * 60_000,
  });

  const entry = prefs?.sessions[`${source}/${id}`];
  // The session's own pick when it has one, else the per-source default this
  // session would have been started with. Taken as a whole entry so the model
  // and the stamp that dates it always come from the same place.
  const stored = entry?.model ? entry : prefs?.defaults[source];
  const requested = judgeableRequest(stored?.model, stored?.updatedAt, cliChoice?.at);
  const observed = cliChoice?.model ?? null;
  if (!modelDrift(requested, observed)) return null;
  const said = t("requested {{requested}}, actually running {{observed}}", { requested, observed });
  return (
    <Popover>
      <PopoverTrigger
        openOnHover
        delay={150}
        data-signal="warn"
        // No `title`: the popover is the tooltip, and a native one on the same
        // hover would say the same sentence twice.
        aria-label={said}
        className="flex size-5 shrink-0 items-center justify-center rounded-sm bg-warn/15 text-warn-fg hover:bg-warn/25 pointer-coarse:size-9"
      >
        <WarningIcon className="size-3 shrink-0" />
      </PopoverTrigger>
      <PopoverContent side="bottom" className="w-64 max-w-[calc(100vw-2rem)]">
        <div className="flex flex-col gap-1 font-mono text-2xs leading-4">
          <span data-signal="warn" className="text-warn-fg">{t("model downgraded")}</span>
          <span className="break-all text-muted">{said}</span>
        </div>
      </PopoverContent>
    </Popover>
  );
}

/**
 * Tiny fuel gauges with the percentage left for this session's quota windows,
 * right in the composer toolbar — the bound account's for a managed claude
 * session, the CLI's own otherwise. Hover (or tap) opens an overview of every
 * account's usage instead of leaving the session.
 */
/**
 * `resting · session limit · resumes 02:30`, one line per active rest on the
 * account this session runs under. Nothing for the local login, or for an
 * account that is not resting.
 */
function BoundAccountRest({ accountId }: { accountId: string | null | undefined }) {
  const { t } = useTranslation();
  const { data } = useAccounts();
  if (!accountId) return null;
  const rests = activeRests(data?.accounts.find((a) => a.id === accountId));
  if (rests.length === 0) return null;
  return (
    <div className="mb-0.5 flex flex-col gap-0.5">
      {rests.map((rest) => (
        <div
          key={`${rest.scope} ${rest.class}`}
          className={cn("truncate rounded px-1 font-mono text-[10px] leading-4", restTone(rest.class))}
          title={restTitle(rest, t)}
        >
          {t("resting")} · {restChipText(rest, t)}
        </div>
      ))}
    </div>
  );
}

/** Shared quota snapshot + loading state for both inline ComposerQuota and the tray top bar. */
export function useComposerQuotaState(source: Source, accountId?: string | null) {
  const { t } = useTranslation();
  const { data, isLoading } = useQuota();
  const localSupport = useLocalAccountSupport();
  const allowLegacy = localSupport.ready && !localSupport.supported;
  if (source === "acp") return { data: null, loading: false };

  const accounts: AccountQuota[] = (data?.accounts ?? []).filter((a) => (a.provider ?? "claude") === source);
  const active = accountId ? (accounts.find((a) => a.id === accountId) ?? null) : (accounts.find((a) => a.kind === "local") ?? null);
  const hasLocalInAccounts = accounts.some((a) => a.kind === "local");
  const legacyCodex = allowLegacy && source === "codex" && !hasLocalInAccounts ? data?.codex : null;
  const legacyLocal = !allowLegacy || source === "codex" || hasLocalInAccounts ? null : PROVIDER_SPEC[source].localQuota(data);
  const gaugeWindows = activeWindows(active ? active.windows : legacyCodex ? legacyCodex.windows : legacyLocal?.windows);
  const isBlocked = active?.blocked === true || legacyCodex?.blocked === true;

  if (source === "codex" ? gaugeWindows.length === 0 && !isBlocked : gaugeWindows.length === 0 && accounts.length === 0) {
    const hasLegacyCandidate = source === "codex" ? Boolean(data?.codex) : Boolean(PROVIDER_SPEC[source].localQuota(data));
    return { data: null, loading: isLoading || (!localSupport.ready && hasLegacyCandidate) };
  }

  const gaugeDoubt = quotaDoubtLabel(activeQuotaDoubt({ active, legacyCodex, legacyLocal }), t);

  return { data: { source, accountId, accounts, active, legacyCodex, legacyLocal, gaugeWindows, isBlocked, gaugeDoubt }, loading: false };
}

export const useComposerQuotaData = (source: Source, accountId?: string | null) => useComposerQuotaState(source, accountId).data;

export type ComposerQuotaData = NonNullable<ReturnType<typeof useComposerQuotaData>>;

/** Pure quota overview body, reusable inside any popover without nesting popovers. */
export function ComposerQuotaPanel({ quota }: { quota: ComposerQuotaData }) {
  if (quota.legacyCodex) {
    return (
      <QuotaBlock
        provider="codex" title={quota.legacyCodex.plan ?? "codex"} windows={quota.legacyCodex.windows} current
        updatedAt={quota.legacyCodex.updatedAt} source={quota.legacyCodex.source} blocked={quota.legacyCodex.blocked}
        notice={<BoundAccountRest accountId={quota.accountId} />}
      />
    );
  }
  return (
    <ClaudeQuotaOverview
      provider={quota.source} local={quota.legacyLocal} accounts={quota.accounts}
      accountId={quota.active?.id ?? quota.accountId}
      activeNotice={quota.active?.id || quota.accountId ? <BoundAccountRest accountId={quota.active?.id ?? quota.accountId} /> : undefined}
    />
  );
}

/** Pure quota trigger + popover view consuming already-lifted `quota` data (avoids duplicate subscriptions). */
export function ComposerQuotaView({ quota }: { quota: ComposerQuotaData }) {
  const { t } = useTranslation();
  const { gaugeWindows, isBlocked, gaugeDoubt, legacyCodex } = quota;
  return (
    <Popover>
      <PopoverTrigger
        openOnHover delay={150} aria-label={quotaGaugesAriaLabel(gaugeWindows, t)}
        className="flex h-7 shrink-0 cursor-pointer items-center gap-1.5 rounded-sm px-1.5 hover:bg-hover"
      >
        {gaugeWindows.length > 0 ? (
          <>
            <QuotaGauges windows={gaugeWindows} showIcons />
            {isBlocked && <span data-signal="failed" className="font-mono text-[9px] leading-none text-danger" title={t("blocked")}>!</span>}
            {gaugeDoubt && <span data-signal="warn" className="font-mono text-[9px] leading-none text-warn-fg" title={gaugeDoubt}>~</span>}
          </>
        ) : (
          <span className="font-mono text-[9px] leading-none text-faint">{t("no current data")}</span>
        )}
      </PopoverTrigger>
      <PopoverContent className={legacyCodex ? "w-64 max-w-[calc(100vw-2rem)]" : "max-h-[60vh] w-80 max-w-[calc(100vw-2rem)] overflow-y-auto p-2"}>
        <ComposerQuotaPanel quota={quota} />
      </PopoverContent>
    </Popover>
  );
}

function ActiveComposerQuota({ source, accountId }: { source: Source; accountId?: string | null }) {
  const quota = useComposerQuotaData(source, accountId);
  return quota ? <ComposerQuotaView quota={quota} /> : null;
}

export function ComposerQuota({ source, accountId }: { source: Source; accountId?: string | null }) {
  if (source === "acp") return null;
  return <ActiveComposerQuota source={source} accountId={accountId} />;
}

export { ChecklistChip, ContextRing } from "./composer-status";

const pendingAutoGrow = new WeakMap<HTMLTextAreaElement, number>();

/** Whether the browser supports CSS `field-sizing: content` for zero-JS textarea auto-grow. */
export function supportsFieldSizing(): boolean {
  return (
    typeof CSS !== "undefined" &&
    typeof CSS.supports === "function" &&
    CSS.supports("field-sizing", "content")
  );
}

/**
 * Grow a textarea with its content; the element's CSS max-height caps it.
 *
 * Textareas marked with `data-field-sizing="content"` let browsers supporting
 * CSS `field-sizing: content` size them natively with zero JS reflows. Other
 * browsers coalesce `scrollHeight` measurement to at most once per animation
 * frame per element.
 */
export function autoGrowTextarea(el: HTMLTextAreaElement | null): void {
  if (!el) return;
  if (el.dataset.fieldSizing === "content" && supportsFieldSizing()) return;
  if (pendingAutoGrow.has(el)) return;
  const measure = () => {
    pendingAutoGrow.delete(el);
    if (!el.isConnected) return;
    el.style.height = "auto";
    el.style.height = `${el.scrollHeight + 2}px`;
  };
  if (typeof requestAnimationFrame === "function") {
    const id = requestAnimationFrame(measure);
    pendingAutoGrow.set(el, id);
  } else {
    measure();
  }
}

/** Cancel any pending rAF auto-grow measurement for an unmounting textarea. */
export function cancelAutoGrowTextarea(el: HTMLTextAreaElement | null): void {
  if (!el) return;
  const id = pendingAutoGrow.get(el);
  if (id === undefined) return;
  pendingAutoGrow.delete(el);
  if (typeof cancelAnimationFrame === "function") cancelAnimationFrame(id);
}

/**
 * A bare string is its own label; the object form separates the two, and may
 * say what picking it means: in a few words muted after the label in the list
 * (`hint`), and in full as its tooltip (`about`, else the hint).
 */
export type ComposerOption = string | { value: string; label: string; glyph?: Glyph; hint?: string; about?: string };

type ComposerSelectProps = {
  value: string;
  options: ComposerOption[];
  onChange: (v: string) => void;
  danger?: boolean;
  /** Borderless toolbar style with a drawn chevron, for inside the composer card. */
  ghost?: boolean;
  /** Overrides the trigger's own sizing or typography. */
  className?: string;
  /** Optional class override for the value span inside the closed trigger. */
  valueClassName?: string;
  /** Optional class override for the trailing chevron icon. */
  iconClassName?: string;
  /** What the control picks, for screen readers and the tooltip; a form's `<label>` can name it instead. */
  label?: string;
  /** Optional explicit aria-label override (defaults to `label`). */
  ariaLabel?: string;
  /** Optional explicit title override (defaults to `label` + active hint/about). */
  title?: string;
  /** Said after the label in the tooltip, in place of what the picked option means. */
  note?: string;
  /** Overrides the open list's own sizing, for options that say more than a name. */
  listClassName?: string;
  /** Lets a hint run onto another line where the list is too narrow for it,
   * for hints that have to be read whole on a screen with no tooltip. */
  wrapHints?: boolean;
  /** Optional leading Phosphor icon rendered before the value on the closed trigger. */
  icon?: IconComponent;
  /** Optional status dot rendered after the value on the closed trigger. */
  indicator?: ReactNode;
};

export function ComposerSelect({ options, onChange, ...rest }: ComposerSelectProps) {
  // Stable items and handler, so typing in the composer (which redraws the
  // whole toolbar) does not redraw every select in it.
  const items = useStableOptions(options.map((o) => (typeof o === "string" ? { value: o, label: o } : o)));
  const pick = useLatest(onChange);
  return <ComposerSelectView {...rest} items={items} onChange={pick} />;
}

const ComposerSelectView = memo(function ComposerSelectView({
  value,
  items,
  onChange,
  danger = false,
  ghost = false,
  className,
  valueClassName,
  iconClassName,
  label,
  ariaLabel,
  title,
  note,
  listClassName,
  wrapHints = false,
  icon: Icon,
  indicator,
}: Omit<ComposerSelectProps, "options"> & { items: readonly { value: string; label: string; glyph?: Glyph; hint?: string; about?: string }[] }) {
  const active = items.find((o) => o.value === value);
  const activeAbout = note ?? active?.about ?? active?.hint;
  return (
    <Select
      value={value}
      items={items}
      onValueChange={(next) => {
        if (next !== null && next !== value) onChange(next);
      }}
    >
      <SelectTrigger
        variant={ghost ? "chip" : "field"}
        aria-label={ariaLabel ?? label}
        title={title ?? (label && activeAbout ? `${label}: ${activeAbout}` : label)}
        data-signal={danger ? "danger" : undefined}
        iconClassName={cn(danger && "text-danger", iconClassName)}
        className={
          ghost
            ? cn(
                "data-[popup-open]:bg-selected",
                danger && "bg-danger/10 text-danger hover:bg-danger/10 hover:text-danger data-[popup-open]:bg-danger/10 data-[popup-open]:text-danger",
                className,
              )
            : cn(
                "h-5.5 w-auto px-1",
                danger ? "border-danger/50 text-danger" : "text-muted hover:text-fg data-[popup-open]:text-fg",
                className,
              )
        }
      >
        {Icon && <Icon aria-hidden="true" className={cn("size-3.5 shrink-0", danger ? "text-danger" : "text-faint")} />}
        {/* Wide enough for a dated model id (`claude-haiku-4-5-20251001`), which
            is the longest thing this control has to say. The cap keeps one long
            value from stretching the row: with `shrinkLeft` (existing sessions)
            the model chip truncates before the right group wraps as a unit,
            while unwrapped toolbars (new sessions, or `< 18rem` panes) wrap
            instead of scrolling. */}
        <SelectValue className={cn(ghost && "max-w-48", valueClassName)}>{glyphValue(items)}</SelectValue>
        {indicator}
      </SelectTrigger>
      {/* Anchored to the chip like every select: a chip at the bottom of the
          composer opens upward, over the message box. */}
      <SelectContent variant={ghost ? "chip" : "field"} className={listClassName}>
        {items.map((o) => (
          <SelectItem
            key={o.value}
            value={o.value}
            title={wrapHints && o.hint && (!o.about || o.about === o.hint) ? undefined : (o.about ?? o.hint)}
            multiline={wrapHints && Boolean(o.hint)}
          >
            <OptionLabel label={o.label} glyph={o.glyph} />
            {/* One line, as every row is: cut short where the list is too
                narrow for it, and whole in the tooltip — unless it wraps onto
                its own line below the option name. */}
            {o.hint && (
              <span
                data-option-hint=""
                className={
                  wrapHints
                    ? "mt-0.5 block font-sans text-2xs font-normal leading-4 whitespace-normal text-muted"
                    : "ml-2 font-normal text-muted"
                }
              >
                {o.hint}
              </span>
            )}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
});
