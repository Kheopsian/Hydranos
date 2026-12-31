import { computed } from "@preact/signals";
import { drafts } from "../../state/config";
import type { ConfigPart } from "../../state/config-part";
import { egress, egressPart, readEgress } from "../../state/egress";
import { network, networkPart, readNetwork } from "../../state/network";
import { readWireguard, wireguard, wireguardPart } from "../../state/wireguard";

export const PARTS: readonly ConfigPart[] = [networkPart, wireguardPart, egressPart];
/** A tunnel is given once WireGuard is chosen. A kill switch that only gets stricter goes first: one refused leaves the engines as they were. */
export function inOrder(parts: readonly ConfigPart[]): readonly ConfigPart[] {
  const { changes, form } = egressPart;
  const stricter = form.value.kill === "on" && changes.value.includes("kill") && !changes.value.some((f) => f.startsWith("direct:") && form.value[f]);
  return stricter ? [...parts].sort((a, b) => Number(b === egressPart) - Number(a === egressPart)) : parts;
}
/** One of them changes what the others say. What cannot be read again is not shown as it was. */
export async function reread(): Promise<void> {
  await Promise.all([
    readNetwork().catch(() => (network.value = null)),
    readEgress().catch(() => (egress.value = null)),
    readWireguard().catch(() => (wireguard.value = null)),
  ]);
}
/** Nothing typed anywhere in Config is saved by itself. */
export const typed = computed(() => [drafts.value, ...PARTS.map((p) => p.draft.value)]);
export function discard(): void {
  drafts.value = {};
  for (const p of PARTS) p.draft.value = {};
}
