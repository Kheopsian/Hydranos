import { useSignal } from "@preact/signals";
import { useEffect, useMemo } from "preact/hooks";
import type { Torrent } from "../../../api/types";
import { count, decimal, lap, percent, speed } from "../../../format";
import { t } from "../../../i18n";
import { mask } from "../../../state/private";
import { momentAt, type Race, raceOf, readTimeline, RECORDED, type Timeline as Read, thin } from "../../../state/timeline";
import { Line, Note } from "./parts";

const LOOK_MS = 5000;
/** The answer holds the whole race: a slow one is asked for less often. */
const REST = 10;
/** For each snapshot: a race of a day is 25 MB to read. */
const REST_EACH_MS = 5;
/** Looks at a torrent just finished, for the daemon to write it down. */
const LATE = 3;

const nth = (n: number) => t("race.nth", { count: n, ordinal: true });

/** How a race went, or goes. */
export function Timeline({ torrent, engine }: { torrent: Torrent; engine: string }) {
  const { info_hash: hash, added_time: added, state } = torrent;
  const stopped = state === "stopped";
  const downloading = torrent.progress < 1 && !torrent.seed_only;
  const read = useSignal<Read | null>(null);
  const failed = useSignal(false);
  /** Nothing more is expected. */
  const settled = useSignal(false);
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout>;
    let stopped = false;
    let looks = 0;
    settled.value = false;
    const look = async () => {
      let wait = LOOK_MS;
      if (!document.hidden) {
        const from = Date.now();
        try {
          const answer = await readTimeline(hash, engine);
          if (stopped) return;
          read.value = answer;
          failed.value = false;
          looks++;
          if (downloading ? stopped : raceOf(answer, added)?.finish || looks >= LATE) {
            settled.value = true;
            return;
          }
        } catch {
          if (stopped) return;
          failed.value = true;
        }
        wait = Math.max(LOOK_MS, (Date.now() - from) * REST, (read.value?.snapshots.length ?? 0) * REST_EACH_MS);
      }
      timer = setTimeout(look, wait);
    };
    void look();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [downloading, stopped]);
  const race = useMemo(() => read.value && raceOf(read.value, added), [read.value]);

  const unread = failed.value && (
    <p role="status" class="py-2 text-muted">
      {t("race.unread")}
    </p>
  );
  if (!read.value) return unread || <div aria-busy="true" class="my-2 h-40 animate-pulse rounded-md bg-raised" />;
  return (
    <div class="flex flex-col gap-3 pt-3">
      {unread}
      {race ? (
        <Told race={race} at={!downloading ? (settled.value ? "over" : "ending") : stopped ? "stopped" : "on"} />
      ) : (
        <Note>
          {engine !== RECORDED
            ? t("race.other_engine", { engine: RECORDED })
            : // Events without a race: it was whole at the first look.
              t(read.value.events.length ? "race.too_quick" : "race.nothing")}
        </Note>
      )}
    </div>
  );
}

/** `ending`: whole, and the daemon has not written it down yet. */
type At = "on" | "stopped" | "ending" | "over";

function Told({ race, at }: { race: Race; at: At }) {
  const { finish, moments } = race;
  return (
    <>
      <Result race={race} at={at} />
      {finish && <Figures race={race} />}
      {moments.length > 1 ? <Graph race={race} /> : finish && <Note>{t("race.too_quick")}</Note>}
      <dl>
        {race.first_peer !== null && <Line label={t("race.first_peer")}>{lap(race.first_peer)}</Line>}
        {race.first_upload !== null && <Line label={t("race.first_upload")}>{lap(race.first_upload)}</Line>}
      </dl>
      {moments.length > 0 && <p class="text-xs text-muted">{t("race.estimate")}</p>}
    </>
  );
}

function Result({ race, at }: { race: Race; at: At }) {
  const { finish, found, place, first, before, moments, others } = race;
  if (found) return <Note>{t("race.found")}</Note>;
  if (!finish) {
    if (at !== "on") return <Note>{t(`race.${at === "over" ? "unseen_end" : at}`)}</Note>;
    return <p class="text-muted">{t("race.running", { count: others, time: lap(moments.at(-1)?.at ?? 0) })}</p>;
  }
  const time = lap(finish.took);
  if (!place) return <p class="text-muted">{moments.length ? t("race.alone", { time }) : time}</p>;
  return (
    <div>
      <p class="flex flex-wrap items-baseline gap-x-3 text-muted">
        <span class={`text-[1.625rem] leading-9 font-semibold ${place.n === 1 ? "text-good" : "text-text"}`}>
          {nth(place.n)}
        </span>
        {t("race.of", { n: count(place.of), time })}
      </p>
      {first !== null && before !== null && (
        <p>
          {place.n > 2
            ? t("race.first_in_close", { time: lap(first), nth: nth(place.n - 1), gap: lap(finish.took - before) })
            : t("race.first_in", { time: lap(first) })}
        </p>
      )}
    </div>
  );
}

function Figures({ race: { finish, first, peak, missed } }: { race: Race }) {
  if (!finish) return null;
  const figures = [
    [t("race.average"), speed(finish.average)],
    first !== null ? [t("race.behind"), lap(finish.took - first)] : !missed && [t("race.peak"), speed(peak)],
    [t("race.ratio"), decimal(finish.ratio)],
  ].filter((f) => f !== false);
  return (
    <dl class="grid grid-cols-3 gap-3">
      {figures.map(([label, value]) => (
        <div key={label} class="min-w-0">
          <dt class="text-xs text-muted">{label}</dt>
          <dd class="text-[0.9375rem] leading-5.25 font-semibold tabular-nums">{value}</dd>
        </div>
      ))}
    </dl>
  );
}

