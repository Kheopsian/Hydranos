import { CircleAlert, CircleCheck, Info } from "lucide-preact";
import type { Performance } from "../../api/types";
import { bytes, count, figure, lap, percent } from "../../format";
import { t } from "../../i18n";
import { type Announces, cache, type Tone } from "../../state/benchmark";
import { Card, CardTitle } from "../../ui/card";

/** What can hold the uploads back. Only the announces have a known limit; the rest is there to read. */
export function KeepUp({ performance: p, announces: a, unread }: { performance?: Performance; announces: Announces | null; unread: boolean }) {
  const none = t(unread ? "bench.not_read" : "bench.not_measured");
  const read = p?.read_cache;
  const { hit, wasted } = cache.value;
  return (
    <Card label={t("bench.keep_up")}>
      <CardTitle>{t("bench.keep_up")}</CardTitle>
      <dl>
        <Check
          name={t("bench.announces_short")}
          tone={a?.pace}
          about={a ? t("bench.announces_about", { needed: figure(a.needed), refused: percent(a.refused, 1) }) : none}
          value={a && t("bench.per_second", { n: figure(a.rate) })}
        />
        <Check
          name={t("bench.late")}
          tone={a?.delay}
          about={!a ? none : a.late ? t("bench.late_about", { time: lap(a.lag) }) : t("bench.on_time")}
          value={a && count(a.late)}
        />
        {p?.has_iowait !== false && <Check name={t("bench.wait")} about={p ? t("bench.wait_about") : t("bench.not_measured")} value={p ? percent(p.iowait_pct / 100, 1) : null} />}
        {p?.zfs !== false && (
          <Check
            name={t("bench.arc")}
            about={p?.measured ? t("bench.arc_about", { size: bytes(p.arc_size_bytes), n: figure(p.arc_miss_per_sec) }) : t("bench.not_measured")}
            value={p?.measured ? percent(p.arc_hit_rate_pct / 100, 1) : null}
          />
        )}
        {read && (
          <Check
            name={t("bench.cache")}
            about={[t("bench.cache_size", { size: bytes(read.bytes), most: bytes(read.budget_bytes) }), wasted !== null && t("bench.cache_wasted", { share: percent(wasted, 1) })].filter(Boolean).join(", ")}
            value={hit === null ? null : percent(hit, 1)}
          />
        )}
      </dl>
    </Card>
  );
}

const TONES = {
  good: { Icon: CircleCheck, color: "text-good", says: "bench.tone_good" },
  warn: { Icon: CircleAlert, color: "text-warn", says: "bench.tone_warn" },
  bad: { Icon: CircleAlert, color: "text-bad", says: "bench.tone_bad" },
} as const;

function Check({ name, about, value, tone }: { name: string; about: string; value: string | null; tone?: Tone }) {
  const { Icon, color, says } = tone ? TONES[tone] : { Icon: Info, color: "text-muted", says: null };
  return (
    <div class="flex items-center gap-2.5 border-t border-line py-2 first:border-t-0">
      <Icon size={16} class={`shrink-0 ${color}`} aria-hidden={!says} aria-label={says ? t(says) : undefined} />
      <dt class="min-w-0 flex-1">
        <span class="block text-sm font-medium">{name}</span>
        <span class="block text-xs text-muted tabular-nums">{about}</span>
      </dt>
      <dd class="text-sm font-semibold tabular-nums">{value ?? "–"}</dd>
    </div>
  );
}
