import { type Key, named, t } from "../i18n";
import { cards } from "../state/config";

/** Names a few, and counts them past that. */
const FEW = 3;

function nameOf(id: string): string {
  if (id.startsWith("engine.")) return t("config.engine", { name: id.slice("engine.".length) });
  const known = cards.value?.flatMap((c) => c.settings).find((s) => s.id === id);
  const name = known?.about.text ?? known?.name ?? id.slice(id.lastIndexOf(".") + 1);
  return named(`set.${name}`, name);
}

/** How many settings, and which. */
export function counted(key: Key, ids: readonly string[]): string {
  const names = ids.length > FEW ? "" : ids.map(nameOf).join(", ");
  return t(key, { count: ids.length }) + (names ? `${t("config.colon")} ${names}` : "");
}