const W = 1000;
const H = 100;
/** Points drawn on a line. */
const POINTS = 400;

/** Its progress and the others' over its download rate. A moment of it is picked along the time. */
function Graph({ race }: { race: Race }) {
  const { finish, moments, drawn, peak } = race;
  const end = finish?.took || moments.at(-1)?.at || 1;
  // Until one is picked: the latest, or the middle of one that is over, when most peers send.
  const picked = useSignal<number | null>(null);
  const moment = momentAt(moments, picked.value ?? (finish ? end / 2 : end));
  const paths = useMemo(() => {
    const top = Math.max(1, peak);
    const line = (points: readonly { at: number; share: number }[]) =>
      `M${thin(points, POINTS)
        .map((p) => `${((p.at / end) * W).toFixed(1)},${(H - p.share * H).toFixed(1)}`)
        .join("L")}`;
    const rate = line(moments.map((m) => ({ at: m.at, share: m.rate / top })));
    const x = (at = 0) => ((at / end) * W).toFixed(1);
    const own = moments.map((m) => ({ at: m.at, share: m.progress }));
    return {
      rate: `${rate}L${x(moments.at(-1)?.at)},${H}L${x(moments[0]?.at)},${H}Z`,
      you: line(finish ? [...own, { at: end, share: 1 }] : own),
      others: drawn.map((r) => line(r.points.map((p) => ({ at: p.at, share: p.progress })))),
    };
  }, [race]);
  if (!moment) return null;
  const told = t("race.then", { time: lap(moment.at), done: percent(moment.progress), rate: speed(moment.rate) });
  const legend = [
    ["bg-race", t("race.you")],
    ...(drawn.length ? [["bg-muted", t("race.others")]] : []),
    ["bg-good opacity-50", t("race.download")],
  ];
  return (
    <>
      <div>
        <ul class="flex flex-wrap gap-x-4 gap-y-1 text-xs text-muted">
          {legend.map(([look, name]) => (
            <li key={name} class="flex items-center gap-1.5">
              <span class={`h-0.75 w-3.5 rounded-full ${look}`} />
              {name}
            </li>
          ))}
        </ul>
        <div class="flex justify-between pt-2 text-2xs text-muted tabular-nums">
          <span>{peak > 0 && speed(peak)}</span>
          <span>{percent(1)}</span>
        </div>
        <div class="relative h-45 rounded-sm border-y border-line has-focus-visible:outline-2 has-focus-visible:outline-offset-2 has-focus-visible:outline-accent">
          <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" aria-hidden="true" class="absolute inset-0 size-full">
            <path d={`M0,${H / 2}H${W}`} class="fill-none stroke-line" vector-effect="non-scaling-stroke" />
            <path d={paths.rate} class="fill-good opacity-20" />
            {paths.others.map((d, i) => (
              <path key={i} d={d} class="fill-none stroke-muted opacity-60" vector-effect="non-scaling-stroke" />
            ))}
            <path d={paths.you} class="fill-none stroke-race stroke-2" vector-effect="non-scaling-stroke" />
            <path
              d={`M${((moment.at / end) * W).toFixed(1)},0V${H}`}
              class="fill-none stroke-text"
              vector-effect="non-scaling-stroke"
            />
          </svg>
          {/* Over the graph and unseen: the line above shows where it is. */}
          <input
            type="range"
            aria-label={t("race.moment")}
            aria-valuetext={told}
            min={0}
            max={Math.ceil(end)}
            step={Math.max(1, Math.round(end / Math.min(moments.length, 200)))}
            // Not the moment shown: the keys must go on where nothing was noted.
            value={picked.value ?? moment.at}
            onInput={(e) => (picked.value = Number(e.currentTarget.value))}
            class="absolute inset-0 m-0 size-full cursor-crosshair appearance-none opacity-0 [&::-moz-range-thumb]:w-px [&::-webkit-slider-thumb]:h-45 [&::-webkit-slider-thumb]:w-px [&::-webkit-slider-thumb]:appearance-none"
          />
        </div>
        <div class="flex justify-between pt-1 text-2xs text-muted tabular-nums">
          <span>{t("race.start")}</span>
          <span>{lap(end / 2)}</span>
          <span>{lap(end)}</span>
        </div>
        <p class="pt-1 tabular-nums">{told}</p>
      </div>
      <section>
        <h4 class="text-[0.9375rem] font-semibold">{t("race.senders", { time: lap(moment.at) })}</h4>
        {moment.senders.length ? (
          <ul>
            {moment.senders.map((s, i) => (
              <li key={i} class="flex items-center justify-between gap-4 py-1.25">
                <div class="min-w-0">
                  <p class="truncate">{mask.address(s.ip)}</p>
                  <p class="truncate text-xs text-muted">
                    {s.client && `${s.client}, `}
                    {s.progress >= 1 ? t("peer.seed") : percent(s.progress)}
                  </p>
                </div>
                <p class="shrink-0 font-semibold tabular-nums">{speed(s.dl_speed)}</p>
              </li>
            ))}
          </ul>
        ) : (
          <Note>{t("race.no_senders")}</Note>
        )}
      </section>
    </>
  );
}
