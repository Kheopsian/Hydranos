import type { Signal } from "@preact/signals";
import { ChevronDown, X } from "lucide-preact";
import type { ComponentChildren } from "preact";
import { status } from "../../../api/stream";
import { bytes, count } from "../../../format";
import { type Key, t } from "../../../i18n";
import { countOf, type TorrentPicks, trackersOf } from "../../../state/selection";
import { elsewhere } from "../../../state/send";
import { type Action, run } from "../../../state/tasks";
import { Menu, MENU_ITEM } from "../../menu";
import { useListAfter } from "../focus";
import type { Asking } from "./dialogs";
import { CategoryChoice, TagChoice } from "./labels";

interface Props {
  picks: TorrentPicks;
}
interface Asked extends Props {
  asking: Signal<Asking | null>;
}

const BUTTON =
  "flex h-11 cursor-pointer items-center justify-center gap-1.5 rounded-lg border border-line-strong bg-surface px-3 text-[0.8125rem] font-semibold whitespace-nowrap hover:bg-raised disabled:cursor-default disabled:opacity-60 md:h-8.5";

const LABELS = {
  stop: "action.stop",
  reannounce: "action.announce",
  start: "action.start",
  pin: "action.pin",
  unpin: "action.unpin",
  recheck: "action.recheck",
} as const satisfies Partial<Record<Action, Key>>;
type Plain = keyof typeof LABELS;
const MORE: readonly Plain[] = ["start", "pin", "unpin", "recheck"];

/** In a narrow place, the labels and the move go under More. */
export function Buttons({ picks, asking, narrow }: Asked & { narrow?: "phone" | "panel" }) {
  const phone = narrow === "phone";
  const none = countOf(picks.now.value) === 0;
  const { value } = picks.now;
  const one = value.by === "rows" && value.rows.size === 1;
  const trackers = trackersOf(value);
  const stopped = value.by === "rows" && !none && [...value.rows.values()].every((r) => r.stopped === true);
  const shown: readonly Plain[] = [
    stopped ? "start" : "stop",
    ...(narrow === "panel" ? (["recheck"] as const) : []),
    "reannounce",
  ];
  const button = (action: Action, label: Key, place: number) => (
    <button
      // Start takes the place of Stop, and keeps the focus.
      key={place}
      type="button"
      disabled={none}
      onClick={() => void run(action, picks.now.value, picks)}
      class={BUTTON}
    >
      {t(label)}
    </button>
  );
  const ask = (about: Asking["about"]) => (asking.value = { about, selection: picks.now.value });
  const entry = (label: Key, onClick: () => void, shown = "") => (
    <li key={label} class={shown}>
      <button
        type="button"
        disabled={none}
        onClick={onClick}
        class={MENU_ITEM}
      >
        {t(label)}
      </button>
    </li>
  );
  const opens = (label: Key) => (
    <>
      {t(label)}
      <ChevronDown size={14} aria-hidden="true" />
    </>
  );
  return (
    <>
      {shown.map((action, i) => button(action, LABELS[action], i))}
      {!narrow && (
        <>
          <Menu class={BUTTON} label={opens("torrent.category")}>
            {(close) => <CategoryChoice picks={picks} close={close} />}
          </Menu>
          {picks.marks && (
            <Menu class={BUTTON} label={opens("torrent.tags")}>
              {() => <TagChoice picks={picks} />}
            </Menu>
          )}
          <button type="button" disabled={none} onClick={() => ask("move")} class={`${BUTTON} @max-[62rem]/bar:hidden`}>
            {t("action.move")}
          </button>
        </>
      )}
      <Menu
        up={phone}
        class={`${BUTTON} w-full`}
        label={
          <>
            {t("action.more")}
            <ChevronDown size={14} class={phone ? "rotate-180" : ""} aria-hidden="true" />
          </>
        }
      >
        {(close) => (
          <ul>
            {narrow &&
              (picks.marks ? (["category", "tags"] as const) : (["category"] as const)).map((which) =>
                entry(`torrent.${which}`, () => {
                  close();
                  ask(which);
                }),
              )}
            {/* The bar has no room for it on a phone, or beside the filter panel. */}
            {entry(
              "action.move",
              () => {
                close();
                ask("move");
              },
              narrow ? "" : "hidden @max-[62rem]/bar:block",
            )}
            {entry("limit.menu", () => {
              close();
              ask("order");
            })}
            {elsewhere(status.value?.engines ?? []) &&
              entry("send.menu", () => {
                close();
                ask("engine");
              })}
            {trackers === "one" &&
              entry("torrent.tracker", () => {
                close();
                ask("tracker");
              })}
            {trackers === "several" &&
              entry("tracker.replace", () => {
                close();
                ask("announce");
              })}
            {one &&
              entry("copy.menu", () => {
                close();
                ask("copy");
              })}
            {entry("export.menu", () => {
              close();
              ask("export");
            })}
            {MORE.filter((action) => !shown.includes(action)).map((action) =>
              entry(LABELS[action], () => {
                close();
                void run(action, picks.now.value, picks);
              }),
            )}
          </ul>
        )}
      </Menu>
      <button
        type="button"
        disabled={none}
        onClick={() => ask("remove")}
        class={`${BUTTON} text-bad`}
      >
        {t("action.remove")}
      </button>
    </>
  );
}

