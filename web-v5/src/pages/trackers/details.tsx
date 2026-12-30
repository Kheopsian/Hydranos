import { useSignal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useEffect } from "preact/hooks";
import { bytes, count, decimal, NONE, speed } from "../../format";
import { t } from "../../i18n";
import { acknowledge, type Tracker, uploadOf } from "../../state/announce";
import { every } from "../../state/drain";
import type { Point } from "../../state/roles";
import { Side } from "../../ui/side";
import { UploadGraph } from "../overview/graph";
import { ErrorsDialog } from "./errors";
import { faultWords, hours, nameOf, roleOf } from ".";

/** One tracker: what is wrong, its figures, its upload. */
export function Details({ tracker, onClose }: { tracker: Tracker; onClose: () => void }) {
  const { host, torrents, seedSize, uploaded, downloaded } = tracker;
  const reading = useSignal(false);
  const figures: [string, string][] = [
    [t("header.upload"), speed(tracker.upload)],
    [t("header.download"), speed(tracker.download)],
    [t("trackers.uploaded"), bytes(uploaded)],
    // Without a download there is nothing to divide by.
    [t("torrent.ratio"), uploaded !== null && downloaded ? decimal(uploaded / downloaded) : NONE],
  ];
  return (
    <Side
      title={tracker.name}
      about={[
        t("header.torrents", { count: torrents, n: count(torrents) }),
        ...(seedSize ? [t("trackers.seeding", { size: bytes(seedSize) })] : []),
      ].join(", ")}
      onClose={onClose}
    >
      <div class="flex flex-col gap-4 text-[0.8125rem]">
        <Standing tracker={tracker} onRead={() => (reading.value = true)} />
        <dl class="grid grid-cols-2 gap-y-3 sm:grid-cols-4">
          {figures.map(([label, value]) => (
            <div key={label}>
              <dt class="text-xs text-muted">{label}</dt>
              <dd class="text-sm font-semibold tabular-nums">{value}</dd>
            </div>
          ))}
          <p class="col-span-full -mt-1 text-xs text-muted">{t("trackers.first_only")}</p>
        </dl>
        <Upload host={host} name={tracker.name} />
        {tracker.figures.length > 1 && <ByEngine tracker={tracker} />}
        <dl class="border-t border-line">
          <Setting label={t("trackers.min_seed_long")} hint={t(minSeedHint(tracker.min_seed_hours))}>
            {hours(tracker.min_seed_hours)}
          </Setting>
          <Setting label={t("trackers.passkey")} hint={t(tracker.passkey_unplaced ? "trackers.passkey_unplaced" : tracker.passkey_set ? "trackers.passkey_set" : "trackers.passkey_own")} />
          <Setting label={t("trackers.families")}>
            {tracker.ip_mode === "v4" || tracker.ip_mode === "v6" ? t(`trackers.only_${tracker.ip_mode}`) : t("trackers.families_all")}
          </Setting>
        </dl>
      </div>
      {reading.value && <ErrorsDialog host={host} name={tracker.name} onClose={() => (reading.value = false)} />}
    </Side>
  );
}

/** Nothing declared protects its torrents, 0 releases them. */
const minSeedHint = (declared: number) =>
  declared < 0 ? "trackers.min_seed_none" : declared ? "trackers.min_seed_hint" : "trackers.min_seed_zero";

function Setting(props: { label: string; hint?: string; children?: ComponentChildren }) {
  return (
    <div class="flex min-h-13 items-center gap-3 border-b border-line py-2">
      <dt class="min-w-0 flex-1">
        <span class="block font-semibold">{props.label}</span>
        {props.hint && <span class="block text-xs text-muted">{props.hint}</span>}
      </dt>
      <dd>{props.children}</dd>
    </div>
  );
}

