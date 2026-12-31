import { useSignal } from "@preact/signals";
import { X } from "lucide-preact";
import { useEffect, useId } from "preact/hooks";
import { count } from "../../format";
import { t } from "../../i18n";
import { bareHost } from "../../state/announce";
import { every } from "../../state/drain";
import { mask } from "../../state/private";
import {
  formatOf,
  type Found,
  type Move,
  moved,
  moveUnread,
  moving,
  readMove,
  startMove,
  stopMove,
  tryMove,
  type Way,
} from "../../state/rehost";
import { Dialog, DialogButton } from "../../ui/dialog";
import { useSaving } from "../../ui/saving";
import { TextInput } from "../../ui/text-input";

/** Give all the torrents of a tracker its new address. */
export function MoveDialog({ host, name: title, onClose }: { host: string; name: string; onClose: () => void }) {
  const id = useId();
  const whole = useSignal(false);
  const to = useSignal("");
  const before = useSignal("");
  const after = useSignal("");
  /** What was found for what is typed now. */
  const found = useSignal<Found | null>(null);
  const { busy, failed, reason, run } = useSaving();
  const wayNow = (): Way =>
    whole.value ? { from_template: before.value.trim(), to_template: after.value.trim() } : { from: host, to: to.value.trim() };
  const way = wayNow();
  const ready = Object.values(way).every(Boolean);
  const touch = () => {
    found.value = null;
    failed.value = false;
  };
  // Another move changes what this one would find.
  const other = !!moving.value;
  useEffect(() => void (found.value = null), [other]);
  useEffect(
    () =>
      void formatOf(host).then(
        (format) => (before.value ||= format),
        () => {},
      ),
    [],
  );
  const check = () =>
    run(async () => {
      const got = await tryMove(way);
      // Typed over since: it is about something else.
      if (JSON.stringify(wayNow()) === JSON.stringify(way)) found.value = got;
    });
  const go = () =>
    run(async () => {
      await startMove(way);
      onClose();
    });
  const n = found.value?.torrents ?? 0;
  return (
    <Dialog
      title={t("trackers.move_title", { host: title })}
      onClose={onClose}
      footer={
        <>
          <DialogButton tone="plain" onClick={onClose}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="plain" busy={busy.value || !ready} onClick={() => void check()}>
            {t("trackers.move_check")}
          </DialogButton>
          <DialogButton tone="main" busy={busy.value || !n || !!moving.value} onClick={() => void go()}>
            {n ? t("trackers.move_n", { count: n, n: count(n) }) : t("trackers.move_go")}
          </DialogButton>
        </>
      }
    >
      <form
        class="flex flex-col gap-4 text-[0.8125rem]"
        onSubmit={(e) => {
          e.preventDefault();
          if (ready) void check();
        }}
      >
        <fieldset class="flex flex-col gap-1">
          <legend class="mb-1 font-semibold">{t("trackers.move_what")}</legend>
          {[false, true].map((is) => (
            <label key={String(is)} class="flex min-h-11 cursor-pointer items-center gap-2.5 md:min-h-7">
              <input
                type="radio"
                name={id}
                checked={whole.value === is}
                onChange={() => {
                  whole.value = is;
                  touch();
                }}
                class="size-4 accent-accent"
              />
              {t(is ? "trackers.move_format" : "trackers.move_host")}
            </label>
          ))}
        </fieldset>
        {whole.value ? (
          <>
            {(
              [
                ["before", before],
                ["after", after],
              ] as const
            ).map(([name, value]) => (
              <div key={name}>
                <label for={`${id}-${name}`} class="mb-1 block font-semibold">
                  {t(`trackers.move_${name}`)}
                </label>
                <TextInput
                  id={`${id}-${name}`}
                  value={value.value}
                  onInput={(typed) => {
                    value.value = typed;
                    touch();
                  }}
                  placeholder={name === "before" ? "https://old.example.org/announce?passkey={passkey}" : "https://new.example.org/{passkey}/announce"}
                  describedby={`${id}-holes`}
                />
              </div>
            ))}
            <p id={`${id}-holes`} class="-mt-2 text-xs text-muted">
              {t("trackers.move_holes", { hole: "{passkey}" })}
            </p>
          </>
        ) : (
          <div>
            <label for={`${id}-to`} class="mb-1 block font-semibold">
              {t("trackers.move_to")}
            </label>
            <TextInput
              id={`${id}-to`}
              value={to.value}
              onInput={(typed) => {
                to.value = typed;
                touch();
              }}
              placeholder="new.example.org"
              describedby={`${id}-to-hint`}
            />
            <p id={`${id}-to-hint`} class="pt-1 text-xs text-muted">
              {t("trackers.move_to_hint")}
            </p>
          </div>
        )}
        <div role="status" class="flex flex-col gap-2 empty:hidden">
          {found.value && <p class="font-semibold">{t("trackers.move_found", { count: n, n: count(n) })}</p>}
          {!!found.value?.unmatched && (
            <p>{t("trackers.move_unmatched", { count: found.value.unmatched, n: count(found.value.unmatched) })}</p>
          )}
          {/* Once their passkey is masked, several can read the same. */}
          {[...new Map(found.value?.samples?.map((s) => [s.before, s])).values()].map((sample) => (
            <p key={sample.before} class="font-mono text-xs wrap-anywhere text-muted">
              {mask.url(sample.before)}
              <span class="block text-text">{mask.url(sample.after)}</span>
            </p>
          ))}
        </div>
        {moving.value ? <p class="text-warn">{t("trackers.move_wait")}</p> : <p class="text-muted">{t("trackers.move_about")}</p>}
        <button type="submit" hidden />
        {failed.value && (
          <p role="alert" class="text-bad wrap-anywhere">
            {t("trackers.move_failed", { reason: reason.value })}
          </p>
        )}
      </form>
    </Dialog>
  );
}

