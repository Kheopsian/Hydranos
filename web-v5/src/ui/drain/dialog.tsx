import { useSignal } from "@preact/signals";
import { useEffect, useId, useRef } from "preact/hooks";
import { usePolled } from "../../api/poll";
import { bytes, count, moment, percent } from "../../format";
import { t } from "../../i18n";
import {
  asked,
  type Drained,
  draftOf,
  drainNow,
  drained,
  drains,
  every,
  held,
  markOf,
  policyOf,
  quotaOf,
  type RaceDisk,
  readDrained,
  readGraduations,
  savePolicy,
  wrongMarks,
} from "../../state/drain";
import { mask } from "../../state/private";
import { Dialog, DialogButton } from "../dialog";
import { Switch } from "../switch";
import { TextInput } from "../text-input";
import { Gauge, heldWords } from ".";

const LOOK_MS = 10_000;
const words = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** The drain of one race disk: its settings, a drain now, and those done. */
export function DrainDialog({ disk, gone, onClose }: { disk: RaceDisk; gone: boolean; onClose: () => void }) {
  // What it was when the question opened: what is typed is compared to that.
  const was = useSignal(disk);
  const draft = useSignal(draftOf(disk));
  const saving = useSignal(false);
  const failed = useSignal("");
  const put = (next: Partial<typeof draft.value>) => (draft.value = { ...draft.value, ...next });
  const { enabled, high, low, inherited, quota, trim } = draft.value;
  const changes = policyOf(was.value, draft.value);
  const ready = !saving.value && changes !== null && Object.keys(changes).length > 0;
  const defaults = drains.value;

  const save = async () => {
    if (!ready || !changes) return;
    saving.value = true;
    failed.value = "";
    try {
      await savePolicy(disk.id, changes);
      onClose();
    } catch (e) {
      failed.value = words(e);
      saving.value = false;
    }
  };

  const total = quotaOf(quota) || disk.disk_total;
  const [start, stop] = [markOf(high), markOf(low)];
  const wrong = wrongMarks(was.value, draft.value);
  const jam = held.value.get(disk.id);
  return (
    <Dialog
      title={t("drain.title", { disk: mask.folder(disk.id) })}
      onClose={onClose}
      footer={
        <>
          {failed.value && (
            <p role="alert" class="flex-1 self-center text-[0.8125rem] text-bad wrap-anywhere">
              {t("drain.not_saved", { reason: failed.value })}
            </p>
          )}
          <DialogButton tone="plain" onClick={onClose}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="main" disabled={!ready} onClick={() => void save()}>
            {t("drain.save")}
          </DialogButton>
        </>
      }
    >
      <div class="flex flex-col gap-4 text-[0.8125rem]">
        {gone && (
          <p role="status" class="text-warn">
            {t("drain.gone")}
          </p>
        )}
        <div>
          <Gauge disk={disk} class="w-full" />
          <p class="pt-1.5 tabular-nums">
            {t(disk.quota ? "drain.used_quota" : "drain.used", {
              share: percent(disk.used_pct / 100),
              total: bytes(disk.total),
              free: bytes(disk.free),
            })}
          </p>
          <p class="text-xs text-muted tabular-nums">
            {t("drain.torrents", { count: disk.torrents, n: count(disk.torrents) })}
            {disk.alloc_pct > disk.used_pct + 0.1 &&
              ` ${t("drain.with_downloads", { share: percent(disk.alloc_pct / 100) })}`}
          </p>
          {jam && heldWords(jam).map((line) => <p class="pt-1 text-warn">{line}</p>)}
        </div>

        <form
          onSubmit={(e) => {
            e.preventDefault();
            void save();
          }}
          class="flex flex-col gap-3"
        >
          <Switch
            label={t("drain.auto")}
            hint={t("drain.auto_hint", { n: defaults?.check_interval || 300 })}
            on={enabled}
            onChange={(on) => put({ enabled: on, inherited: false })}
          />
          <div class="flex flex-wrap gap-x-6 gap-y-3">
            <Mark
              label={t("drain.start")}
              value={high}
              size={start === null ? "" : bytes((total * start) / 100)}
              onInput={(value) => put({ high: value, inherited: false })}
            />
            <Mark
              label={t("drain.stop")}
              value={low}
              size={stop === null ? "" : bytes((total * stop) / 100)}
              onInput={(value) => put({ low: value, inherited: false })}
            />
          </div>
          {wrong && (
            <p role="alert" class="text-bad">
              {t(`drain.wrong_${wrong}`)}
            </p>
          )}
          {inherited ? (
            <p class="text-xs text-muted">{t("drain.inherited")}</p>
          ) : (
            defaults && (
              <button
                type="button"
                onClick={() =>
                  put({
                    inherited: true,
                    enabled: defaults.default_enabled,
                    high: String(defaults.default_high_watermark),
                    low: String(defaults.default_low_watermark),
                  })
                }
                class="cursor-pointer self-start font-semibold text-accent hover:underline max-md:h-11"
              >
                {t("drain.use_defaults", {
                  high: percent(defaults.default_high_watermark / 100, 0),
                  low: percent(defaults.default_low_watermark / 100, 0),
                })}
              </button>
            )
          )}
          <Quota value={quota} onInput={(value) => put({ quota: value })} />
          <Switch label={t("drain.trim")} hint={t("drain.trim_hint")} on={trim} onChange={(on) => put({ trim: on })} />
          <Trimmed disk={disk} on={trim} />
          {/* Enter saves. */}
          <button type="submit" hidden />
        </form>

        <Now disk={disk} />
        <Done disk={disk} />
      </div>
    </Dialog>
  );
}