/** What is wrong in words, and what can be done about it. */
function Standing({ tracker, onRead }: { tracker: Tracker; onRead: () => void }) {
  const { host, standing, faults, unlisted, errors } = tracker;
  const busy = useSignal(false);
  const failed = useSignal(false);
  const alert = standing === "red" || standing === "amber";
  if (!errors && !alert && standing !== "muted" && !unlisted) return null;
  const press = async () => {
    busy.value = true;
    failed.value = false;
    try {
      await acknowledge(host, standing !== "muted");
    } catch {
      failed.value = true;
    }
    busy.value = false;
  };
  const refused = faults.some((f) => f.classes.some((c) => c.class === "invalid_passkey"));
  const button = "h-11 cursor-pointer rounded-lg border border-line-strong px-3 font-semibold hover:bg-raised aria-disabled:opacity-60 md:h-8.5";
  return (
    <section class={`rounded-lg border p-3.5 ${standing === "red" ? "border-bad/60" : alert ? "border-warn/60" : "border-line-strong"}`}>
      <h3 class="text-sm font-semibold">{t(standing === "ok" || standing === "never" ? "trackers.some_errors" : `trackers.${standing}_title`)}</h3>
      {unlisted && (
        <p class="pt-1">
          {(tracker.ip_mode === "v4" || tracker.ip_mode === "v6") && tracker.ip_mode !== unlisted.family
            ? t(`trackers.pinned_${tracker.ip_mode}`)
            : t(`trackers.unlisted_${unlisted.family}`, { engine: nameOf(unlisted.engine) })}
        </p>
      )}
      {refused && standing === "red" && <p class="pt-1">{t("trackers.refused")}</p>}
      {!!errors && (
        <ul class="pt-1">
          {faults.map(({ engine, classes }) => (
            <li key={engine}>
              {t("trackers.last_hour", {
                engine: nameOf(engine),
                what: classes.map((c) => faultWords(c.class, c.count)).join(", "),
              })}
            </li>
          ))}
        </ul>
      )}
      {(standing === "amber" || standing === "failing") && (
        <p class="pt-1 text-muted">{t(!tracker.answered ? "trackers.silent_hint" : "trackers.amber_hint")}</p>
      )}
      {standing === "muted" && <p class="pt-1 text-muted">{t("trackers.muted_hint")}</p>}
      <div class="flex flex-wrap gap-2 pt-3">
        {!!errors && (
          <button type="button" onClick={onRead} class={button}>
            {t("trackers.read")}
          </button>
        )}
        {(alert || standing === "muted") && (
          <button type="button" aria-disabled={busy.value} onClick={() => !busy.value && void press()} class={button}>
            {t(standing === "muted" ? "trackers.unmute" : "trackers.mute")}
          </button>
        )}
      </div>
      {failed.value && (
        <p role="alert" class="pt-2 text-bad">
          {t("trackers.mute_failed")}
        </p>
      )}
    </section>
  );
}

const SPANS = { hour: 3600, day: 86_400 } as const;

function Upload({ host, name }: { host: string; name: string }) {
  const span = useSignal<keyof typeof SPANS>("hour");
  const read = useSignal<{ points: Point[]; to: number; span: number } | null>(null);
  const failed = useSignal(false);
  const seconds = SPANS[span.value];
  useEffect(() => {
    let late = false;
    const stop = every(async () => {
      try {
        const points = await uploadOf(host, seconds, roleOf);
        if (late) return;
        read.value = { points, to: Date.now() / 1000, span: seconds };
        failed.value = false;
      } catch {
        if (!late) failed.value = true;
      }
    }, 30_000);
    return () => {
      late = true;
      stop();
    };
  }, [seconds]);
  // Not the one of the other span, while this one is read.
  const now = read.value?.span === seconds ? read.value : null;
  return (
    <section>
      <div class="flex items-center gap-2 pb-1">
        <h3 class="flex-1 font-semibold">{t("header.upload")}</h3>
        {(["hour", "day"] as const).map((of) => (
          <button
            key={of}
            type="button"
            aria-pressed={span.value === of}
            onClick={() => (span.value = of)}
            class="h-11 cursor-pointer rounded-md px-2.5 text-xs text-muted aria-pressed:bg-raised aria-pressed:font-semibold aria-pressed:text-text md:h-7"
          >
            {t(`trackers.span_${of}`)}
          </button>
        ))}
      </div>
      <div class="relative h-16">
        {now && now.points.length > 1 ? (
          <UploadGraph points={now.points} to={now.to} span={now.span} label={t("trackers.graph", { host: name })} />
        ) : (
          <p class="pt-5 text-center text-muted">
            {failed.value ? t("trackers.graph_failed") : now ? t("trackers.graph_empty") : ""}
          </p>
        )}
      </div>
      {failed.value && now && now.points.length > 1 && <p class="pt-1 text-xs text-bad">{t("trackers.graph_stale")}</p>}
    </section>
  );
}

function ByEngine({ tracker }: { tracker: Tracker }) {
  return (
    <table class="w-full text-right tabular-nums">
      <thead class="text-xs text-muted">
        <tr>
          <th scope="col" class="py-1 text-left font-normal">
            {t("add.engine")}
          </th>
          <th scope="col" class="pl-2 font-normal">
            {t("header.upload")}
          </th>
          <th scope="col" class="pl-2 font-normal">
            {t("trackers.uploaded")}
          </th>
          <th scope="col" class="pl-2 font-normal">
            {t("torrent.ratio")}
          </th>
        </tr>
      </thead>
      <tbody>
        {tracker.figures.map((f) => (
          <tr key={f.engine}>
            <th scope="row" class="py-0.75 text-left font-normal">
              {nameOf(f.engine)}
            </th>
            <td class="pl-2">{speed(f.upload_rate)}</td>
            <td class="pl-2">{bytes(f.cum_uploaded)}</td>
            <td class="pl-2">{f.cum_downloaded ? decimal(f.cum_uploaded / f.cum_downloaded) : NONE}</td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}