/** How the move goes, then how it went. */
export function Moving() {
  const now = moving.value;
  const live = now !== null;
  useEffect(() => every(readMove, live ? 2000 : 30_000), [live]);
  const shown = now ?? moved.value;
  return shown && <Bar key={shown.job_id} now={now} shown={shown} />;
}

function Bar({ now, shown }: { now: Move | null; shown: Move }) {
  const { busy, failed, run } = useSaving();
  return (
    <section class="flex flex-wrap items-center gap-x-4 gap-y-2 rounded-xl border border-line-strong bg-surface px-4 py-3 text-[0.8125rem]">
      <div class="min-w-0 flex-1 basis-60">
        {now ? (
          <>
            <p class="font-semibold wrap-anywhere">{now.from === now.to ? t("trackers.reforming", { host: mask.tracker(bareHost(now.from)) }) : t("trackers.moving", { from: mask.tracker(bareHost(now.from)), to: mask.tracker(now.to) })}</p>
            <div
              role="progressbar"
              aria-label={t("trackers.move_progress")}
              aria-valuemax={now.total}
              aria-valuenow={now.done}
              class="mt-2 h-1.5 overflow-hidden rounded-full bg-raised"
            >
              <div class="h-full bg-accent" style={{ width: `${(now.done / (now.total || 1)) * 100}%` }} />
            </div>
            <p class="pt-1 text-muted tabular-nums">{t("trackers.move_done_of", { done: count(now.done), total: count(now.total) })}</p>
          </>
        ) : (
          <p role="status" class="wrap-anywhere">
            {ended(shown)}
          </p>
        )}
        {now && moveUnread.value && <p role="status" class="text-bad">{t("trackers.move_unread")}</p>}
        {now && failed.value && (
          <p role="alert" class="text-bad">
            {t("trackers.move_stop_failed")}
          </p>
        )}
      </div>
      {now ? (
        <button
          type="button"
          aria-disabled={busy.value || now.state === "cancelling"}
          onClick={() => now.state !== "cancelling" && void run(() => stopMove(now.job_id))}
          class="h-11 cursor-pointer rounded-lg border border-line-strong px-3 font-semibold hover:bg-raised aria-disabled:opacity-60 md:h-8.5"
        >
          {t(now.state === "cancelling" ? "trackers.move_stopping" : "trackers.move_stop")}
        </button>
      ) : (
        <button
          type="button"
          aria-label={t("common.close")}
          onClick={() => (moved.value = null)}
          class="flex size-11 cursor-pointer items-center justify-center rounded-lg text-muted hover:text-text md:size-8.5"
        >
          <X size={18} aria-hidden="true" />
        </button>
      )}
    </section>
  );
}

/** What was done, and what was left as it was and why. */
export function ended(move: Move): string {
  const said = [
    move.state === "failed"
      ? t("trackers.move_broke", { reason: move.error ?? "?" })
      : move.state === "cancelled"
        ? t("trackers.move_stopped")
        : "",
    t(move.from === move.to ? "trackers.move_reformed" : "trackers.move_ended", {
      count: move.changed,
      n: count(move.changed),
      to: mask.tracker(move.to),
    }),
    move.unmatched ? t("trackers.move_unmatched", { count: move.unmatched, n: count(move.unmatched) }) : "",
    move.skipped ? t("trackers.move_skipped", { count: move.skipped, n: count(move.skipped) }) : "",
    move.failed ? t("trackers.move_errors", { count: move.failed, n: count(move.failed) }) : "",
    move.settings_kept && move.from !== move.to ? t("trackers.move_kept", { host: mask.tracker(bareHost(move.from)) }) : "",
  ];
  return said.filter(Boolean).join(" ");
}
