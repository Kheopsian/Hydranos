import { computed } from "@preact/signals";
import { drafts } from "../../state/config";
import type { ConfigPart } from "../../state/config-part";
import { egressPart } from "../../state/egress";
import { networkPart } from "../../state/network";

/** In the order they are saved. */
export const PARTS: readonly ConfigPart[] = [networkPart, egressPart];
/** Nothing typed anywhere in Config is saved by itself. */
export const typed = computed(() => [drafts.value, ...PARTS.map((p) => p.draft.value)]);
export function discard(): void {
  drafts.value = {};
  for (const p of PARTS) p.draft.value = {};
}
