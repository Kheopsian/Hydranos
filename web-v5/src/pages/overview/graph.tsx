import type { Point } from "../../state/roles";
import { t } from "../../i18n";

const W = 1000;
const H = 100;

/** `line` along the top of a layer, `area` from there down to the axis. */
export function layer(
  points: readonly Point[],
  height: (p: Point) => number,
  from: number,
  to: number,
  top: number,
): { line: string; area: string } {
  const xy = points.map((p) => {
    const x = ((p.ts - from) / (to - from)) * W;
    const y = H - (height(p) / top) * H;
    return `${x.toFixed(1)},${y.toFixed(1)}`;
  });
  const start = xy[0]?.split(",")[0];
  const end = xy.at(-1)?.split(",")[0];
  const line = `M${xy.join("L")}`;
  return { line, area: `${line}L${end},${H}L${start},${H}Z` };
}

/** Upload over the last hour, or another span in seconds, race stacked on hoard. */
export function UploadGraph(props: { points: readonly Point[]; to: number; span?: number; label?: string }) {
  const { points, to } = props;
  const from = to - (props.span ?? 3600);
  const shown = points.filter((p) => p.ts >= from && p.ts <= to);
  // Room above the highest point, and a flat line rather than 0/0 when idle.
  const top = Math.max(1, ...shown.map((p) => p.race + p.hoard)) * 1.15;
  const race = layer(shown, (p) => p.race + p.hoard, from, to, top);
  const hoard = layer(shown, (p) => p.hoard, from, to, top);
  return (
    <svg
      role="img"
      aria-label={props.label ?? t("overview.graph")}
      viewBox={`0 0 ${W} ${H}`}
      preserveAspectRatio="none"
      class="absolute inset-0 size-full"
    >
      <path d={race.area} class="fill-race opacity-20" />
      {/* Painted over the race layer, which reaches down to the axis. */}
      <path d={hoard.area} class="fill-surface" />
      <path d={hoard.area} class="fill-hoard opacity-35" />
      <path d={race.line} class="fill-none stroke-race stroke-2" vector-effect="non-scaling-stroke" />
      <path d={hoard.line} class="fill-none stroke-hoard stroke-2" vector-effect="non-scaling-stroke" />
    </svg>
  );
}
