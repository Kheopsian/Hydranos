import { useSignal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useEffect, useMemo, useRef } from "preact/hooks";
import { onFrame, status } from "../../api/stream";
import type { Status } from "../../api/types";
import { bytes, count, figure, percent, speed, stamp } from "../../format";
import { t } from "../../i18n";
import { type Announces, announcesOf, eventBars, noteCache, type Past, pauseOf, RACE_EVENTS, readPast, readRecent, smooth, type Span, SPANS, volumes } from "../../state/benchmark";
import { every } from "../../state/drain";
import { byRole } from "../../state/roles";
import { BUTTON } from "../../ui/button";
import { Card } from "../../ui/card";
import { Bars, byteUnit, type Line, Lines } from "../../ui/chart";
import { Compare } from "./compare";
import { KeepUp } from "./keep-up";
import { SpeedTest } from "./speed-test";

const RACE = { stroke: "stroke-race", fill: "bg-race", bar: "fill-race" };
const HOARD = { stroke: "stroke-hoard", fill: "bg-hoard", bar: "fill-hoard" };
const EVENTS = {
  added: { fill: "bg-race", bar: "fill-race" },
  completed: { fill: "bg-good", bar: "fill-good" },
  first_upload: { fill: "bg-accent", bar: "fill-accent" },
};
/** The announces go out in waves. */
const WAVE = 300;
/** Sooner than the next reading of a long span. */
const AGAIN_MS = 10_000;

export function Benchmark() {
  const span = useSignal<Span>("24h");
  const past = useSignal<Past | null>(null);
  const failed = useSignal(false);
  const announces = useSignal<Announces | null>(null);
  const unread = useSignal(false);
  const comparing = useSignal(false);
  const opener = useRef<HTMLButtonElement>(null);
  const known = status.value !== null;
  const chosen = span.value;
  useEffect(() => {
    if (!known) return;
    let late = false;
    let again: ReturnType<typeof setTimeout> | undefined;
    const read = async () => {
      clearTimeout(again);
      try {
        const got = await readPast(chosen, status.value?.engines ?? []);
        if (late) return;
        past.value = got;
        failed.value = false;
      } catch {
        if (late) return;
        failed.value = true;
        again = setTimeout(() => !document.hidden && void read(), AGAIN_MS);
      }
    };
    const stop = every(read, pauseOf(chosen));
    return () => {
      late = true;
      clearTimeout(again);
      stop();
    };
  }, [chosen, known]);
  useEffect(
    () =>
      every(async () => {
        try {
          announces.value = announcesOf(await readRecent());
          unread.value = false;
        } catch {
          announces.value = null;
          unread.value = true;
        }
      }, 15_000),
    [],
  );
  useEffect(
    () =>
      onFrame<Status>("status_snapshot", ({ performance }) => {
        if (performance?.read_cache) noteCache(performance.read_cache);
      }),
    [],
  );
  const s = status.value;
  const read = past.value;
  if (!s) return <div aria-busy="true" class="h-80 animate-pulse rounded-xl border border-line bg-surface" />;
  return (
    <div class="flex flex-col gap-3 text-[0.8125rem] wide:gap-3.5">
      <div class="flex flex-wrap items-center gap-x-3.5 gap-y-2">
        <div role="group" aria-label={t("bench.span")} class="flex rounded-lg border border-line bg-surface p-0.5">
          {(Object.keys(SPANS) as Span[]).map((of) => (
            <button
              key={of}
              type="button"
              aria-pressed={chosen === of}
              onClick={() => (span.value = of)}
              class="h-10 cursor-pointer rounded-md px-2.5 text-muted aria-pressed:bg-raised aria-pressed:font-semibold aria-pressed:text-text md:h-7.5"
            >
              {t(`bench.span_${of}`)}
            </button>
          ))}
        </div>
        {read && <p class="text-muted tabular-nums">{t("bench.from_to", { from: stamp(read.from), to: stamp(read.to) })}</p>}
        <button ref={opener} type="button" aria-expanded={comparing.value} onClick={() => (comparing.value = !comparing.value)} class={`${BUTTON} md:ml-auto`}>
          {t("bench.compare")}
        </button>
      </div>
      {comparing.value && (
        <Compare
          span={SPANS[chosen]}
          onClose={() => {
            comparing.value = false;
            opener.current?.focus();
          }}
        />
      )}
      {failed.value && (
        <p role="alert" class="text-bad">
          {t(read ? "bench.stale" : "bench.unread")}
        </p>
      )}
      <div class="grid gap-3 lg:grid-cols-[minmax(0,1fr)_21rem] wide:grid-cols-[minmax(0,1fr)_24.5rem] wide:gap-3.5 full:grid-cols-[minmax(0,1fr)_30rem] huge:grid-cols-[minmax(0,1fr)_42rem] huge:items-start">
        <Upload s={s} read={read} busy={read?.span !== chosen && !failed.value} />
        <KeepUp performance={s.performance} announces={announces.value} unread={unread.value} />
        <div class="grid gap-3 sm:grid-cols-2 lg:col-span-2 xl:grid-cols-3 wide:gap-3.5 huge:col-span-1">{read && <Charts read={read} performance={s.performance} />}</div>
        <SpeedTest />
      </div>
    </div>
  );
}

