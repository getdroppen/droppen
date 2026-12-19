/*
 * What `CloudAccount` hands its flows of the hub API and of this browser's
 * other pages, closed when the account stops (`stopSession`: a sign-out, a
 * wipe, the page moving on). From then on nothing more is mailed or
 * acknowledged, whichever flow asks — a mail asked for before the stop and
 * sealed after it too — and no other page is told of keys stored.
 */
import type { CrossTab } from "../account-storage";
import type { HubApi } from "../api";

/** What a mail or an acknowledgement asked for once the account stopped is refused with. */
export const STOPPED = "the account stopped: nothing more is mailed or acknowledged";

/** `api`, whose `mail` and `ackMail` are refused once `stopped()`: the rest of it, `renew` too, is `api`'s own. */
export function stoppableApi(api: HubApi, stopped: () => boolean): HubApi {
  const refused = () => Promise.reject(new Error(STOPPED));
  return Object.create(api, {
    renew: { get: () => api.renew, set: (renew: HubApi["renew"]) => void (api.renew = renew), enumerable: true },
    mail: { value: (...args: Parameters<HubApi["mail"]>) => (stopped() ? refused() : api.mail(...args)), writable: true, configurable: true },
    ackMail: { value: (...args: Parameters<HubApi["ackMail"]>) => (stopped() ? refused() : api.ackMail(...args)), writable: true, configurable: true },
  }) as HubApi;
}

/** `tab`, which tells this browser's other pages nothing once `stopped()`. */
export function stoppableTab(tab: CrossTab | null, stopped: () => boolean): Pick<CrossTab, "post"> | null {
  return tab && { post: (message) => void (stopped() || tab.post(message)) };
}
