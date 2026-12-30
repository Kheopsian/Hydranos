import { useSignal } from "@preact/signals";
import { ChevronDown, X } from "lucide-preact";
import type { ComponentChildren } from "preact";
import { useEffect } from "preact/hooks";
import { bytes, count } from "../../../format";
import { type Key, t } from "../../../i18n";
import { countOf, type Selection, type TorrentPicks } from "../../../state/selection";
import { type Action, run } from "../../../state/tasks";
import { Dialog } from "../../dialog";
import { Menu } from "../../menu";
import { CategoryChoice, TagChoice } from "./labels";
import { MoveDialog } from "./move";
import { RemoveDialog } from "./remove";

interface Props {
  picks: TorrentPicks;
}

const BUTTON =
  "flex h-11 cursor-pointer items-center justify-center gap-1.5 rounded-lg border border-line-strong bg-surface px-3 text-[0.8125rem] font-semibold whitespace-nowrap hover:bg-raised disabled:cursor-default disabled:opacity-60 md:h-8.5";

const MORE: readonly { action: Action; label: Key }[] = [
  { action: "start", label: "action.start" },
  { action: "pin", label: "action.pin" },
  { action: "unpin", label: "action.unpin" },
  { action: "recheck", label: "action.recheck" },
];

function Buttons({ picks, up }: Props & { up?: boolean }) {
  const removing = useSignal<Selection | null>(null);
  const moving = useSignal<Selection | null>(null);
  /** On a phone, the labels get a sheet of their own. */
  const sheet = useSignal<"category" | "tags" | null>(null);
  const none = countOf(picks.now.value) === 0;
  const button = (action: Action, label: Key) => (
    <button
      type="button"
      disabled={none}
      onClick={() => void run(action, picks.now.value, picks)}
      class={BUTTON}
    >
      {t(label)}
    </button>
  );
  const move = () => (moving.value = picks.now.value);
  const entry = (label: Key, onClick: () => void, shown = "") => (
    <li key={label} class={shown}>
      <button
        type="button"
        disabled={none}
        onClick={onClick}
        class="h-11 w-full cursor-pointer rounded-md px-2 text-left text-[0.8125rem] font-semibold hover:bg-raised md:h-8"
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
      {button("stop", "action.stop")}
      {button("reannounce", "action.announce")}
      {!up && (
        <>
          <Menu class={BUTTON} label={opens("torrent.category")}>
            {(close) => <CategoryChoice picks={picks} close={close} />}
          </Menu>
          <Menu class={BUTTON} label={opens("torrent.tags")}>
            {() => <TagChoice picks={picks} />}
          </Menu>
          <button type="button" disabled={none} onClick={move} class={`${BUTTON} @max-[62rem]/bar:hidden`}>
            {t("action.move")}
          </button>
        </>
      )}
      <Menu
        up={up}
        class={`${BUTTON} w-full`}
        label={
          <>
            {t("action.more")}
            <ChevronDown size={14} class={up ? "rotate-180" : ""} aria-hidden="true" />
          </>
        }
      >
        {(close) => (
          <ul>
            {up && (
              <>
                {entry("torrent.category", () => {
                  close();
                  sheet.value = "category";
                })}
                {entry("torrent.tags", () => {
                  close();
                  sheet.value = "tags";
                })}
                {entry("action.move", () => {
                  close();
                  move();
                })}
              </>
            )}
            {/* The bar has no room for it beside the filter panel. */}
            {!up &&
              entry(
                "action.move",
                () => {
                  close();
                  move();
                },
                "hidden @max-[62rem]/bar:block",
              )}
            {MORE.map(({ action, label }) =>
              entry(label, () => {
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
        onClick={() => (removing.value = picks.now.value)}
        class={`${BUTTON} text-bad`}
      >
        {t("action.remove")}
      </button>
      {sheet.value && (
        <Dialog
          title={t(sheet.value === "category" ? "torrent.category" : "torrent.tags")}
          onClose={() => (sheet.value = null)}
        >
          {sheet.value === "category" ? (
            <CategoryChoice picks={picks} close={() => (sheet.value = null)} />
          ) : (
            <TagChoice picks={picks} />
          )}
        </Dialog>
      )}
      {moving.value && (
        <MoveDialog picks={picks} selection={moving.value} onClose={() => (moving.value = null)} />
      )}
      {removing.value && (
        <RemoveDialog
          picks={picks}
          selection={removing.value}
          onClose={() => (removing.value = null)}
        />
      )}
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
export function ActionBar(props: Props) {
  // It leaves with its buttons: the keyboard goes on in the table.
  useEffect(
    () => () =>
      queueMicrotask(() => {
        if (document.activeElement !== document.body) return;
        document.querySelector<HTMLElement>("[role=grid]")?.focus({ preventScroll: true });
      }),
    [],
  );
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
export function PhoneActions(props: Props) {
  return (
    <div class="grid shrink-0 grid-cols-4 gap-2 *:min-w-0">
      <Buttons {...props} up />
    </div>
  );
}
