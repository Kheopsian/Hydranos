import { moment } from "../../format";
import { named, t } from "../../i18n";
import { type Action, amountOf, type Deed, DURATIONS, lengthOf, type Workflow } from "../../state/workflows";

/** "15 min": a length of time as the daemon writes it. */
export function spell(value: string): string {
  const [n, unit] = amountOf(value, "duration");
  return t(`wf.unit_n_${unit as keyof typeof DURATIONS}`, { n });
}

/** When it runs, and when it last did. */
export function runs(w: Workflow): string {
  if (w.trigger !== "schedule") return t(`wf.on_${w.trigger}`);
  const every = t("wf.every", { time: spell(lengthOf(w.interval_secs)) });
  return `${every}, ${w.last_run > 0 ? t("wf.last", { time: moment(w.last_run) }) : t("wf.never")}`;
}

/** What it does, in a few words. */
export const does = (actions: readonly Action[] | null) =>
  (actions ?? [])
    .map((a) => {
      const type = a.type === "delete" && a.with_files ? "delete_with_files" : a.type;
      const about = a.to || a.tags?.join(", ");
      const name = named(`wf.do_${type}`, type);
      return about ? t("wf.about", { name, about }) : name;
    })
    .join(". ");

/** What was done to a torrent, or why it was not. */
export function told(deed: Deed): string {
  if (deed.outcome === "dry_run_no_match") return t("wf.told_no_match");
  if (deed.outcome !== "applied") return t(`wf.told_${deed.outcome}`, { reason: deed.detail || "?" });
  const done = deed.action
    .split("+")
    .map((a) => named(`wf.did_${a}`, a))
    .join(", ");
  return deed.detail ? t("wf.about", { name: done, about: deed.detail }) : done;
}
