import { useSignal } from "@preact/signals";
import { useEffect, useId } from "preact/hooks";
import { linkSpeed, moment } from "../../format";
import { t } from "../../i18n";
import { every } from "../../state/drain";
import { huge } from "../../state/screen";
import { canTest, measured, ofTheWeek, readSpeedTests, runSpeedTest, type SpeedTest as Test, speedTests, testDone, testFailed, testing } from "../../state/speed-test";
import { BUTTON } from "../../ui/button";
import { Card } from "../../ui/card";

/** What the link can do, asked for here or by the daemon at its own times. */
export function SpeedTest() {
  const id = useId();
  const open = useSignal(false);
  const unread = useSignal(false);
  useEffect(
    () =>
      every(async () => {
        try {
          await readSpeedTests();
          unread.value = false;
        } catch {
          unread.value = true;
        }
      }, 60_000),
    [],
  );
  const tests = speedTests.value;
  const last = tests?.[0];
  const all = huge.value || open.value;
  const off = testing.value || !canTest.value;
  const failed = testFailed.value;
  const done = testDone.value;
  const week = tests && ofTheWeek(tests);
  return (
    <Card label={t("speed.title")} class="lg:col-span-2 huge:col-span-1">
      <div class="flex flex-wrap items-center gap-x-6 gap-y-3">
        <div class="min-w-0 flex-1 basis-60">
          <h2 class="text-sm font-semibold">{t("speed.title")}</h2>
          <p class="text-muted">{t("speed.about")}</p>
        </div>
        {last && !huge.value && (
          <div>
            <dl class="flex gap-6">
              <Latest name={t("header.upload")} mbps={last.ul_mbps} />
              <Latest name={t("header.download")} mbps={last.dl_mbps} />
            </dl>
            <p class="text-xs text-muted tabular-nums">{moment(last.ts)}</p>
          </div>
        )}
        <div class="flex gap-2">
          {!huge.value && (
            <button type="button" aria-expanded={open.value} aria-controls={id} onClick={() => (open.value = !open.value)} class={BUTTON}>
              {t("speed.week")}
            </button>
          )}
          <button type="button" aria-disabled={off} onClick={() => !off && void runSpeedTest()} class={BUTTON}>
            {t(testing.value ? "speed.running" : "speed.run")}
          </button>
        </div>
      </div>
      <p role="status" class="pt-2 text-muted empty:hidden">
        {testing.value ? t("speed.now") : !canTest.value ? t("speed.none_set") : ""}
        {done && <span class="sr-only">{t("speed.done", { up: linkSpeed(measured(done.ul_mbps)), down: linkSpeed(measured(done.dl_mbps)) })}</span>}
      </p>
      {failed && (
        <p role="alert" class="pt-2 text-bad wrap-anywhere">
          {"known" in failed ? t(`speed.${failed.known}`) : t("speed.failed", { reason: failed.reason })}
        </p>
      )}
      {unread.value && (
        <p role="alert" class="pt-2 text-bad">
          {t("speed.unread")}
        </p>
      )}
      <div id={id} hidden={!all}>
        {all && week && (week.length ? <Week tests={week} /> : <p class="pt-4 text-muted">{t("speed.none")}</p>)}
      </div>
    </Card>
  );
}

function Latest({ name, mbps }: { name: string; mbps: number }) {
  return (
    <div>
      <dt class="text-xs text-muted">{name}</dt>
      <dd class="text-sm font-semibold tabular-nums">{linkSpeed(measured(mbps))}</dd>
    </div>
  );
}

function Week({ tests }: { tests: readonly Test[] }) {
  return (
    <div class="max-h-120 overflow-y-auto pt-3">
      <table class="w-full text-right tabular-nums">
        <caption class="pb-2 text-left text-xs text-muted">{t("speed.table")}</caption>
        <thead class="text-xs text-muted">
          <tr>
            <th scope="col" class="py-2 text-left font-normal">
              {t("speed.when")}
            </th>
            <th scope="col" class="pl-4 font-normal">
              {t("header.upload")}
            </th>
            <th scope="col" class="pl-4 font-normal">
              {t("header.download")}
            </th>
          </tr>
        </thead>
        <tbody>
          {tests.map((r) => (
            <tr key={r.ts} class="border-t border-line">
              <th scope="row" class="py-2 text-left font-normal">
                {moment(r.ts)}
              </th>
              <Cell mbps={r.ul_mbps} torrents={r.ul_torrent_mbps} />
              <Cell mbps={r.dl_mbps} torrents={r.dl_torrent_mbps} />
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function Cell({ mbps, torrents }: { mbps: number; torrents: number }) {
  return (
    <td class="py-2 pl-4 whitespace-nowrap">
      <span class="font-semibold">{linkSpeed(measured(mbps))}</span>
      {torrents >= 1 && <span class="block text-xs text-muted">{t("speed.torrents", { speed: linkSpeed(torrents), all: linkSpeed(mbps + torrents) })}</span>}
    </td>
  );
}
