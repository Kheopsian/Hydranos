import { useSignal } from "@preact/signals";
import { X } from "lucide-preact";
import { useId, useRef } from "preact/hooks";
import { status } from "../../api/stream";
import { bytes, count, figure, NONE, percent, speed } from "../../format";
import { t } from "../../i18n";
import { compare, type Metric, METRICS, moved, type Side, verdict } from "../../state/benchmark";
import { BUTTON } from "../../ui/button";
import { Card } from "../../ui/card";
import { useSaving } from "../../ui/saving";

/** What a field for a date and a time holds: "2026-12-20T14:30", in the time of the reader. */
const fieldOf = (seconds: number) => {
  const d = new Date(seconds * 1000);
  return new Date(d.getTime() - d.getTimezoneOffset() * 60_000).toISOString().slice(0, 16);
};
const secondsOf = (field: string) => new Date(field).getTime() / 1000;
const said = (metric: Metric, n: number) => {
  const { as } = METRICS[metric];
  if (as === "speed") return speed(n);
  if (as === "bytes") return bytes(n);
  if (as === "percent") return percent(n / 100, 1);
  if (as === "rate") return t("bench.per_second", { n: figure(n) });
  return count(n);
};

const FIELDS = ["start", "mid", "end"] as const;

/** One period and the one right after it, such as before and after a change. */
export function Compare({ span, onClose }: { span: number; onClose: () => void }) {
  const id = useId();
  const now = Date.now() / 1000;
  const at = useSignal({ start: fieldOf(now - span), mid: fieldOf(now - span / 2), end: fieldOf(now) });
  const wrong = useSignal<"bench.missing" | "bench.order" | null>(null);
  const found = useSignal<Awaited<ReturnType<typeof compare>> | null>(null);
  const { busy, failed, reason, run } = useSaving();
  /** Goes up when the dates change: an answer still to come is of the others. */
  const turn = useRef(0);
  const go = async () => {
    if (busy.value) return;
    const [start, mid, end] = FIELDS.map((f) => secondsOf(at.value[f])) as [number, number, number];
    wrong.value = [start, mid, end].some(Number.isNaN) ? "bench.missing" : start < mid && mid < end ? null : "bench.order";
    if (wrong.value) return;
    const mine = ++turn.current;
    await run(async () => {
      const got = await compare(start, mid, end);
      if (mine === turn.current) found.value = got;
    });
  };
  const answer = found.value;
  return (
    <Card label={t("bench.compare")}>
      <div class="flex items-center gap-2">
        <h2 class="flex-1 text-base font-semibold">{t("bench.compare")}</h2>
        <button type="button" aria-label={t("common.close")} onClick={onClose} class="flex size-10 cursor-pointer items-center justify-center rounded-lg text-muted hover:text-text">
          <X size={18} aria-hidden="true" />
        </button>
      </div>
      <p class="text-muted">
        {t("bench.compare_about")}
        {status.value?.engines.some((e) => e.id !== "race" && e.id !== "hoard") && ` ${t("bench.main_only")}`}
      </p>
      <form
        class="flex flex-wrap items-end gap-3 pt-3"
        onSubmit={(e) => {
          e.preventDefault();
          void go();
        }}
      >
        {FIELDS.map((f) => (
          <label key={f} class="flex flex-col gap-1 text-xs text-muted">
            {t(`bench.${f}`)}
            <input
              type="datetime-local"
              value={at.value[f]}
              aria-invalid={wrong.value !== null}
              aria-describedby={wrong.value ? id : undefined}
              onInput={(e) => {
                at.value = { ...at.value, [f]: e.currentTarget.value };
                wrong.value = null;
                // They are of the other dates.
                turn.current++;
                found.value = null;
              }}
              class="h-11 rounded-md border border-line-strong bg-page px-2.5 text-base text-text aria-invalid:border-bad md:h-8 md:text-[0.8125rem]"
            />
          </label>
        ))}
        <button type="submit" aria-disabled={busy.value} class={BUTTON}>
          {t("bench.compare_go")}
        </button>
      </form>
      <div role="status" class="contents">
        {wrong.value && (
          <p id={id} class="pt-2 text-bad">
            {t(wrong.value)}
          </p>
        )}
        {failed.value && <p class="pt-2 text-bad wrap-anywhere">{t("bench.not_compared", { reason: reason.value })}</p>}
        {answer?.metrics && <p class="sr-only">{t("bench.compared")}</p>}
        {answer && !answer.metrics && <p class="pt-3">{t(!answer.p1_count && !answer.p2_count ? "bench.none_both" : answer.p1_count ? "bench.none_second" : "bench.none_first")}</p>}
      </div>
      {answer?.metrics && <Table metrics={answer.metrics} />}
    </Card>
  );
}

function Table({ metrics }: { metrics: Record<string, { p1: Side; p2: Side }> }) {
  return (
    <div class="overflow-x-auto pt-4">
      <table class="w-full text-right tabular-nums">
        <caption class="pb-2 text-left text-xs text-muted">{t("bench.table_about")}<span class="max-md:hidden"> {t("bench.table_most")}</span></caption>
        <thead class="text-xs text-muted">
          <tr>
            <th scope="col" class="py-1.5 text-left font-normal">
              {t("bench.measure")}
            </th>
            <th scope="col" class="pl-4 font-normal">
              {t("bench.first")}
            </th>
            <th scope="col" class="pl-4 font-normal">
              {t("bench.second")}
            </th>
            <th scope="col" class="pl-4 font-normal">
              {t("bench.change")}
            </th>
          </tr>
        </thead>
        <tbody>
          {(Object.keys(METRICS) as Metric[]).map((metric) => {
            const both = metrics[metric];
            // Never above 0: this machine has none of it.
            if (!both || (!both.p1.max && !both.p2.max)) return null;
            const share = moved(both);
            const is = verdict(metric, share);
            return (
              <tr key={metric} class="border-t border-line">
                <th scope="row" class="py-2 text-left font-normal">
                  {t(`bench.m_${metric}`)}
                </th>
                {[both.p1, both.p2].map((side, i) => (
                  <td key={i} class="py-1.5 pl-4 whitespace-nowrap">
                    <span class="font-semibold">{said(metric, side.avg)}</span>
                    <span class="block text-xs text-muted max-md:hidden">{t("bench.most", { n: said(metric, side.max) })}</span>
                  </td>
                ))}
                <td class="pl-4 whitespace-nowrap">
                  {share === null ? NONE : `${share > 0 ? "+" : share < 0 ? "−" : ""}${percent(Math.abs(share), 1)}`}
                  {is && <span class={`block text-xs font-semibold ${is === "better" ? "text-good" : "text-bad"}`}>{t(`bench.${is}`)}</span>}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}
