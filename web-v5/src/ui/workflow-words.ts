import { bytes, figure, lap, moment, NONE, speed } from "../format";
import { named, t } from "../i18n";
import { mask } from "../state/private";
import { type Action, amountOf, type Deed, DURATIONS, lengthOf, type Stand, type Workflow } from "../state/workflows";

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
      const about = a.to ? mask.value(a.type === "set_location" ? "folder" : "category", a.to) : a.tags?.map(mask.tag).join(", ");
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

/** One of the values the daemon names. A category can have the same name. */
const NAMED = ["state", "tracker_error_class"];
const percent = (value: number) => t("wf.percent", { n: figure(Math.floor(value * 10) / 10) });
const said = (value: string) => value || t("wf.none_of_it");
const yesNo = (is: boolean) => t(is ? "wf.yes" : "wf.no");
/** What a condition compares with. */
function than({ field, value, kind }: Stand): string {
  switch (kind) {
    case "duration":
      return spell(value);
    case "size":
      return amountOf(value, "size").join(" ") + (field.endsWith("_rate") ? "/s" : "");
    case "percent":
      return percent(Number(value));
    case "number":
      return figure(Number(value));
    case "bool":
      return yesNo(value === "true");
    default:
      return NAMED.includes(field) && value ? named(`wf.value.${value}`, value) : said(mask.value(field, value));
  }
}
/** "Ratio is at least 1" */
export function condition(stand: Stand): string {
  const { field, op, tag, for_secs, due, negated } = stand;
  const about = named(`wf.field_${field}`, field) + (tag ? ` (${mask.tag(tag)})` : "");
  const text = `${about} ${named(`wf.op_${op}`, op)} ${than(stand)}`;
  // Once it counts, how far it is says the same.
  const lasting = for_secs && due === undefined && field !== "tag_age" ? t("wf.wait_for", { condition: text, time: span(for_secs) }) : text;
  return negated ? t("wf.wait_not", { condition: lasting }) : lasting;
}
/** What it is on the torrent now. */
export function current({ field, current: is, kind }: Stand): string {
  if (is === null) return NONE;
  if (typeof is === "boolean") return yesNo(is);
  if (typeof is === "number") {
    if (kind === "duration") return lap(is);
    if (kind === "size") return field.endsWith("_rate") ? speed(is) : bytes(is);
    return kind === "percent" ? percent(is) : figure(is);
  }
  const value = Array.isArray(is) ? is.join(", ") : is;
  return NAMED.includes(field) && value ? named(`wf.value.${value}`, value) : said(mask.value(field, value));
}
/** "7 d", or "10 d 2 h" for what is no whole number of minutes. */
export const span = (seconds: number) => (seconds % 60 ? lap(seconds) : spell(lengthOf(seconds)));
