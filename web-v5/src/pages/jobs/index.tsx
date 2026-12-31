import { useSignal } from "@preact/signals";
import { ArrowRight, Ban, Check, CircleAlert } from "lucide-preact";
import type { ComponentChildren } from "preact";
import { useEffect, useRef } from "preact/hooks";
import { status } from "../../api/stream";
import { bytes, count, moment, percent } from "../../format";
import { t } from "../../i18n";
import { every } from "../../state/drain";
import { active, canStop, ended, failureOf, type Job, jobsUnread, MOST, movesFiles, called, placeOf, readJobs, stopJob, unsettled } from "../../state/jobs";
import { mask } from "../../state/private";
import { linkTo } from "../../state/route";
import { BUTTON } from "../../ui/button";
import { Dialog, DialogButton } from "../../ui/dialog";
import { useSaving } from "../../ui/saving";
import { Reason, Retry } from "./retry";

const LOOK_MS = 2000;
/** Failures shown as cards. A disk that is full can stop hundreds. */
const FEW = 3;
const FIRST = 50;

/** A count of its own kind: a tracker has torrents, the rest is data. */
const amount = ({ type }: Job, n: number) => (type === "tracker_rehost" ? t("nodes.torrents", { count: n, n: count(n) }) : bytes(n));
/** A list that is full can have more behind it. */
const howMany = (n: number, full: boolean) => `${count(n)}${full ? "+" : ""}`;

export function Jobs() {
  useEffect(() => every(readJobs, LOOK_MS), []);
  const onlyActive = useSignal(false);
  const allFailed = useSignal(false);
  const most = useSignal(FIRST);
  const retrying = useSignal<Job | null>(null);
  const stopping = useSignal<Job | null>(null);
  const page = useRef<HTMLDivElement>(null);
  const [now, over] = [active.value, ended.value];
  if (!now || !over)
    return jobsUnread.value ? (
      <p role="alert" class="py-20 text-center text-muted">
        {t("jobs.unread")}
      </p>
    ) : (
      <div aria-busy="true" class="h-80 animate-pulse rounded-xl border border-line bg-surface" />
    );
  const failed = unsettled.value;
  const cards = allFailed.value ? failed : failed.slice(0, FEW);
  const rest = over.filter((j) => !failed.some((f) => f.id === j.id));
  const again = retrying.value;
  const close = (moves = false) => {
    retrying.value = null;
    // The card goes when the move starts again.
    if (again) setTimeout(() => page.current?.querySelector<HTMLElement>(moves ? "button" : `[data-again="${again.id}"]`)?.focus());
  };
  // The row of the one that stopped goes, and its button.
  const stopped = () => page.current?.querySelector<HTMLElement>("[data-active]")?.focus();
  return (
    <div ref={page} class="flex items-start gap-4 text-[0.8125rem]">
      <div class="flex min-w-0 flex-1 flex-col gap-4">
        <div class="flex flex-wrap items-center gap-x-4 gap-y-2">
          <div role="group" aria-label={t("jobs.shown")} class="flex rounded-lg border border-line bg-surface p-0.5">
            {[false, true].map((only) => (
              <button
                key={String(only)}
                type="button"
                aria-pressed={onlyActive.value === only}
                onClick={() => (onlyActive.value = only)}
                class="h-10 cursor-pointer rounded-md px-3 text-muted aria-pressed:bg-raised aria-pressed:font-semibold aria-pressed:text-text md:h-7.5"
              >
                {t(only ? "jobs.active_only" : "jobs.all")}
              </button>
            ))}
          </div>
          <p class="text-muted">{t("jobs.about")}</p>
        </div>
        {jobsUnread.value && (
          <p role="status" class="text-bad">
            {t("jobs.stale")}
          </p>
        )}
        {!onlyActive.value && failed.length > 0 && (
          <section aria-label={t("jobs.failed")} class="flex flex-col gap-3">
            {cards.map((job) => (
              <Failed key={job.id} job={job} open={again?.id === job.id} onRetry={() => (retrying.value = job)} />
            ))}
            {cards.length < failed.length && (
              <button type="button" onClick={() => (allFailed.value = true)} class="cursor-pointer self-start py-2 font-semibold text-accent hover:underline">
                {t("jobs.more_failed", { count: failed.length - FEW, n: count(failed.length - FEW) })}
              </button>
            )}
          </section>
        )}
        <Heading active name={t("jobs.active")} count={howMany(now.length, now.length >= MOST)} />
        {now.length ? (
          <ul class={LIST}>
            {now.map((job) => (
              <Active key={job.id} job={job} onStop={() => (stopping.value = job)} onStopped={stopped} />
            ))}
          </ul>
        ) : (
          <p class={EMPTY}>{t("jobs.none_active")}</p>
        )}
        {!onlyActive.value && (
          <>
            <Heading name={t("jobs.finished")} count={howMany(rest.length, over.length >= MOST)} />
            {rest.length ? (
              <ul class={LIST}>
                {rest.slice(0, most.value).map((job) => (
                  <Ended key={job.id} job={job} />
                ))}
                {rest.length > most.value && (
                  <li class="border-t border-line">
                    <button type="button" onClick={() => (most.value += FIRST)} class="w-full cursor-pointer px-4 py-3 text-left font-semibold text-accent hover:underline">
                      {t("logs.more")}
                    </button>
                  </li>
                )}
              </ul>
            ) : (
              <p class={EMPTY}>{t("jobs.none_finished")}</p>
            )}
          </>
        )}
      </div>
      {again && <Retry key={again.id} job={again} onClose={close} />}
      {stopping.value && 
        <Stop
          job={stopping.value}
          onClose={(done) => {
            stopping.value = null;
            if (done) setTimeout(stopped);
          }}
        />
      }
    </div>
  );
}

