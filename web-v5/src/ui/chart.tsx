import { useSignal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useMemo, useRef } from "preact/hooks";
import { hour, stamp } from "../format";
import { t } from "../i18n";
import { GAP, stepOf } from "../state/benchmark";

const W = 1000;
const H = 100;

export interface Line {
  name: string;
  /** Classes of its line and of its mark. */
  stroke: string;
  fill: string;
  dashed?: boolean;
  /** Null where it was not measured. */
  points: readonly { ts: number; value: number | null }[];
}

/** A round top for the scale, with room for `max`. `unit` is what a round number is of. */
export function topOf(max: number, unit = 1): number {
  if (max <= 0) return 4 * unit;
  const n = max / unit;
  const power = 10 ** Math.floor(Math.log10(n));
  return ([1, 2, 4, 5, 8].find((step) => step * power >= n) ?? 10) * power * unit;
}
/** 1024 of the unit below: sizes are round in those. */
export const byteUnit = (max: number) => 1024 ** Math.max(0, Math.floor(Math.log2(Math.max(1, max)) / 10));

/** The line, broken where nothing was measured. */
export function pathOf(points: Line["points"], from: number, to: number, top: number, step: number): string {
  let path = "";
  let before: number | null = null;
  for (const { ts, value } of points) {
    if (value === null || ts < from || ts > to) continue;
    const at = `${(((ts - from) / (to - from)) * W).toFixed(1)},${(H - (value / top) * H).toFixed(1)}`;
    path += `${before === null || ts - before > GAP * step ? "M" : "L"}${at}`;
    before = ts;
  }
  return path;
}

const TICKS = 4;
interface Frame {
  name: string;
  from: number;
  to: number;
  top: number;
  format: (value: number) => string;
  /** With a scale and the times under it. */
  large?: boolean;
  /** Places the reader can stop at. */
  stops: number;
  /** Where one stands, a share of the width, and what it says. */
  at: (stop: number) => { x: number; title: string; rows: readonly { name: string; fill?: string; value: string }[] };
  /** The stop under a share of the width. */
  near: (x: number) => number;
  children: ComponentChildren;
}
/** The plot, with a mark that follows the pointer or the arrow keys and tells the values there. */
function Plot({ name, from, to, top, format, large, stops, at, near, children }: Frame) {
  const box = useRef<HTMLDivElement>(null);
  const stop = useSignal<number | null>(null);
  /** The pointer put it there, and takes it away. */
  const pointed = useRef(false);
  const on = stop.value !== null && stop.value < stops ? stop.value : null;
  const mark = on === null ? null : at(on);
  const point = (e: PointerEvent) => {
    const edge = box.current?.getBoundingClientRect();
    if (!edge?.width || !stops) return;
    pointed.current = true;
    stop.value = near(Math.min(1, Math.max(0, (e.clientX - edge.left) / edge.width)));
  };
  const key = (e: KeyboardEvent) => {
    const now = on ?? stops - 1;
    const next = { ArrowLeft: now - 1, ArrowDown: now - 1, ArrowRight: now + 1, ArrowUp: now + 1, PageUp: now + 10, PageDown: now - 10, Home: 0, End: stops - 1 }[e.key];
    if (next === undefined || !stops) return;
    e.preventDefault();
    pointed.current = false;
    stop.value = Math.min(stops - 1, Math.max(0, next));
  };
  const long = to - from > 86_400;
  const ticks = Array.from({ length: TICKS + 1 }, (_, i) => i / TICKS);
  return (
    <div class={`flex min-h-0 flex-1 flex-col ${large ? "gap-1.5" : ""}`}>
      {/* The scale at its side has no room there. */}
      {stops > 0 && (
        <p aria-hidden="true" class={`text-2xs leading-4 text-muted tabular-nums ${large ? "md:hidden" : ""}`}>
          {format(top)}
        </p>
      )}
      <div class="flex min-h-0 flex-1 gap-2">
        {large && (
          <div aria-hidden="true" class="relative w-18 shrink-0 text-right text-xs text-muted tabular-nums max-md:hidden">
            {ticks.map((share) => (
              <span key={share} class="absolute right-0 -translate-y-1/2" style={{ top: `${(1 - share) * 100}%` }}>
                {format(top * share)}
              </span>
            ))}
          </div>
        )}
        <div
          ref={box}
          role="slider"
          tabIndex={0}
          aria-label={name}
          aria-valuemin={0}
          aria-valuemax={Math.max(0, stops - 1)}
          aria-valuenow={on ?? Math.max(0, stops - 1)}
          aria-valuetext={[mark ?? (stops ? at(stops - 1) : null)].map((m) => m && [m.title, ...m.rows.map((r) => `${r.name} ${r.value}`)].join(", ")).join("")}
          onPointerMove={point}
          onPointerDown={point}
          onPointerLeave={() => pointed.current && (stop.value = null)}
          onBlur={() => (stop.value = null)}
          onKeyDown={key}
          class="relative min-w-0 flex-1 touch-pan-y"
        >
          <svg aria-hidden="true" viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" class="absolute inset-0 size-full overflow-visible">
            {(large ? ticks : [0, 1]).map((share) => (
              <line key={share} x1={0} x2={W} y1={H * (1 - share)} y2={H * (1 - share)} class="stroke-line" vector-effect="non-scaling-stroke" />
            ))}
            {children}
          </svg>
          {mark && (
            <>
              <span aria-hidden="true" class="pointer-events-none absolute inset-y-0 w-px bg-line-strong" style={{ left: `${mark.x * 100}%` }} />
              <div
                aria-hidden="true"
                class="pointer-events-none absolute top-0 z-10 rounded-lg border border-line-strong bg-raised px-2.5 py-1.5 text-xs whitespace-nowrap shadow-lg"
                // On the side where there is room.
                style={mark.x > 0.5 ? { right: `calc(${(1 - mark.x) * 100}% + 0.5rem)` } : { left: `calc(${mark.x * 100}% + 0.5rem)` }}
              >
                <p class="text-muted">{mark.title}</p>
                {mark.rows.map((r) => (
                  <p key={r.name} class="flex items-center gap-1.5 tabular-nums">
                    {r.fill && <span class={`size-2 shrink-0 rounded-full ${r.fill}`} />}
                    <span class="text-muted">{r.name}</span>
                    <span class="ml-auto pl-2 font-semibold">{r.value}</span>
                  </p>
                ))}
              </div>
            </>
          )}
        </div>
      </div>
      {large && (
        <p aria-hidden="true" class="flex justify-between text-xs text-muted tabular-nums md:pl-20">
          {ticks.map((share, i) => (
            <span key={share} class={i % 2 ? "max-md:hidden" : ""}>
              {long ? stamp(from + (to - from) * share).split(",")[0] : hour(from + (to - from) * share)}
            </span>
          ))}
        </p>
      )}
    </div>
  );
}

