/*
 * Which hosts a page takes for isolated, and which the hub only flags so
 * (docs/host-identity-rotation.md §3.8): what the renewal runner
 * (`renewal.ts`) reads of the chain and the disputes before it seals keys or
 * renews a host.
 */
import { ASSURANCE_ON_DEVICE, type ChainState } from "@/lib/e2e";
import { disputeIsolates, type KeptDispute } from "./account";

/**
 * The current hosts isolated (§3.8, §7 decision 2): only by a dispute
 * statement checked here, of an automatic renewal with no renewal confirmed
 * on the device after it (R6 review: `disputeIsolates`). The hub's `isolated`
 * flag alone is a note, never this (R6 review: it does not lead the person to
 * remove the device): {@link flaggedHosts}.
 */
export function isolatedHosts(chain: ChainState, statements: readonly KeptDispute[]): Set<string> {
  const out = new Set<string>();
  for (const d of statements) if (disputeIsolates(chain, d)) out.add(d.host);
  return out;
}

/**
 * The current hosts the hub flags isolated without evidence checked here (an
 * unverified note, R6 review): sealed no keys and renewed only confirmed on the
 * device — the stricter side — but not isolated on this page. Not once a
 * renewal confirmed on the device is its latest.
 */
export function flaggedHosts(chain: ChainState, hubIsolated: Iterable<string>, isolated: ReadonlySet<string>): Set<string> {
  const out = new Set<string>();
  for (const host of hubIsolated) {
    const record = chain.machine(host);
    if (!record || isolated.has(host)) continue;
    const latest = record.rotatedSeq === null ? undefined : chain.entryAt(record.rotatedSeq)?.draft.action;
    if (latest?.type === "rotateHostKey" && latest.rotation.assurance === ASSURANCE_ON_DEVICE) continue;
    out.add(host);
  }
  return out;
}
