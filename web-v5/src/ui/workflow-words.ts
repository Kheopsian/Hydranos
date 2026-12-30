import { bytes, figure, lap, moment, NONE, percent, speed } from "../format";
import { named, t } from "../i18n";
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

const amount = (value: string) => {
  const [n, unit] = amountOf(value, "size");
  return `${n} ${unit}`;
};
/** "Ratio is at least 1" */
export function condition({ field, op, value, tag, kind }: Stand): string {
  const about = named(`wf.field_${field}`, field) + (tag ? ` (${tag})` : "");
  const than =
    kind === "duration"
      ? spell(value)
      : kind === "size"
        ? amount(value)
        : kind === "percent"
          ? percent(Number(value) / 100)
          : said(value, kind);
  return `${about} ${named(`wf.op_${op}`, op)} ${than}`;
}
/** What it is on the torrent now. */
export function current({ field, current: is, kind }: Stand): string {
  if (is === null) return NONE;
  if (typeof is === "number") {
    if (kind === "duration") return lap(is);
    if (kind === "size") return field.endsWith("_rate") ? speed(is) : bytes(is);
    return kind === "percent" ? percent(is / 100) : figure(is);
  }
  return said(Array.isArray(is) ? is.join(", ") : String(is), kind);
}
function said(value: string, kind: Stand["kind"]): string {
  if (kind === "bool") return t(value === "true" ? "wf.yes" : "wf.no");
  return value ? named(`wf.value.${value}`, value) : t("wf.none_of_it");
}
