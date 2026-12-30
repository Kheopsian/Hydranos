import { Check, X } from "lucide-preact";
import { usePolled } from "../../../api/poll";
import { lap, moment } from "../../../format";
import { t } from "../../../i18n";
import { atLeastOne } from "../../../state/detail";
import { lengthOf, readWaits, type Stand, type Wait } from "../../../state/workflows";
import { condition, current, does, spell } from "../../workflow-words";
import { Note } from "./parts";

/** What it says only changes with time, or when a workflow runs. */
const LOOK_MS = 60_000;

/** The workflows that act on a torrent once enough time has passed. */
export function Waits({ hash, engine }: { hash: string; engine: string }) {
  const { data, failed } = usePolled(() => readWaits(hash, engine), LOOK_MS).value;
  if (!data) return failed ? <Note>{t("wf.wait_unread")}</Note> : <div aria-busy="true" class="h-16 animate-pulse rounded-lg bg-raised" />;
  return (
    <>
      {failed && <Note>{t("wf.wait_unread")}</Note>}
      {!data.workflows.length && <Note>{t("wf.wait_none")}</Note>}
      <ul class="divide-y divide-line">
        {data.workflows.map((wait) => (
          <li key={wait.id} class="flex flex-col gap-1 py-2.5 first:pt-1">
            <p class="font-semibold wrap-anywhere">{wait.name}</p>
            <p class="text-muted wrap-anywhere">{does(wait.then)}</p>
            <p>{when(wait, data.computed_at)}</p>
            <ul class="flex flex-col gap-1.5 pt-1">
              {wait.conditions.map((stand, i) => (
                <Line key={i} stand={stand} now={data.computed_at} />
              ))}
            </ul>
          </li>
        ))}
      </ul>
    </>
  );
}

function when({ ready, fires_at }: Wait, now: number): string {
  if (ready) return t("wf.wait_ready");
  if (fires_at === null) return t("wf.wait_blocked");
  return t("wf.wait_acts", { date: moment(fires_at), time: atLeastOne(fires_at - now) });
}

function Line({ stand, now }: { stand: Stand; now: number }) {
  const { holds, for_secs, due } = stand;
  const counting = for_secs !== undefined && due !== undefined;
  const done = counting ? Math.min(for_secs, Math.max(0, now - (stand.since ?? now))) : 0;
  const Icon = holds ? Check : X;
  return (
    <li class="flex gap-2">
      <Icon size={14} role="img" aria-label={t(holds ? "wf.wait_true" : "wf.wait_false")} class={`mt-0.5 shrink-0 ${holds ? "text-good" : "text-muted"}`} />
      <div class="min-w-0 flex-1">
        <div class="flex flex-wrap justify-between gap-x-3">
          <span class="wrap-anywhere">{condition(stand)}</span>
          <span class="text-muted wrap-anywhere tabular-nums">
            {counting ? t("wf.wait_since", { done: lap(done), time: spell(lengthOf(for_secs)) }) : t("wf.wait_now", { value: current(stand) })}
          </span>
        </div>
        {counting && (
          <div aria-hidden="true" class="mt-1 h-1 rounded-full bg-raised">
            <div class="h-full rounded-full bg-accent" style={{ width: `${(done / (for_secs || 1)) * 100}%` }} />
          </div>
        )}
      </div>
    </li>
  );
}