export function Lines(props: { name: string; lines: readonly Line[]; from: number; to: number; format: (value: number) => string; unit?: (max: number) => number; large?: boolean }) {
  const { name, lines, from, to, format, unit, large } = props;
  const { top, paths, times } = useMemo(() => {
    const max = Math.max(0, ...lines.map((l) => l.points.reduce((most, p) => Math.max(most, p.value ?? 0), 0)));
    const top = topOf(max, unit?.(max));
    const step = stepOf(lines[0]?.points ?? []);
    return { top, paths: lines.map((l) => pathOf(l.points, from, to, top, step)), times: (lines[0]?.points ?? []).map((p) => p.ts) };
  }, [lines, from, to]);
  return (
    <Plot
      name={name}
      from={from}
      to={to}
      top={top}
      format={format}
      large={large}
      stops={times.length}
      at={(i) => ({
        x: Math.min(1, Math.max(0, ((times[i] ?? from) - from) / (to - from))),
        title: stamp(times[i] ?? from),
        rows: lines.map((l) => ({ name: l.name, fill: lines.length > 1 ? l.fill : undefined, value: l.points[i]?.value == null ? t("bench.not_measured") : format(l.points[i]?.value ?? 0) })),
      })}
      near={(x) => {
        const ts = from + x * (to - from);
        const next = times.findIndex((at) => at >= ts);
        if (next <= 0) return next ? times.length - 1 : 0;
        return ts - (times[next - 1] ?? 0) < (times[next] ?? 0) - ts ? next - 1 : next;
      }}
    >
      {paths.map((d, i) => (
        <path key={lines[i]?.name} d={d} class={`fill-none stroke-2 ${lines[i]?.stroke}`} stroke-dasharray={lines[i]?.dashed ? "4 4" : undefined} stroke-linejoin="round" vector-effect="non-scaling-stroke" />
      ))}
    </Plot>
  );
}

/** Parts of the span, each a stack of what the names say. */
export function Bars(props: { name: string; names: readonly { name: string; fill: string; bar: string }[]; bars: readonly (readonly number[])[]; from: number; to: number; format: (value: number) => string }) {
  const { name, names, bars, from, to, format } = props;
  const top = Math.max(1, ...bars.map((b) => b.reduce((sum, n) => sum + n, 0)));
  const wide = W / bars.length;
  const each = (to - from) / bars.length;
  return (
    <Plot
      name={name}
      from={from}
      to={to}
      top={top}
      format={format}
      stops={bars.length}
      at={(i) => ({
        x: (i + 0.5) / bars.length,
        title: t("bench.from_to", { from: stamp(from + i * each), to: to - from > 86_400 ? stamp(from + (i + 1) * each) : hour(from + (i + 1) * each) }),
        rows: names.map((n, k) => ({ name: n.name, fill: n.fill, value: format(bars[i]?.[k] ?? 0) })),
      })}
      near={(x) => Math.min(bars.length - 1, Math.floor(x * bars.length))}
    >
      {bars.map((bar, i) => {
        let under = 0;
        return bar.map((n, k) => {
          const high = (n / top) * H;
          under += high;
          return high > 0 && <rect key={`${i} ${k}`} x={i * wide + wide * 0.1} width={wide * 0.8} y={H - under} height={high} class={names[k]?.bar} />;
        });
      })}
    </Plot>
  );
}