/** As wide as the panel beside it leaves it. */
const LIST = "@container overflow-hidden rounded-xl border border-line bg-surface [&>li:first-child]:border-t-0";
const EMPTY = "rounded-xl border border-line bg-surface px-4 py-8 text-center text-muted";

function Heading({ name, count, active }: { name: string; count: string; active?: boolean }) {
  return (
    <h2 data-active={active || undefined} tabIndex={active ? -1 : undefined} class="outline-none flex items-baseline gap-2 pt-1 text-base font-semibold">
      {name}
      <span class="text-[0.8125rem] font-normal text-muted tabular-nums">{count}</span>
    </h2>
  );
}

/** Where it goes. A tracker says it in its name. */
function To({ job, class: more = "" }: { job: Job; class?: string }) {
  const to = job.params?.target;
  if (!to || job.type === "tracker_rehost") return null;
  return (
    <span class={`flex min-w-0 items-start gap-1.5 text-muted ${more}`}>
      <ArrowRight size={14} aria-label={t("jobs.to")} class="mt-0.5 shrink-0" />
      <span class="min-w-0 wrap-anywhere">{movesFiles(job) ? mask.folder(to) : mask.node(to)}</span>
    </span>
  );
}

function Failed({ job, open, onRetry }: { job: Job; open: boolean; onRetry: () => void }) {
  const place = movesFiles(job) ? placeOf(job, status.value?.engines ?? []) : null;
  return (
    <article class="flex flex-wrap items-center gap-x-4 gap-y-3 rounded-xl border border-bad/50 bg-surface px-4 py-3">
      <CircleAlert size={20} aria-hidden="true" class="shrink-0 self-start text-bad" />
      <div class="min-w-0 flex-1 basis-60 wrap-anywhere">
        <h3 class="text-[0.9375rem] font-semibold">{t(movesFiles(job) ? "jobs.not_moved" : "jobs.broke", { name: called(job) })}</h3>
        <p>
          <Reason job={job} />
          {failureOf(job).unmoved && ` ${t("jobs.unmoved")}`}
        </p>
        <p class="flex flex-wrap gap-x-3 text-xs text-muted">
          <To job={job} />
          <span>{moment(job.updated_at)}</span>
        </p>
      </div>
      {place && (
        <a href={linkTo(place.page, place)} class={`${BUTTON} flex items-center`}>
          {t("jobs.open_torrent")}
        </a>
      )}
      {place && (
        <button type="button" data-again={job.id} aria-expanded={open} onClick={onRetry} class={BUTTON}>
          {t("jobs.again")}
        </button>
      )}
    </article>
  );
}

