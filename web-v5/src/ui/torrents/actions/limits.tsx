import { useSignal } from "@preact/signals";
import { useEffect, useId } from "preact/hooks";
import { count } from "../../../format";
import { type Key, t } from "../../../i18n";
import type { Ticked } from "../../../state/labels";
import {
  KEEP,
  KEYS,
  type Limit,
  type LimitKey,
  type LimitKind,
  numberOf,
  ORDER,
  ORDER_REACH,
  type OrderKey,
  readLimits,
  readOrder,
} from "../../../state/limits";
import { countOf, type Selection, type TorrentPicks } from "../../../state/selection";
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
const MODES: Record<LimitKind, readonly Limit["mode"][]> = {
  limits: ["none", "own"],
  share_limits: ["engine", "none", "own"],
};

function LimitLine(props: {
  kind: LimitKind;
  name: LimitKey;
  value: Limit;
  /** What it has now is known: there is nothing to keep blindly. */
  known: boolean;
  onChange: (next: Limit) => void;
}) {
  const { kind, name, value, onChange } = props;
  const id = useId();
  const unit = UNIT[name];
  const wrong = value.mode === "own" && value.amount.trim() !== "" && numberOf(name, value) === null;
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
          {MODES[kind].map((mode) => (
            <option key={mode} value={mode}>
              {t(kind === "limits" && mode === "none" ? "limit.no_own" : `limit.mode_${mode as "engine" | "none" | "own"}`)}
            </option>
          ))}
        </select>
        {value.mode === "own" && (
          <>
            <TextInput
              value={value.amount}
              onInput={(amount) => onChange({ mode: "own", amount: amount.replace(",", ".") })}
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
          {t(kind === "limits" ? "limit.wrong" : "limit.wrong_share")}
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
  const values = useSignal<Partial<Record<LimitKey, Limit>>>({});
  const known = useSignal(false);
  const reading = useSignal(one !== undefined);
  useEffect(() => {
    if (!one) return;
    void readLimits(kind, one).then((now) => {
      reading.value = false;
      if (!now) return;
      known.value = true;
      values.value = now;
    });
  }, []);
  const numbers = keys.map((key) => [key, numberOf(key, values.value[key] ?? KEEP)] as const);
  const ready =
    !reading.value && numbers.every(([, v]) => v !== null) && numbers.some(([, v]) => v !== undefined);
  const go = () => {
    if (!ready) return;
    onClose();
    void run(kind, selection, props.picks, Object.fromEntries(numbers.filter(([, v]) => v !== undefined)));
  };
  return (
    <Dialog
      title={t("task.about", {
        action: t(kind === "limits" ? "limit.rate" : "limit.share"),
        about: one?.name ?? t("limit.torrents", { count: n, n: count(n) }),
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
        <fieldset disabled={reading.value} aria-busy={reading.value} class="flex flex-col gap-4 disabled:opacity-60">
          {keys.map((key) => (
            <LimitLine
              key={key}
              kind={kind}
              name={key}
              value={values.value[key] ?? KEEP}
              known={known.value}
              onChange={(next) => (values.value = { ...values.value, [key]: next })}
            />
          ))}
        </fieldset>
        {/* Enter sends the form, with several fields in it. */}
        <button type="submit" hidden />
      </form>
      <p class="mt-4 text-[0.8125rem] text-muted">{t(kind === "limits" ? "limit.rate_hint" : "limit.share_hint")}</p>
    </Dialog>
  );
}

/** The two questions, and the settings that are only on or off. */
export function LimitChoice(props: { picks: TorrentPicks; ask: (kind: "limits" | "share_limits") => void }) {
  const { picks } = props;
  const now = picks.now.value;
  const read = useSignal<Record<OrderKey, Ticked> | null | undefined>(undefined);
  /** Pressed here, where what the torrents have cannot be read. */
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
      if (mine) read.value = got;
    });
    return () => {
      mine = false;
    };
  }, [who, now.by, running.length]);

  const busy = (key: OrderKey) => running.find((task) => task.params[key] !== undefined);
  const state = (key: OrderKey): Ticked => busy(key)?.params[key] ?? read.value?.[key] ?? pressed.value[key] ?? false;
  const press = (key: OrderKey) => {
    if (busy(key) || read.value === undefined) return;
    const on = state(key) !== true;
    pressed.value = { ...pressed.value, [key]: on };
    const action = key === "seed_only" ? "seed_only" : "download_order";
    void run(action, picks.now.value, picks, { [key]: on }, t(on ? "limit.turned_on" : "limit.turned_off", { name: t(`limit.${key}`) }));
  };
  return (
    <>
      <ul>
        {(["limits", "share_limits"] as const).map((kind) => (
          <li key={kind}>
            <button type="button" onClick={() => props.ask(kind)} class={MENU_ITEM}>
              <span class="w-4 shrink-0" />
              {t(kind === "limits" ? "limit.rate_ask" : "limit.share_ask")}
            </button>
          </li>
        ))}
      </ul>
      <ul class="border-t border-line pt-2">
        {ORDER.map((key) => (
          <li key={key}>
            <button
              type="button"
              role="checkbox"
              aria-checked={state(key)}
              aria-disabled={!!busy(key) || read.value === undefined}
              onClick={() => press(key)}
              class={MENU_ITEM}
            >
              <Tick on={state(key)} />
              {t(`limit.${key}`)}
            </button>
          </li>
        ))}
      </ul>
      {read.value === null && (
        <p class="px-2 pb-1 text-xs text-muted">{t("limit.unread", { n: count(ORDER_REACH) })}</p>
      )}
    </>
  );
}
