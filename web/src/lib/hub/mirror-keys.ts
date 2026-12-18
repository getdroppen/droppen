/*
 * Where the offline copies (`mirror.ts`) are kept in the device store: each
 * stream's copy under `stream/<account>/<machine>/<stream hex>`, and per
 * machine the sessions opened on this device under
 * `streammeta/<account>/<machine>`.
 */

export const seg = (part: string) => encodeURIComponent(part);
export const streamPrefix = (account: string, machine: string) => `stream/${seg(account)}/${seg(machine)}/`;
export const streamRecordKey = (account: string, machine: string, streamHex: string) => `${streamPrefix(account, machine)}${streamHex}`;
export const metaKey = (account: string, machine: string) => `streammeta/${seg(account)}/${seg(machine)}`;

/** Whether `key` is one of the mirror's keys and belongs to some account other than `account`. */
export function foreignMirrorKey(key: unknown, account: string): boolean {
  if (typeof key !== "string") return false;
  const m = /^(?:stream|streammeta)\/([^/]+)\//.exec(key);
  return m !== null && m[1] !== seg(account);
}
