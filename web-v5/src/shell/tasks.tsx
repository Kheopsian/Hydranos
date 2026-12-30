import { X } from "lucide-preact";
import { count } from "../format";
import { type Key, t } from "../i18n";
import { type Action, cancel, dismiss, grown, type Task, tasks } from "../state/tasks";
import { Dialog, DialogButton } from "../ui/dialog";

const NAMES: Record<Action, Key> = {
  stop: "action.stop",
  start: "action.start",
  pin: "action.pin",
  unpin: "action.unpin",
  reannounce: "action.announce",
  recheck: "action.recheck",
  remove: "task.remove",
};
const OUTCOMES: Record<string, Key> = {
  ok: "task.ok",
  unchanged: "task.unchanged",
  queued: "task.queued",
  in_flight: "task.in_flight",
  cooldown: "task.cooldown",
  skipped: "task.skipped",
  not_here: "task.not_here",
  failed: "task.failed",
};
/** Errors shown; the daemon keeps a hundred. */
const SHOWN = 5;

function Card({ task }: { task: Task }) {
  const { total, done, finished } = task;
  const outcomes = Object.entries(task.tally).filter(([, n]) => n > 0);
  return (
    <li class="pointer-events-auto rounded-xl border border-line-strong bg-raised p-3 pr-1.5 shadow-lg">
      <div class="flex items-center gap-2">
        <p class="min-w-0 flex-1 font-semibold">{t(NAMES[task.action])}</p>
        {finished ? (
          <button
            type="button"
            aria-label={t("common.close")}
            onClick={() => dismiss(task.id)}
            class="-my-2 flex h-9 w-9 cursor-pointer items-center justify-center text-muted hover:text-text"
          >
            <X size={15} aria-hidden="true" />
          </button>
        ) : (
          <button
            type="button"
            onClick={() => void cancel(task.id)}
            class="cursor-pointer px-2 text-[0.8125rem] font-semibold text-accent hover:underline"
          >
            {t("common.cancel")}
          </button>
        )}
      </div>
      {!finished && (
        <progress
          max={total || 1}
          value={done}
          aria-label={t(NAMES[task.action])}
          class="mt-1.5 mr-1.5 block h-1.5 w-[calc(100%-0.375rem)] appearance-none overflow-hidden rounded-full bg-line [&::-moz-progress-bar]:bg-accent [&::-webkit-progress-bar]:bg-line [&::-webkit-progress-value]:bg-accent"
        />
      )}
      <p class="pr-2 text-[0.8125rem] text-muted" role={finished ? "status" : undefined}>
        {!finished
          ? t("task.progress", { done: count(done), total: count(total) })
          : [
              task.cancelled && t("task.cancelled", { done: count(done), total: count(total) }),
              ...outcomes.map(([key, n]) => {
                const say = OUTCOMES[key];
                return say ? t(say, { count: n, n: count(n) }) : `${key}: ${count(n)}`;
              }),
            ]
              .filter(Boolean)
              .join(", ")}
      </p>
      {task.trouble && <p class="pr-2 text-[0.8125rem] wrap-anywhere text-bad">{task.trouble}</p>}
      {task.errors.length > 0 && (
        <ul class="mt-1 pr-2 text-xs wrap-anywhere text-bad">
          {task.errors.slice(0, SHOWN).map((e, i) => (
            <li key={i}>{e}</li>
          ))}
          {task.failed > SHOWN && <li>{t("task.more", { n: count(task.failed - SHOWN) })}</li>}
        </ul>
      )}
    </li>
  );
}

/** The actions that run, on every page until they are read. On a phone, above the buttons that start them. */
export function Tasks() {
  const more = grown.value;
  return (
    <>
      <ul class="pointer-events-none fixed right-4 bottom-36 z-15 flex max-h-[60dvh] w-80 max-w-[calc(100vw-2rem)] flex-col gap-2 overflow-y-auto md:bottom-4">
        {tasks.value.map((task) => (
          <Card key={task.id} task={task} />
        ))}
      </ul>
      {more && (
        <Dialog
          title={t("task.grown", { n: count(more.count) })}
          onClose={() => more.answer(false)}
          footer={
            <>
              <DialogButton tone="plain" autofocus onClick={() => more.answer(false)}>
                {t("common.cancel")}
              </DialogButton>
              <DialogButton tone="main" onClick={() => more.answer(true)}>
                {t("task.grown_go", { n: count(more.count) })}
              </DialogButton>
            </>
          }
        >
          <p class="text-muted">{t("task.grown_hint")}</p>
        </Dialog>
      )}
    </>
  );
}