function Mark(props: { label: string; value: string; size: string; onInput: (value: string) => void }) {
  const id = useId();
  return (
    <div>
      <label for={id} class="mb-1 block font-semibold">
        {props.label}
      </label>
      <div class="flex items-center gap-2">
        <TextInput
          id={id}
          value={props.value}
          onInput={props.onInput}
          invalid={markOf(props.value) === null}
          decimal
          class="w-16 tabular-nums"
        />
        <span class="text-muted tabular-nums">% {props.size && `(${props.size})`}</span>
      </div>
    </div>
  );
}

function Quota({ value, onInput }: { value: string; onInput: (value: string) => void }) {
  const id = useId();
  const wrong = quotaOf(value) === null;
  return (
    <div>
      <label for={id} class="mb-1 block font-semibold">
        {t("drain.quota")}
      </label>
      <div class="flex items-center gap-2">
        <TextInput
          id={id}
          value={value}
          onInput={onInput}
          invalid={wrong}
          describedby={`${id}-hint`}
          placeholder={t("drain.whole_disk")}
          decimal
          class="w-32 tabular-nums"
        />
        <span class="text-muted">GB</span>
      </div>
      <p id={`${id}-hint`} class={`pt-1 text-xs ${wrong ? "text-bad" : "text-muted"}`}>
        {t(wrong ? "drain.wrong_quota" : "drain.quota_hint")}
      </p>
    </div>
  );
}

/** Why a trim cannot be done, or how the last one went. */
function Trimmed({ disk: { trim_blocked, last_trim }, on }: { disk: RaceDisk; on: boolean }) {
  if (on && trim_blocked)
    return <p class="text-warn">{t(trim_blocked === "no_cap" ? "drain.trim_no_cap" : "drain.trim_unsupported")}</p>;
  if (!last_trim) return null;
  const when = moment(last_trim.at);
  return last_trim.error ? (
    <p class="text-bad wrap-anywhere">{t("drain.trim_failed", { when, reason: last_trim.error })}</p>
  ) : (
    <p class="text-xs text-muted">{t("drain.trim_last", { when })}</p>
  );
}

function told(done: Drained): string {
  if (done.status === "no_volume") return t("drain.gone");
  const { deleted = 0, graduated = 0, stuck = 0, unfinished = 0 } = done;
  const did = [
    ...(deleted ? [t("drain.deleted", { count: deleted, n: count(deleted) })] : []),
    ...(graduated ? [t("drain.moved", { count: graduated, n: count(graduated) })] : []),
  ];
  return [did.length ? did.join(" ") : t("drain.nothing"), ...heldWords({ stuck, unfinished })].join(" ");
}