function Active({ job, onStop, onStopped }: { job: Job; onStop: () => void; onStopped: () => void }) {
  const { state, progress_bytes: done, total_bytes: total, created_at } = job;
  const { busy, failed, reason, run } = useSaving();
  const share = total ? Math.min(1, done / total) : 0;
  const waits = state === "queued";
  const says =
    state === "cancelling"
      ? t("jobs.stopping")
      : waits
        ? t("jobs.queued")
        : state === "waiting"
          ? t("jobs.waits_node", { node: mask.node(job.params?.node ?? "?"), share: percent(share) })
          : percent(share);
  return (
    <li class="grid items-center gap-x-6 gap-y-2 border-t border-line px-4 py-3 @2xl:grid-cols-[minmax(0,1fr)_minmax(0,18rem)_6rem] @5xl:grid-cols-[minmax(0,1fr)_minmax(0,26rem)_7rem_6rem]">
      <div class="min-w-0">
        <p class="text-sm font-semibold wrap-anywhere">{called(job)}</p>
        <To job={job} class="text-xs" />
      </div>
      <div class="min-w-0">
        <p class="flex justify-between gap-3">
          <span class={waits ? "text-muted" : "font-semibold tabular-nums"}>{says}</span>
          {total > 0 && <span class="text-xs text-muted tabular-nums">{waits ? amount(job, total) : t("jobs.done_of", { done: job.type === "tracker_rehost" ? count(done) : bytes(done), total: amount(job, total) })}</span>}
        </p>
        <div
          role="progressbar"
          aria-label={called(job)}
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={Math.floor(share * 100)}
          aria-valuetext={says}
          class="mt-1.5 h-1.5 overflow-hidden rounded-full bg-raised"
        >
          <div class="h-full bg-accent" style={{ width: `${share * 100}%` }} />
        </div>
      </div>
      <span class="hidden text-muted tabular-nums @5xl:block">{moment(created_at)}</span>
      <div class="@2xl:text-right">
        {canStop(job) ? (
          <button
            type="button"
            aria-disabled={busy.value}
            aria-label={t("jobs.stop_name", { name: called(job) })}
            // Nothing was done yet: nothing to ask.
            onClick={async () => {
              if (!waits) return onStop();
              if (await run(() => stopJob(job))) onStopped();
            }}
            class={BUTTON}
          >
            {t("common.cancel")}
          </button>
        ) : (
          state === "running" && <span class="text-xs text-muted">{t("jobs.no_stop")}</span>
        )}
      </div>
      {failed.value && (
        <p role="alert" class="col-span-full text-bad wrap-anywhere">
          {t("jobs.not_stopped", { reason: reason.value })}
        </p>
      )}
    </li>
  );
}

const MARKS: Record<string, { icon: ComponentChildren; label: "jobs.state_done" | "jobs.state_failed" | "jobs.state_cancelled" }> = {
  done: { icon: <Check size={16} class="text-good" />, label: "jobs.state_done" },
  failed: { icon: <CircleAlert size={16} class="text-bad" />, label: "jobs.state_failed" },
  cancelled: { icon: <Ban size={16} class="text-muted" />, label: "jobs.state_cancelled" },
};
function Ended({ job }: { job: Job }) {
  const mark = MARKS[job.state];
  return (
    <li class="grid grid-cols-[1rem_minmax(0,1fr)_auto] items-center gap-x-4 gap-y-1 border-t border-line px-4 py-2.5 @3xl:grid-cols-[1rem_minmax(0,1fr)_minmax(0,14rem)_7rem_8rem]">
      <span aria-hidden="true">{mark?.icon}</span>
      <div class="min-w-0">
        <p class="text-sm wrap-anywhere">
          {mark && job.state !== "done" && <span class="text-muted">{t(mark.label)} </span>}
          {called(job)}
        </p>
        {job.state === "failed" && (
          <p class="text-xs text-bad wrap-anywhere">
            <Reason job={job} />
          </p>
        )}
      </div>
      <div class="min-w-0 @max-3xl:col-start-2 @max-3xl:row-start-2">
        <To job={job} />
      </div>
      <span class="text-right text-muted tabular-nums @max-3xl:col-start-3 @max-3xl:row-start-1">{job.total_bytes > 0 && amount(job, job.total_bytes)}</span>
      <span class="text-right text-muted tabular-nums @max-3xl:col-start-3 @max-3xl:row-start-2">{moment(job.updated_at)}</span>
    </li>
  );
}

function Stop({ job, onClose }: { job: Job; onClose: (done?: boolean) => void }) {
  const { busy, failed, reason, run } = useSaving();
  const leave = () => !busy.value && onClose();
  return (
    <Dialog
      title={t("jobs.stop_title")}
      onClose={leave}
      footer={
        <>
          <DialogButton tone="plain" autofocus onClick={leave}>
            {t("jobs.go_on")}
          </DialogButton>
          <DialogButton tone="danger" busy={busy.value} onClick={async () => (await run(() => stopJob(job))) && onClose(true)}>
            {t("jobs.stop")}
          </DialogButton>
        </>
      }
    >
      <p class="font-semibold wrap-anywhere">{called(job)}</p>
      <p class="pt-2">{t(job.type === "handoff" ? "jobs.stop_handoff" : job.type === "tracker_rehost" ? "jobs.stop_tracker" : "jobs.stop_move")}</p>
      {failed.value && (
        <p role="alert" class="pt-3 text-bad wrap-anywhere">
          {t("jobs.not_stopped", { reason: reason.value })}
        </p>
      )}
    </Dialog>
  );
}
