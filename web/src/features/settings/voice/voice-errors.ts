/*
 * The voice routes' refusals in the reader's language. The server says what
 * is wrong as a code (`voice_*`, and the primary-credential codes it shares
 * with the extra MCP servers) beside an English sentence; the words shown are
 * picked by the code, and anything without one falls back to `errorText`.
 */
import i18next from "i18next";
import { ApiError, errorText } from "@/api/errors";
import { MAX_VOICE_PROVIDERS } from "./voice-model";

/** Added under an id another device just took: the list is read again. */
export const VOICE_PROVIDER_EXISTS = "voice_provider_exists";
/** Changed or removed after another device removed it: the list is read again. */
export const VOICE_PROVIDER_NOT_FOUND = "voice_provider_not_found";

/** Whether a refusal means the list on screen is out of date. */
export function isStaleVoiceList(error: unknown): boolean {
  return error instanceof ApiError && (error.code === VOICE_PROVIDER_EXISTS || error.code === VOICE_PROVIDER_NOT_FOUND);
}

/** What to show for a failed voice request. */
export function voiceErrorText(error: unknown): string {
  if (!(error instanceof ApiError)) return errorText(error);
  // The key itself where no translation is set up (it is the English).
  const t = (key: string): string => (i18next.isInitialized ? i18next.t(key) : key) || key;
  switch (error.code) {
    case "voice_invalid_label":
      return t("enter a name of at most 64 bytes, on one line");
    case "voice_invalid_base_url":
      return t("enter a URL such as https://stt.example.com/v1");
    case "voice_base_url_credentials":
      return t("put the key in the API key field, not in the URL");
    case "voice_base_url_query":
      return t("leave out the query string and fragment");
    case "voice_base_url_not_public":
      return t("the base URL must reach a public address, not a local or private one");
    case "voice_invalid_api_key":
      return t("an API key is one word without spaces");
    case "voice_key_required":
      return t("enter the API key again: a saved key is only sent to the address it was saved for");
    case "voice_invalid_model":
      return t("enter the model name: letters, digits and . _ : / - only");
    case "voice_invalid_language":
      return t("use a language code such as zh or en-US, or leave it empty");
    case "voice_too_many_providers":
      return i18next.isInitialized
        ? i18next.t("limit reached ({{n}} providers)", { n: MAX_VOICE_PROVIDERS })
        : `limit reached (${MAX_VOICE_PROVIDERS} providers)`;
    case "voice_invalid_id":
    case "voice_kind_required":
      return t("this provider could not be saved: reload the page and try again");
    case VOICE_PROVIDER_EXISTS:
      return t("a provider was just added on another device: the list is up to date now, save again");
    case VOICE_PROVIDER_NOT_FOUND:
      return t("this provider was removed on another device: the list is up to date now");
    case "voice_provider_unreadable":
      return t("this provider was saved by a newer Droppen version: update Droppen on the device to change it");
    case "primary_credential_required":
    case "plugin_forbidden":
      return t("Voice input settings need a primary account login on a full device.");
    default:
      return errorText(error);
  }
}
