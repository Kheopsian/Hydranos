import { useSignal } from "@preact/signals";
import { bytes, count, moment } from "../../format";
import { t } from "../../i18n";
import { mask } from "../../state/private";
import type { Preview, Trigger } from "../../state/workflows";

/** One line that says it all. */
export function summary(found: Preview, trigger: Trigger): string {
  if (found.breaker) return t("wf.breaker");
  const n = { count: found.would_apply, n: count(found.would_apply) };
  if (trigger === "completed") return `${t("wf.would_completed", n)} ${t("wf.of_downloading", { count: found.downloading ?? 0, n: count(found.downloading ?? 0) })}`;
  if (trigger === "added") return `${t("wf.would_added", n)} ${t("wf.of_recent", { count: found.recent ?? 0, n: count(found.recent ?? 0) })}`;
  return t("wf.would", n);
}

const FIRST = 14;
/** The torrents it would change now, without changing them. */
export function Outcome(props: {
  found: Preview | null;
  busy: boolean;
  /** One was made, for something that has changed since. */
  old: boolean;
  onLook: () => void;
}) {
  const { found } = props;
  const all = useSignal(false);
  if (!found)
    return (
      <div aria-busy={props.busy}>
        <p class="text-muted">{t(props.busy ? "wf.looking" : props.old ? "wf.preview_old" : "wf.preview_hint")}</p>
        {!props.busy && (
          <button type="button" onClick={props.onLook} class="mt-1 cursor-pointer py-2.5 font-semibold text-accent hover:underline md:py-1">
            {t("wf.look")}
          </button>
        )}
      </div>
    );
  const { sample } = found;
  const shown = all.value ? sample : sample.slice(0, FIRST);
  const first = found.waiting_sample?.flatMap((w) => w.fires_at ?? []).sort((a, b) => a - b)[0];
  const notes = [
    found.breaker && t("wf.breaker"),
    found.capped && t("wf.capped"),
    found.freed_bytes > 0 && t("wf.frees", { size: bytes(found.freed_bytes) }),
    !!found.waiting &&
      t("wf.waiting", { count: found.waiting, n: count(found.waiting) }) + (first ? ` ${t("wf.waiting_first", { time: moment(first) })}` : ""),
    // Nothing to look at says nothing of the conditions.
    !found.matched && !found.waiting && !found.breaker && found.downloading !== 0 && found.recent !== 0 && t("wf.no_match"),
  ].filter(Boolean);
  return (
    <>
      <dl class="grid grid-cols-3 gap-3">
        {(
          [
            ["wf.fig_match", found.matched],
            ["wf.fig_change", found.would_apply],
            ["wf.fig_already", found.skipped],
          ] as const
        ).map(([label, n]) => (
          <div key={label} class="flex flex-col-reverse justify-end">
            <dt class="text-xs text-muted">{t(label)}</dt>
            <dd class="text-xl font-semibold tabular-nums">{count(n)}</dd>
          </div>
        ))}
      </dl>
      {notes.map((note) => (
        <p key={note as string} class="pt-2 text-muted">
          {note}
        </p>
      ))}
      {shown.length > 0 && (
        <ul class="mt-3">
          {shown.map((x) => (
            <li key={x.info_hash + x.engine} class="flex min-h-9 items-center gap-3 border-t border-line">
              <span class="min-w-0 flex-1 truncate" title={mask.name(x.name)}>
                {mask.name(x.name)}
              </span>
              <span class="shrink-0 text-xs text-muted">{x.engine}</span>
              <span class="w-18 shrink-0 text-right text-xs text-muted tabular-nums">{bytes(x.total_size)}</span>
            </li>
          ))}
        </ul>
      )}
      {sample.length > shown.length && (
        <button type="button" onClick={() => (all.value = true)} class="cursor-pointer py-2.5 font-semibold text-accent hover:underline">
          {t(found.would_apply > sample.length ? "wf.show_first" : "wf.show_all", { n: count(sample.length) })}
        </button>
      )}
    </>
  );
}
