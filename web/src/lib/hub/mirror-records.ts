/*
 * The offline copies' records at rest (`mirror.ts`): their shapes, as sealed
 * for the device, and whether a record read back is in this schema's shape.
 */
/** Bumped whenever a record changes shape; a record of another version is deleted. 2: sealed at rest. */
export const MIRROR_SCHEMA = 2;

/** A stream's copy at rest: whose it is (as its store key says anyway), and the `MirrorRecord` (`mirror.ts`) sealed. */
export interface StoredCopy {
  v: number;
  owner: string;
  machine: string;
  iv: Uint8Array;
  ct: Uint8Array;
}

/** An opened-list entry at rest: the stream id in the clear (it is the store key's), which session it is sealed. */
export interface StoredOpened {
  hex: string;
  iv: Uint8Array;
  ct: Uint8Array;
}

export interface StoredMeta {
  v: number;
  owner: string;
  machine: string;
  opened: StoredOpened[];
}

const isIv = (v: unknown): v is Uint8Array => v instanceof Uint8Array && v.length === 12;
const isCt = (v: unknown): v is Uint8Array => v instanceof Uint8Array && v.length >= 16;

/** Whether `value` is a stream copy in this schema's shape (whether it opens is another matter). */
export function isStoredCopy(value: unknown): value is StoredCopy {
  const v = value as Partial<StoredCopy> | undefined;
  return !!v && typeof v === "object" && v.v === MIRROR_SCHEMA && typeof v.owner === "string" && typeof v.machine === "string" && isIv(v.iv) && isCt(v.ct);
}

function isStoredOpened(value: unknown): value is StoredOpened {
  const v = value as Partial<StoredOpened> | undefined;
  return !!v && typeof v === "object" && typeof v.hex === "string" && isIv(v.iv) && isCt(v.ct);
}

export function isStoredMeta(value: unknown): value is StoredMeta {
  const v = value as Partial<StoredMeta> | undefined;
  return !!v && typeof v === "object" && v.v === MIRROR_SCHEMA && typeof v.owner === "string" && typeof v.machine === "string" && Array.isArray(v.opened) && v.opened.every(isStoredOpened);
}