function Now({ disk }: { disk: RaceDisk }) {
  const asking = useSignal(false);
  const now = asked.value.get(disk.id);
  const at = asking.value ? "asking" : now === "busy" ? "busy" : "rest";
  const said = asking.value || !now || now === "busy" ? "" : now instanceof Error ? t("drain.failed", { reason: now.message }) : told(now);
  // Each step takes the button pressed away: the keyboard goes to the safe one.
  const box = useRef<HTMLDivElement>(null);
  const before = useRef(at);
  useEffect(() => {
    // Not from a field typed in meanwhile.
    const free = document.activeElement?.contains(box.current) ?? true;
    if (before.current !== at && free) box.current?.querySelector<HTMLElement>("button:last-of-type")?.focus();
    before.current = at;
  }, [at]);
  return (
    <section class="border-t border-line pt-3">
      <h3 class="font-semibold">{t("drain.now")}</h3>
      <p class="py-1 text-muted">{t("drain.now_hint", { low: percent(disk.low_watermark / 100, 0) })}</p>
      <div ref={box} class="flex flex-wrap items-center gap-2 pt-1">
        {asking.value ? (
          <>
            <DialogButton tone="danger" 
              onClick={() => {
                asking.value = false;
                void drainNow(disk.id);
              }}
            >
              {t("drain.now_sure")}
            </DialogButton>
            <DialogButton tone="plain" onClick={() => (asking.value = false)}>
              {t("common.cancel")}
            </DialogButton>
          </>
        ) : (
          <DialogButton
            tone="plain"
            busy={at === "busy"}
            onClick={() => (asking.value = true)}
          >
            {t(at === "busy" ? "drain.busy" : "drain.now_ask")}
          </DialogButton>
        )}
      </div>
      <p role="status" class={`pt-2 empty:hidden ${now instanceof Error ? "text-bad" : ""}`}>
        {said}
      </p>
    </section>
  );
}

/** The drains done, and the torrents on their way out. */
function Done({ disk }: { disk: RaceDisk }) {
  const unread = useSignal(false);
  useEffect(() => every(async () => (unread.value = !(await readDrained())), LOOK_MS), []);
  const leaving = usePolled(readGraduations, LOOK_MS).value.data ?? [];
  const lines = drained.value.filter((d) => d.volume === disk.id);
  const HEAD = ["when", "before", "after", "freed", "removed", "sent", "kept"] as const;
  return (
    <section class="border-t border-line pt-3">
      {leaving.length > 0 && (
        <>
          <h3 class="font-semibold">{t("drain.leaving")}</h3>
          <ul class="pt-1 pb-3">
            {leaving.map((g) => (
              <li key={g.info_hash} class="flex items-baseline justify-between gap-4 py-0.75">
                <span class="truncate">{mask.name(g.name || g.info_hash)}</span>
                <span class="shrink-0 text-muted tabular-nums">
                  {g.state === "queued"
                    ? t("drain.queued")
                    : t("drain.copied", { done: bytes(g.copied), total: bytes(g.total) })}
                </span>
              </li>
            ))}
          </ul>
        </>
      )}
      <h3 class="font-semibold">{t("drain.history")}</h3>
      {unread.value && <p class="pt-1 text-muted">{t("drain.history_unread")}</p>}
      {lines.length ? (
        <div class="-mx-1 max-h-60 overflow-auto px-1">
          <table class="w-full text-right whitespace-nowrap tabular-nums">
            <thead>
              <tr>
                {HEAD.map((name) => (
                  <th key={name} scope="col" class="py-1.5 pl-3 font-normal text-muted first:pl-0 first:text-left">
                    {t(`drain.col_${name}`)}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {lines.map((d) => (
                <tr key={d.timestamp}>
                  <td class="py-1 text-left">{moment(d.timestamp)}</td>
                  <td class="pl-3">{percent(d.before_pct / 100)}</td>
                  <td class="pl-3">{percent(d.after_pct / 100)}</td>
                  <td class="pl-3">{bytes(Math.max(0, d.freed))}</td>
                  <td class="pl-3">
                    {count(d.deleted)}
                    {d.deleted_bytes > 0 && ` (${bytes(d.deleted_bytes)})`}
                  </td>
                  <td class="pl-3">{count(d.graduated)}</td>
                  <td class={`pl-3 ${d.stuck + d.unfinished ? "text-warn" : ""}`} title={heldWords(d).join(" ")}>
                    {count(d.stuck + d.unfinished)}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      ) : (
        !unread.value && <p class="pt-1 text-muted">{t("drain.never")}</p>
      )}
    </section>
  );
}
