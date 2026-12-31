import { useSignal } from "@preact/signals";
import { useEffect, useId } from "preact/hooks";
import { count } from "../../../format";
import { type Key, t } from "../../../i18n";
import type { Ticked } from "../../../state/labels";
import {
  changesOf,
  KEEP,
  KEYS,
  type Limit,
  type LimitKey,
  type LimitKind,
  type Limits,
  ORDER,
  ORDER_REACH,
  type OrderKey,
  readLimits,
  readOrder,
} from "../../../state/limits";
import { mask } from "../../../state/private";
import { countOf, engineOf, type Selection, type TorrentPicks } from "../../../state/selection";
import { run, tasks } from "../../../state/tasks";
import { Dialog, DialogButton } from "../../dialog";
import { MENU_ITEM } from "../../menu";
import { TextInput } from "../../text-input";
import { Tick } from "./labels";

const UNIT: Record<LimitKey, Key | null> = {
  up_kib: "limit.kib",
  down_kib: "limit.kib",
  ratio_limit: null,
  seeding_time_limit: "limit.minutes",
  inactive_seeding_time_limit: "limit.minutes",
};
const KINDS = {
  limits: {
    title: "limit.rate",
    ask: "limit.rate_ask",
    hint: "limit.rate_hint",
    modes: { none: "limit.no_own", own: "limit.mode_own" },
  },
  share_limits: {
    title: "limit.share",
    ask: "limit.share_ask",
    hint: "limit.share_hint",
    modes: { engine: "limit.mode_engine", none: "limit.mode_none", own: "limit.mode_own" },
  },
} as const satisfies Record<LimitKind, { title: Key; ask: Key; hint: Key; modes: Partial<Record<Limit["mode"], Key>> }>;

function LimitLine(props: {
  kind: LimitKind;
  name: LimitKey;
  value: Limit;
  /** What it has now is known: there is nothing to keep blindly. */
  known: boolean;
  /** Changed to something that cannot be sent. */
  wrong: boolean;
  onChange: (next: Limit) => void;
}) {
  const { kind, name, value, wrong, onChange } = props;
  const id = useId();
  const unit = UNIT[name];
  return (
    <div>
      <label for={id} class="mb-1 block text-[0.8125rem] font-semibold">
        {t(`limit.${name}`)}
      </label>
      <div class="flex flex-wrap items-center gap-2">
        <select
          id={id}
          value={value.mode}
          onChange={(e) => onChange({ ...value, mode: e.currentTarget.value as Limit["mode"] })}
          class="h-11 rounded-md border border-line-strong bg-page px-2 text-base md:h-8 md:text-[0.8125rem]"
        >
          {!props.known && <option value="keep">{t("limit.keep")}</option>}
          {Object.entries(KINDS[kind].modes).map(([mode, label]) => (
            <option key={mode} value={mode}>
              {t(label)}
            </option>
          ))}
        </select>
        {value.mode === "own" && (
          <>
            <TextInput
              value={value.amount}
              onInput={(amount) => onChange({ mode: "own", amount })}
              name={t(`limit.${name}`)}
              decimal
              class="w-28 tabular-nums"
            />
            {unit && <span class="text-[0.8125rem] text-muted">{t(unit)}</span>}
          </>
        )}
      </div>
      {wrong && (
        <p role="alert" class="mt-1 text-[0.8125rem] text-bad">
          {t(name === "ratio_limit" ? "limit.wrong" : "limit.wrong_whole")}
        </p>
      )}
    </div>
  );
}

/** Speed or share limits of a selection, taken when the question opened. */
export function LimitDialog(props: {
  kind: LimitKind;
  picks: TorrentPicks;
  selection: Selection;
  onClose: () => void;
}) {
  const { kind, selection, onClose } = props;
  const keys = KEYS[kind];
  const n = countOf(selection);
  const one = selection.by === "rows" && n === 1 ? [...selection.rows.values()][0] : undefined;
  const values = useSignal<Limits>({});
  /** What it has, once read. */
  const was = useSignal<Limits | null>(null);
  const reading = useSignal(one !== undefined);
  useEffect(() => {
    if (!one) return;
    void readLimits(kind, one).then((now) => {
      reading.value = false;
      if (!now) return;
      was.value = now;
      values.value = now;
    });
  }, []);
  const changes = changesOf(was.value ?? {}, values.value);
  const ready = !reading.value && changes !== null && Object.keys(changes).length > 0;
  const go = () => {
    if (!ready || !changes) return;
    onClose();
    void run(kind, selection, props.picks, changes);
  };
  return (
    <Dialog
      title={t("task.about", {
        action: t(KINDS[kind].title),
        about: (one && mask.name(one.name)) ?? t("limit.torrents", { count: n, n: count(n) }),
      })}
      onClose={onClose}
      footer={
        <>
          <DialogButton tone="plain" onClick={onClose}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="main" disabled={!ready} onClick={go}>
            {t("limit.apply")}
          </DialogButton>
        </>
      }
    >
      <form
        onSubmit={(e) => {
          e.preventDefault();
          go();
        }}
      >
        {one && !reading.value && !was.value && (
          <p class="mb-3 text-[0.8125rem] text-muted">{t("limit.not_read")}</p>
        )}
        <fieldset disabled={reading.value} aria-busy={reading.value} class="flex flex-col gap-4 disabled:opacity-60">
          {keys.map((key) => (
            <LimitLine
              key={key}
              kind={kind}
              name={key}
              value={values.value[key] ?? KEEP}
              known={was.value !== null}
              wrong={
                values.value[key]?.mode === "own" &&
                values.value[key].amount.trim() !== "" &&
                changesOf(was.value ?? {}, { [key]: values.value[key] }) === null
              }
              onChange={(next) => (values.value = { ...values.value, [key]: next })}
            />
          ))}
        </fieldset>
        {/* Enter sends the form, with several fields in it. */}
        <button type="submit" hidden />
      </form>
      <p class="mt-4 text-[0.8125rem] text-muted">{t(KINDS[kind].hint)}</p>
    </Dialog>
  );
}