function Upload({ s, read, busy }: { s: Status; read: Past | null; busy: boolean }) {
  const roles = byRole(s.engines);
  const lines = useMemo<Line[]>(
    () =>
      (["race", "hoard"] as const).map((role) => ({
        name: t(`nav.${role}`),
        ...(role === "race" ? RACE : HOARD),
        points: (read?.upload ?? []).map((p) => ({ ts: p.ts, value: p[role] })),
      })),
    [read, t("nav.race")],
  );
  return (
    <Card label={t("bench.upload")}>
      <div class="flex flex-wrap items-center gap-x-4 gap-y-1 pb-3">
        <h2 class="flex-1 text-base font-semibold whitespace-nowrap">{t("bench.upload")}</h2>
        {(["race", "hoard"] as const).map((role) => (
          <p key={role} class="flex items-center gap-1.5 text-muted tabular-nums">
            <Dot fill={role === "race" ? RACE.fill : HOARD.fill} />
            {t("bench.now", { name: t(`nav.${role}`), speed: speed(roles[role].upload) })}
          </p>
        ))}
      </div>
      <div aria-busy={busy} class={`flex min-h-52 flex-1 flex-col huge:min-h-80 ${busy ? "opacity-60" : ""}`}>
        {read && read.upload.length > 1 ? (
          <Lines name={t("bench.upload")} lines={lines} from={read.from} to={read.to} format={speed} unit={byteUnit} large />
        ) : (
          <Empty>{read ? t("bench.empty") : ""}</Empty>
        )}
      </div>
    </Card>
  );
}

const Empty = ({ children }: { children: ComponentChildren }) => <p class="flex flex-1 items-center justify-center text-center text-muted">{children}</p>;
const Dot = ({ fill }: { fill: string }) => <span aria-hidden="true" class={`size-2 shrink-0 rounded-full ${fill}`} />;

function Charts({ read, performance }: { read: Past; performance: Status["performance"] }) {
  const { from, to, samples } = read;
  const language = t("nav.race");
  const both = [
    { name: t("nav.race"), ...RACE },
    { name: t("nav.hoard"), ...HOARD },
  ] as const;
  const made = useMemo(() => {
    const line = (value: (s: Past["samples"][number]) => number | null) => samples.map((s) => ({ ts: s.ts, value: value(s) }));
    const sent = volumes(read.upload, from, to);
    return {
      sent: sent.map((b) => [b.race, b.hoard]),
      total: sent.reduce((sum, b) => sum + b.race + b.hoard, 0),
      peers: (["race", "hoard"] as const).map((role, i) => ({ ...both[i as 0 | 1], points: read.peers.map((p) => ({ ts: p.ts, value: p[role] })) })),
      announces: [
        { ...both[0], points: smooth(line((s) => s.race_announce_rate ?? 0) as { ts: number; value: number }[], WAVE) },
        { ...both[1], points: smooth(line((s) => s.hoard_announce_rate ?? 0) as { ts: number; value: number }[], WAVE) },
        // 0 is what a version that did not know it wrote.
        { name: t("bench.needed"), stroke: "stroke-muted", fill: "bg-muted", dashed: true, points: line((s) => s.hoard_announce_needed || null) },
      ],
      events: eventBars(read.events, from, to),
      wait: [{ name: t("bench.wait"), stroke: "stroke-accent", fill: "bg-accent", points: line((s) => s.iowait_pct ?? null) }],
      misses: [{ name: t("bench.misses"), stroke: "stroke-accent", fill: "bg-accent", points: line((s) => s.arc_miss_per_sec ?? null) }],
    };
  }, [read, language]);
  const some = samples.length > 1;
  const kinds = RACE_EVENTS.map((e) => ({ name: t(`bench.event_${e}`), ...EVENTS[e] }));
  const span = { from, to };
  return (
    <>
      <Small name={t("bench.sent")} note={bytes(made.total)} keys={both} some={some}>
        <Bars name={t("bench.sent")} names={both} bars={made.sent} {...span} format={bytes} />
      </Small>
      <Small name={t("bench.peers")} keys={both} some={some}>
        <Lines name={t("bench.peers")} lines={made.peers} {...span} format={count} />
      </Small>
      <Small name={t("bench.announces")} keys={made.announces} some={some}>
        <Lines name={t("bench.announces")} lines={made.announces} {...span} format={(n) => t("bench.per_second", { n: figure(n) })} />
      </Small>
      <Small name={t("bench.events")} keys={kinds} some={read.events.length > 0} empty={t("bench.no_events")}>
        <Bars name={t("bench.events")} names={kinds} bars={made.events} {...span} format={count} />
      </Small>
      {performance?.has_iowait !== false && (
        <Small name={t("bench.wait")} some={some}>
          <Lines name={t("bench.wait")} lines={made.wait} {...span} format={(n) => percent(n / 100, 1)} />
        </Small>
      )}
      {performance?.zfs !== false && (
        <Small name={t("bench.misses")} some={some}>
          <Lines name={t("bench.misses")} lines={made.misses} {...span} format={(n) => t("bench.per_second", { n: figure(n) })} />
        </Small>
      )}
    </>
  );
}

function Small(props: { name: string; note?: string; keys?: readonly { name: string; fill: string }[]; some: boolean; empty?: string; children: ComponentChildren }) {
  return (
    <Card label={props.name}>
      <div class="flex flex-wrap items-center gap-x-3 gap-y-0.5 pb-2.5">
        <h2 class="flex-1 font-semibold whitespace-nowrap">{props.name}</h2>
        {props.note && <p class="font-semibold tabular-nums">{props.note}</p>}
        {props.keys?.map((k) => (
          <p key={k.name} class="flex items-center gap-1.5 text-xs text-muted">
            <Dot fill={k.fill} />
            {k.name}
          </p>
        ))}
      </div>
      <div class="flex h-28 flex-col huge:h-44">{props.some ? props.children : <Empty>{props.empty ?? t("bench.empty")}</Empty>}</div>
    </Card>
  );
}
