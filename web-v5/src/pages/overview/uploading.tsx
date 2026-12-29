import type { ComponentChildren } from "preact";
import { api } from "../../api/client";
import { usePolled } from "../../api/poll";
import type { EngineSamples, Sample, Status } from "../../api/types";
import { bytes, speed } from "../../format";
import { t } from "../../i18n";
import { type ByRole, history } from "../../state/roles";
import { Card } from "../../ui/card";
import { UploadGraph } from "./graph";

/** Points in the hour. Above 5 s each, so that every series shares its buckets. */
const POINTS = 120;

async function lastHour() {
  const end = Math.floor(Date.now() / 1000);
  const query = `start=${end - 3600}&end=${end}&points=${POINTS}`;
  const [samples, extra] = await Promise.all([
    api<Sample[]>(`/api/benchmark/range?${query}`),
    api<EngineSamples>(`/api/benchmark/engines?${query}`),
  ]);
  return { samples, extra };
}

export function Uploading({ s, roles }: { s: Status; roles: ByRole }) {
  const past = usePolled(lastHour, 30_000).value;
  const points = past.data ? history(past.data.samples, past.data.extra, s.engines) : [];
  // The line ends on the figure above it. Not across a gap in the history,
  // which would draw a slope that never happened.
  const newest = points.at(-1);
  const now = Math.max(Date.now() / 1000, newest?.ts ?? 0);
  if (newest && now - newest.ts < 120) {
    points.push({ ts: now, race: roles.race.upload, hoard: roles.hoard.upload });
  }
  return (
    <Card label={t("overview.uploading_now")} class="order-1">
      <div class="flex flex-wrap items-end gap-x-8 gap-y-2">
        <div>
          <p class="text-[0.8125rem] text-muted">{t("overview.uploading_now")}</p>
          <p class="text-3xl leading-9 font-bold tracking-tight tabular-nums full:text-[2.5rem] full:leading-12">
            {speed(roles.race.upload + roles.hoard.upload)}
          </p>
        </div>
        <Figure class="ml-auto text-right md:hidden" label={t("overview.downloading")}>
          {speed(roles.race.download + roles.hoard.download)}
        </Figure>
        <Figure label={t("nav.race")} color="text-race" class="max-md:w-[45%]">
          {speed(roles.race.upload)}
        </Figure>
        <Figure label={t("nav.hoard")} color="text-hoard">
          {speed(roles.hoard.upload)}
        </Figure>
        <Figure class="max-md:w-full md:ml-auto md:text-right" label={t("overview.today")}>
          <span title={t("header.today_hint")}>
            {t("overview.today_value", { up: bytes(s.day_uploaded), down: bytes(s.day_downloaded) })}
          </span>
        </Figure>
        {/* The header has no room for the totals on a phone. */}
        <Figure class="w-full md:hidden" label={t("overview.all_time")}>
          {t("overview.today_value", {
            up: bytes(s.baseline.global_uploaded),
            down: bytes(s.baseline.global_downloaded),
          })}
        </Figure>
      </div>
      <div class="relative mt-3 min-h-16 flex-1 md:min-h-36">
        {points.length > 1 ? (
          <UploadGraph points={points} to={now} />
        ) : (
          (past.data || past.failed) && (
            <p class="flex h-full items-center justify-center text-center text-muted">
              {t(past.failed ? "overview.graph_error" : "overview.graph_empty")}
            </p>
          )
        )}
      </div>
      <div class="mt-1 flex justify-between text-xs text-muted">
        <span>{t("overview.hour_ago")}</span>
        <span class="max-md:hidden">{t("overview.half_hour")}</span>
        <span>{t("overview.now")}</span>
      </div>
    </Card>
  );
}

function Figure(props: {
  label: string;
  children: ComponentChildren;
  color?: string;
  class?: string;
}) {
  return (
    <div class={props.class}>
      <p class={`text-[0.8125rem] ${props.color ? `font-semibold ${props.color}` : "text-muted"}`}>
        {props.label}
      </p>
      <p class="text-[0.9375rem] font-semibold tabular-nums">{props.children}</p>
    </div>
  );
}