/** What is selected, in words, and the way to take everything that matches. */
function Summary({ picks, children }: Props & { children?: ComponentChildren }) {
  const { list } = picks;
  const now = picks.now.value;
  const n = countOf(now);
  const matched = list.filtered.value ?? 0;
  const size = now.by === "rows" ? [...now.rows.values()].reduce((sum, r) => sum + r.size, 0) : null;
  return (
    <>
      <p role="status" class="flex flex-wrap items-baseline gap-x-2 md:flex-nowrap">
        <span class="font-semibold whitespace-nowrap">
          {t("selection.count", { count: n, n: count(n) })}
        </span>
        <span class="text-[0.8125rem] whitespace-nowrap text-muted @max-[62rem]/bar:hidden">
          {size === null
            ? t(now.by === "filters" && now.filters.length ? "selection.matching" : "selection.everything")
            : bytes(size)}
        </span>
      </p>
      {children}
      {now.by === "rows" && matched > n && !list.stale.value && (
        <button
          type="button"
          onClick={() => picks.all()}
          class="cursor-pointer text-[0.8125rem] font-semibold whitespace-nowrap text-accent hover:underline max-md:h-11"
        >
          {t("selection.all", { n: count(matched) })}
        </button>
      )}
    </>
  );
}

function Leave({ picks }: Props) {
  return (
    <button
      type="button"
      aria-label={t("selection.clear")}
      title={t("selection.clear")}
      onClick={() => picks.clear()}
      class="flex h-11 w-9 shrink-0 cursor-pointer items-center justify-center text-muted hover:text-text md:h-8.5"
    >
      <X size={16} aria-hidden="true" />
    </button>
  );
}

/** In the place of the filters, so the table does not move when a row is pressed. */
export function ActionBar(props: Asked) {
  useListAfter();
  return (
    <div class="@container/bar relative z-20 -my-1 shrink-0">
      <div class="flex min-h-11 flex-wrap items-center gap-2 rounded-lg border border-accent bg-accent/20 py-1 pr-1 pl-3.5">
        <Summary {...props} />
        <div class="ml-auto flex flex-wrap items-center gap-2">
          <Buttons {...props} />
          <Leave picks={props.picks} />
        </div>
      </div>
    </div>
  );
}

/** On a phone, what is selected goes above the list and the actions under it. */
export function PhoneSummary(props: Props) {
  return (
    <div class="-my-1 flex min-h-11 items-center gap-1">
      <Leave picks={props.picks} />
      <Summary {...props}>
        <span class="flex-1" />
      </Summary>
    </div>
  );
}
export function PhoneActions(props: Asked) {
  return (
    <div class="grid shrink-0 grid-cols-4 gap-2 *:min-w-0">
      <Buttons {...props} narrow="phone" />
    </div>
  );
}
