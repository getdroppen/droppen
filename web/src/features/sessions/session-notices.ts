import type { TFunction } from "i18next";

const SKIPPED_PERMISSION_SUPPORTS =
  /^Skipped saved permission mode "(.+)" on resume because (.+) no longer supports it\.$/;
const SKIPPED_PERMISSION_OFFERS =
  /^Skipped saved permission mode "(.+)" on resume because (.+) no longer offers it\.$/;
const SKIPPED_MODEL_OFFERS =
  /^Skipped saved model "(.+)" on resume because (.+) no longer offers it\.$/;
const SKIPPED_EFFORT =
  /^Skipped saved effort "(.+)" on resume because (.+) does not support it for the active model\.$/;
const SKIPPED_TURBO =
  /^Skipped saved Turbo mode on resume because (.+) does not support Turbo\.$/;
const UNVERIFIED_SETTINGS =
  /^Could not verify saved settings for (.+) on resume; starting with the agent's defaults\.$/;
const STARTUP_CHILD_CEILING =
  /^Stopped idle agent after waiting (.+) for startup child processes \((.+)\)\.$/;

const WAIT_MINUTES = /^(\d+) minutes?$/;
const WAIT_SECONDS = /^(\d+) seconds?$/;
const WAIT_MS = /^(\d+)ms$/;

function formatNoticeWait(raw: string, t: TFunction): string {
  let m = WAIT_MINUTES.exec(raw);
  if (m) {
    const n = Number(m[1]);
    return n === 1 ? t("1 minute") : t("{{n}} minutes", { n });
  }
  m = WAIT_SECONDS.exec(raw);
  if (m) {
    const n = Number(m[1]);
    return n === 1 ? t("1 second") : t("{{n}} seconds", { n });
  }
  m = WAIT_MS.exec(raw);
  if (m) {
    return t("{{n}}ms", { n: Number(m[1]) });
  }
  return raw;
}

/**
 * Translate known server-emitted session notices into the active UI locale
 * while preserving unknown notices verbatim.
 */
export function formatSessionNotice(raw: string, t: TFunction): string {
  let match = SKIPPED_PERMISSION_SUPPORTS.exec(raw);
  if (match) {
    return t("Skipped saved permission mode \"{{mode}}\" on resume because {{agent}} no longer supports it.", {
      mode: match[1],
      agent: match[2],
    });
  }
  match = SKIPPED_PERMISSION_OFFERS.exec(raw);
  if (match) {
    return t("Skipped saved permission mode \"{{mode}}\" on resume because {{agent}} no longer offers it.", {
      mode: match[1],
      agent: match[2],
    });
  }
  match = SKIPPED_MODEL_OFFERS.exec(raw);
  if (match) {
    return t("Skipped saved model \"{{model}}\" on resume because {{agent}} no longer offers it.", {
      model: match[1],
      agent: match[2],
    });
  }
  match = SKIPPED_EFFORT.exec(raw);
  if (match) {
    return t("Skipped saved effort \"{{effort}}\" on resume because {{agent}} does not support it for the active model.", {
      effort: match[1],
      agent: match[2],
    });
  }
  match = SKIPPED_TURBO.exec(raw);
  if (match) {
    return t("Skipped saved Turbo mode on resume because {{agent}} does not support Turbo.", {
      agent: match[1],
    });
  }
  match = UNVERIFIED_SETTINGS.exec(raw);
  if (match) {
    return t("Could not verify saved settings for {{agent}} on resume; starting with the agent's defaults.", {
      agent: match[1],
    });
  }
  match = STARTUP_CHILD_CEILING.exec(raw);
  if (match) {
    return t("Stopped idle agent after waiting {{wait}} for startup child processes ({{children}}).", {
      wait: formatNoticeWait(match[1] ?? "", t),
      children: match[2],
    });
  }
  return raw;
}
