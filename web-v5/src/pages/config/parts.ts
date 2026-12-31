import { computed } from "@preact/signals";
import { drafts } from "../../state/config";
import type { ConfigPart } from "../../state/config-part";
import { egressPart } from "../../state/egress";
import { networkPart } from "../../state/network";
import { wireguardPart } from "../../state/wireguard";

/** In the order they are saved: a tunnel is given once WireGuard is chosen. */
export const PARTS: readonly ConfigPart[] = [networkPart, wireguardPart, egressPart];
/** Nothing typed anywhere in Config is saved by itself. */
export const typed = computed(() => [drafts.value, ...PARTS.map((p) => p.draft.value)]);
export function discard(): void {
  drafts.value = {};
  for (const p of PARTS) p.draft.value = {};
}