/** The two questions, and the settings that are only on or off. */
export function LimitChoice(props: { picks: TorrentPicks; ask: (kind: LimitKind) => void }) {
  const { picks } = props;
  const now = picks.now.value;
  /** Null when it cannot be told, undefined until it is read. */
  const read = useSignal<Record<OrderKey, Ticked> | null | undefined>(undefined);
  /** Pressed, and not read again yet. */
  const pressed = useSignal<Partial<Record<OrderKey, boolean>>>({});
  const running = tasks.value.filter(
    (task) => !task.finished && (task.action === "download_order" || task.action === "seed_only"),
  );
  const who = now.by === "rows" ? [...now.rows.keys()].join() : "";
  useEffect(() => {
    // Read again once what was asked is done.
    if (running.length) return;
    let mine = true;
    void readOrder(now.by === "rows" ? [...now.rows.values()] : []).then((got) => {
      if (!mine) return;
      read.value = got;
      pressed.value = {};
    });
    return () => {
      mine = false;
    };
  }, [who, now.by, running.length]);

  const busy = (key: OrderKey) =>
    read.value === undefined ||
    pressed.value[key] !== undefined ||
    running.some((task) => task.params[key] !== undefined);
  const state = (key: OrderKey): Ticked => pressed.value[key] ?? read.value?.[key] ?? false;
  const set = async (key: OrderKey, on: boolean) => {
    if (busy(key)) return;
    pressed.value = { ...pressed.value, [key]: on };
    const action = key === "seed_only" ? "seed_only" : "download_order";
    const about = t(on ? "limit.turned_on" : "limit.turned_off", { name: t(`limit.${key}`) });
    if (!(await run(action, picks.now.value, picks, { [key]: on }, about)))
      pressed.value = { ...pressed.value, [key]: undefined };
  };
  // The daemon keeps the share limits of its own torrents only.
  const away = now.by === "rows" && [...now.rows.values()].every((row) => engineOf(row) === null);
  return (
    <>
      <ul>
        {(["limits", "share_limits"] as const).map((kind) => (
          <li key={kind}>
            <button
              type="button"
              disabled={kind === "share_limits" && away}
              onClick={() => props.ask(kind)}
              class={MENU_ITEM}
            >
              <span class="w-4 shrink-0" />
              {t(KINDS[kind].ask)}
            </button>
          </li>
        ))}
      </ul>
      <ul class="border-t border-line pt-2">
        {ORDER.map((key) =>
          read.value === null ? (
            // Nobody knows what they have: a tick would lie, and one press could not turn it off.
            <li key={key} class="flex min-h-11 items-center gap-1 px-2 text-[0.8125rem] font-semibold md:min-h-8">
              <span class="min-w-0 flex-1">{t(`limit.${key}`)}</span>
              {[true, false].map((on) => (
                <button
                  key={String(on)}
                  type="button"
                  aria-label={t(on ? "limit.turned_on" : "limit.turned_off", { name: t(`limit.${key}`) })}
                  aria-disabled={busy(key)}
                  onClick={() => void set(key, on)}
                  class="h-11 cursor-pointer rounded-md px-2 text-accent hover:bg-raised aria-disabled:opacity-60 md:h-7"
                >
                  {t(on ? "limit.on" : "limit.off")}
                </button>
              ))}
            </li>
          ) : (
            <li key={key}>
              <button
                type="button"
                role="checkbox"
                aria-checked={state(key)}
                aria-disabled={busy(key)}
                onClick={() => void set(key, state(key) !== true)}
                class={MENU_ITEM}
              >
                <Tick on={state(key)} />
                {t(`limit.${key}`)}
              </button>
            </li>
          ),
        )}
      </ul>
      {read.value === null && (
        <p class="px-2 pb-1 text-xs text-muted">{t("limit.unread", { n: count(ORDER_REACH) })}</p>
      )}
    </>
  );
}
