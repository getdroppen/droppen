/*
 * What voice input says, in the reader's language: why a recording failed,
 * by its code, and why the button cannot record here. The transcription
 * route's codes are the ones its refusals carry (`openapi.json`); the rest
 * are this side's (`recorder.ts`). A code with no words here shows the
 * device's own sentence, or the code itself.
 */
import type { TFunction } from "i18next";
import type { VoiceFailure } from "./recorder";

/** Codes whose fix is in Settings › Voice input: the notice links there. */
export const SETTINGS_CODES: ReadonlySet<string> = new Set([
  "invalid_key",
  "missing_key",
  "voice_no_provider",
  "voice_provider_not_found",
  "voice_base_url_not_public",
]);

export function voiceFailureText(failure: VoiceFailure, t: TFunction): string {
  switch (failure.code) {
    case "too_short":
      return t("Recording too short: record for at least half a second.");
    case "too_long":
      return t("Recording too long: voice input takes at most 2 minutes.");
    case "nothing_heard":
      return t("No words were heard in the recording.");
    case "invalid_key":
      return t("The voice provider refused its API key.");
    case "missing_key":
      // The device refused before sending anything: no key is saved.
      return t("No API key is saved for the voice provider.");
    case "out_of_credit":
      return t("The voice provider’s account is out of credit.");
    case "rate_limited":
      return t("The voice provider is limiting requests: try again in a moment.");
    case "unsupported_audio":
      return t("The voice provider could not read the recording.");
    case "upstream_rejected":
      return t("The voice provider refused the request.");
    case "upstream_unavailable":
      return t("The voice provider is unavailable: try again later.");
    case "network":
      return t("The device could not reach the voice provider.");
    case "voice_no_provider":
    case "voice_provider_not_found":
      return t("No voice provider yet: add one first.");
    case "voice_base_url_not_public":
      return t("The voice provider’s address is not a public one.");
    case "voice_provider_unreadable":
      return t("The voice provider was saved by a newer Droppen version: update Droppen on the device.");
    case "primary_credential_required":
    case "plugin_forbidden":
      return t("Voice input needs a primary account login on a full device.");
    case "no_microphone":
      return t("No microphone was found.");
    case "microphone_failed":
      return t("The microphone could not be started.");
    case "unreachable":
      return t("The device did not answer: check the connection and try again.");
    case "bad_response":
      return t("The device’s answer could not be read: try again.");
    default:
      return failure.hint ?? failure.code;
  }
}

/**
 * Why the button cannot record: where this page is, or what the device has
 * (or that its list could not be read, so it is not known).
 */
export type VoiceUnavailable = "insecure" | "unsupported" | "old_device" | "forbidden" | "no_provider" | "unreachable";

export function voiceUnavailableText(reason: VoiceUnavailable, t: TFunction): string {
  switch (reason) {
    case "insecure":
      return t("Voice input needs a secure page: open Droppen over https, or at 127.0.0.1 on the device itself.");
    case "unsupported":
      return t("This browser cannot record audio.");
    case "old_device":
      return t("The device’s Droppen version has no voice input yet: update Droppen on the device.");
    case "forbidden":
      return t("Voice input needs a primary account login on a full device.");
    case "no_provider":
      return t("No voice provider yet: add one first.");
    case "unreachable":
      return t("The device’s voice providers could not be read: check the connection.");
  }
}

/** The microphone refused: what to do about it. */
export function voiceDeniedText(t: TFunction): string {
  return t("Microphone access is blocked: allow it in the browser’s site settings, then try again.");
}

/** `ms` as the timer shows it: m:ss. */
export function recordingClock(ms: number): string {
  const seconds = Math.max(0, Math.floor(ms / 1000));
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
}
