import { X } from "lucide-preact";
import { bytes, count } from "../format";
import { type Key, t } from "../i18n";
import { isPrivate, mask } from "../state/private";
import { type Asked, cancel, dismiss, questions, type Task, tasks } from "../state/tasks";
import { drawn } from "../state/send";
import { Dialog, DialogButton } from "../ui/dialog";

const NAMES: Record<Task["action"], Key> = {
  stop: "action.stop",
  start: "action.start",
  pin: "action.pin",
  unpin: "action.unpin",
  reannounce: "action.announce",
  recheck: "action.recheck",
  remove: "task.remove",
  category: "torrent.category",
  tags: "torrent.tags",
  location: "task.move",
  limits: "limit.rate",
  share_limits: "limit.share",
  download_order: "limit.order",
  seed_only: "limit.order",
  copy: "task.copy",
  "move-engine": "task.move_engine",
  handoff: "task.handoff",
  "node-fetch": "send.bring",
  "node-move": "task.move_engine",
  "replace-announce": "task.announce_url",
  trackers: "panel.trackers",
  export: "export.name",
  add: "add.title",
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
  present: "task.present",
  resolving: "task.resolving",
  resolving_node: "task.resolving_node",
  unsure: "task.lost",
  moving: "task.moving",
  graduating: "task.graduating",
  waiting_node: "task.waiting_node",
  needs_consent: "task.needs_consent",
  left_in_place: "task.left_in_place",
};
const BY_NODE: readonly Task["action"][] = ["handoff", "node-fetch"];
/** Errors shown; the daemon keeps a hundred. */
const SHOWN = 5;

/** How it ended, or how far it is. */
function account(task: Task): string {
  const { done, total } = task;
  if (task.unsure) return t("task.unsure");
  if (!task.finished) return t("task.progress", { done: count(done), total: count(total) });
  if (!total && !task.trouble) return t("task.nothing");
  const outcomes = Object.entries(task.tally).filter(([, n]) => n > 0);
  return [
    task.cancelled && t("task.cancelled", { done: count(done), total: count(total) }),
    ...outcomes.map(([key, n]) => {
      // A node was told, or asked: the data comes after.
      const say = key === "ok" && BY_NODE.includes(task.action) ? "task.data_follows" : OUTCOMES[key];
      return say ? t(say, { count: n, n: count(n) }) : `${key}: ${count(n)}`;
    }),
  ]
    .filter(Boolean)
    .join(", ");
}

/** What it is about. A tag or a folder can be new: only its place says what it is. */
function aboutOf({ about, params = {}, action }: Named): string {
  if (!about || !isPrivate.value) return about ?? "";
  if (params.category === about) return mask.category(about);
  if (params.location === about) return mask.folder(about);
  if (action === "tags") return mask.tag(about);
  if (action === "trackers") return mask.name(about);
  return params.engine === undefined ? mask.text(about) : drawn({ label: about, params });
}
type Named = Pick<Task, "action" | "about"> & Partial<Pick<Task, "params">>;
const name = (of: Named) => (of.about ? t("task.about", { action: t(NAMES[of.action]), about: aboutOf(of) }) : t(NAMES[of.action]));

function Card({ task }: { task: Task }) {
  const { total, done, finished } = task;
  const trouble = task.trouble ?? task.uncancelled;
  return (
    <li class="pointer-events-auto rounded-xl border border-line-strong bg-raised p-3 pr-1.5 shadow-lg">
      <div class="flex items-center gap-2">
        <p class="min-w-0 flex-1 truncate font-semibold" title={aboutOf(task) || undefined}>
          {name(task)}
        </p>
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
            hidden={!task.job}
            onClick={() => void cancel(task)}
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
          aria-label={name(task)}
          class="mt-1.5 mr-1.5 block h-1.5 w-[calc(100%-0.375rem)] appearance-none overflow-hidden rounded-full bg-line [&::-moz-progress-bar]:bg-accent [&::-webkit-progress-bar]:bg-line [&::-webkit-progress-value]:bg-accent"
        />
      )}
      <p class="pr-2 text-[0.8125rem] text-muted">{account(task)}</p>
      {trouble && (
        <p class="pr-2 text-[0.8125rem] wrap-anywhere text-bad">
          {task.uncancelled && !task.trouble ? t("task.uncancelled", { why: trouble }) : mask.text(trouble)}
        </p>
      )}
      {task.errors.length > 0 && (
        <ul class="mt-1 pr-2 text-xs wrap-anywhere text-bad">
          {task.errors.slice(0, SHOWN).map((e, i) => (
            <li key={i}>{mask.text(e)}</li>
          ))}
          {Math.max(task.failed, task.errors.length) > SHOWN && (
            <li>{t("task.more", { n: count(Math.max(task.failed, task.errors.length) - SHOWN) })}</li>
          )}
        </ul>
      )}
    </li>
  );
}

function Question({ asked }: { asked: Asked }) {
  const { count: many, answer } = asked;
  const n = count(many);
  const grown = asked.kind === "grown";
  const danger = grown && asked.deletes;
  return (
    <Dialog
      title={t(grown ? "task.grown" : "task.links", { count: many, n })}
      onClose={() => answer(false)}
      footer={
        <>
          <DialogButton tone="plain" autofocus onClick={() => answer(false)}>
            {t(grown ? "common.cancel" : "task.links_leave")}
          </DialogButton>
          <DialogButton tone={danger ? "danger" : "main"} onClick={() => answer(true)}>
            {grown
              ? t("task.grown_go", { action: t(!danger ? NAMES[asked.action] : asked.action === "handoff" ? "send.leave_go" : "remove.go_delete"), n })
              : t("task.links_go")}
          </DialogButton>
        </>
      }
    >
      {!grown && <p class="mb-2 font-semibold wrap-anywhere">{name(asked)}</p>}
      <p class="text-muted">
        {grown
          ? t("task.grown_hint")
          : t("task.links_hint", { count: asked.files, files: count(asked.files), size: bytes(asked.bytes) })}
      </p>
    </Dialog>
  );
}

/** The actions that run, on every page until they are read. On a phone, above the buttons that start them. */
export function Tasks() {
  const [asked] = questions.value;
  return (
    <>
      <ul class="pointer-events-none fixed right-4 bottom-36 z-15 md:z-28 flex max-h-[60dvh] w-80 max-w-[calc(100vw-2rem)] flex-col gap-2 overflow-y-auto md:bottom-4">
        {tasks.value.map((task) => (
          <Card key={task.id} task={task} />
        ))}
      </ul>
      {/* Always there, or a screen reader would not say what appears in it. */}
      <p class="sr-only" role="status">
        {tasks.value
          .filter((task) => task.finished)
          .map((task) => `${name(task)}: ${account(task)} ${mask.text(task.trouble ?? "")}`)
          .join(". ")}
      </p>
      {asked && <Question key={asked} asked={asked} />}
    </>
  );
}
