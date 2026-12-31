import { type Signal, useSignal } from "@preact/signals";
import {
  ChevronRight,
  Copy,
  Download,
  FolderInput,
  Folder,
  Gauge,
  type LucideIcon,
  Megaphone,
  PanelRight,
  RadioTower,
  Server,
  Pause,
  Play,
  ShieldCheck,
  Tag,
  Trash2,
  Zap,
  ZapOff,
} from "lucide-preact";
import type { ComponentChildren } from "preact";
import { useEffect, useLayoutEffect, useRef } from "preact/hooks";
import { status } from "../../../api/stream";
import { count } from "../../../format";
import { t } from "../../../i18n";
import type { Ticked } from "../../../state/labels";
import { readForced } from "../../../state/limits";
import { countOf, engineOf, type Picked, type TorrentPicks, trackersOf } from "../../../state/selection";
import { elsewhere, type Target } from "../../../state/send";
import { type Action, run } from "../../../state/tasks";
import { MENU_ITEM, useOutside } from "../../menu";
import { toList } from "../focus";
import { CopyChoice } from "./copy";
import type { Asking } from "./dialogs";
import { ExportChoice } from "./export";
import { CategoryChoice, TagChoice } from "./labels";
import { LimitChoice } from "./limits";
import { SendChoice } from "./send";
import { TrackerChoice } from "./trackers";

/** Where the pointer, or the row the keyboard is on, was. */
export interface Point {
  x: number;
  y: number;
}
type Sub = "category" | "tags" | "limits" | "tracker" | "engine" | "copy" | "export";

const EDGE = 8;
/** So a pointer on its way to a submenu can cross the lines in between. */
const HOVER_MS = 200;

/** A panel kept on the screen, also when what is in it grows. */
function Floating(props: {
  at: Point;
  /** Its right edge goes there when the right has no room. */
  otherwise: number;
  class: string;
  label: string;
  children: ComponentChildren;
  onEnter?: () => void;
}) {
  const box = useRef<HTMLDivElement>(null);
  const { at, otherwise } = props;
  useLayoutEffect(() => {
    const node = box.current;
    if (!node) return;
    const place = () => {
      const { offsetWidth: w, offsetHeight: h } = node;
      const left = at.x + w + EDGE <= innerWidth ? at.x : otherwise - w;
      node.style.left = `${Math.max(EDGE, left)}px`;
      node.style.top = `${Math.max(EDGE, Math.min(at.y, innerHeight - h - EDGE))}px`;
    };
    const watcher = new ResizeObserver(place);
    watcher.observe(node);
    place();
    return () => watcher.disconnect();
  }, [at.x, at.y, otherwise]);
  return (
    <div
      ref={box}
      role="group"
      aria-label={props.label}
      tabIndex={-1}
      data-panel
      onPointerEnter={props.onEnter}
      class={`fixed z-30 flex max-h-[calc(100dvh-1rem)] flex-col gap-2 overflow-y-auto rounded-xl border border-line-strong bg-surface p-2 shadow-lg outline-none ${props.class}`}
    >
      {props.children}
    </div>
  );
}

/** What a right-click on the selected torrents offers. */
export function ContextMenu(props: {
  picks: TorrentPicks;
  at: Signal<Point | null>;
  asking: Signal<Asking | null>;
  onOpen: (torrent: Picked) => void;
}) {
  const at = props.at.value;
  const n = countOf(props.picks.now.value);
  // Acted on, or hidden by other filters.
  useEffect(() => {
    if (n === 0) props.at.value = null;
  }, [n]);
  if (!at || n === 0) return null;
  return <Open key={at} {...props} at={at} close={() => (props.at.value = null)} />;
}

function Open(props: { picks: TorrentPicks; at: Point; asking: Signal<Asking | null>; onOpen: (torrent: Picked) => void; close: () => void }) {
  const { picks, at } = props;
  const now = picks.now.value;
  const rows = now.by === "rows" ? [...now.rows.values()] : null;
  const n = countOf(now);
  const box = useRef<HTMLDivElement>(null);
  const sub = useSignal<{ which: Sub; at: Point; otherwise: number; line: HTMLElement } | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  /** Undefined until it is read. */
  const forced = useSignal<Ticked | null | undefined>(undefined);

  const close = () => {
    props.close();
    toList();
  };
  useEffect(() => {
    box.current?.querySelector<HTMLElement>("[data-panel]")?.focus({ preventScroll: true });
    const gone = () => props.close();
    addEventListener("resize", gone);
    return () => {
      clearTimeout(timer.current);
      removeEventListener("resize", gone);
    };
  }, []);

  useOutside(box, true, props.close);
  // What had the focus can leave: the keys must still reach the menu.
  useLayoutEffect(() => {
    if (document.activeElement === document.body)
      box.current?.querySelector<HTMLElement>("[data-panel]")?.focus({ preventScroll: true });
  });

  const partial = rows?.filter((r) => !r.done && engineOf(r) !== null) ?? [];
  useEffect(() => {
    void readForced(partial).then((got) => (forced.value = got));
  }, []);

  const act = (action: Action) => () => {
    close();
    void run(action, now, picks);
  };
  const ask = (about: Asking["about"], target?: Target) => () => {
    close();
    props.asking.value = { about, selection: picks.now.value, target };
  };
  const open = (which: Sub, line: HTMLElement) => {
    clearTimeout(timer.current);
    if (sub.value?.which === which) return;
    const side = line.getBoundingClientRect();
    sub.value = { which, line, at: { x: side.right + 4, y: side.top - EDGE }, otherwise: side.left - 4 };
  };
  const enter = () => box.current?.querySelector<HTMLElement>("[data-panel] ~ [data-panel]")?.focus({ preventScroll: true });
  const leave = () => {
    const line = sub.value?.line;
    sub.value = null;
    line?.focus({ preventScroll: true });
  };
  const later = (then: () => void) => {
    clearTimeout(timer.current);
    timer.current = setTimeout(() => {
      // A pointer that passes by must not take a text being typed.
      if (!document.activeElement?.closest("[data-panel]")?.querySelector("input[type=text]:focus")) then();
    }, HOVER_MS);
  };

  const line = (Icon: LucideIcon, label: string, onClick: () => void, { end, tone = "", off = false }: { end?: string; tone?: string; off?: boolean } = {}) => (
    <li key={label} onPointerEnter={() => later(() => (sub.value = null))}>
      <button type="button" disabled={off} onClick={onClick} class={`${MENU_ITEM} ${tone}`}>
        <Icon size={15} class={`shrink-0 ${tone || "text-muted"}`} aria-hidden="true" />
        <span class="flex-1">{label}</span>
        {end && <kbd class="font-sans text-xs font-normal text-muted">{end}</kbd>}
      </button>
    </li>
  );
  const opens = (Icon: LucideIcon, label: string, which: Sub) => (
    <li
      key={which}
      onPointerEnter={(e) => {
        const button = e.currentTarget.querySelector("button");
        later(() => button && open(which, button));
      }}
    >
      <button
        type="button"
        data-opens
        aria-expanded={sub.value?.which === which}
        onClick={(e) => {
          open(which, e.currentTarget);
          // Pressed with the keyboard: it goes on in there.
          if (e.detail === 0) requestAnimationFrame(enter);
        }}
        class={`${MENU_ITEM} aria-expanded:bg-raised`}
      >
        <Icon size={15} class="shrink-0 text-muted" aria-hidden="true" />
        <span class="flex-1">{label}</span>
        <ChevronRight size={14} class="text-muted" aria-hidden="true" />
      </button>
    </li>
  );

  const keys = (e: KeyboardEvent) => {
    const from = document.activeElement as HTMLElement;
    const panel = from.closest<HTMLElement>("[data-panel]");
    const inside = panel?.matches("[data-panel] ~ [data-panel]");
    const typing = from.matches("input:not([type=checkbox])");
    if (e.key === "Escape") {
      if (inside) leave();
      else close();
    } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      const lines = [...(panel?.querySelectorAll<HTMLElement>("button:not(:disabled), input") ?? [])];
      const place = lines.indexOf(from);
      const down = e.key === "ArrowDown";
      const next = place < 0 ? (down ? 0 : lines.length - 1) : (place + (down ? 1 : -1) + lines.length) % lines.length;
      lines[next]?.focus();
    } else if (e.key === "ArrowRight" && from.matches("[data-opens]")) {
      from.click();
    } else if (e.key === "ArrowLeft" && inside && !typing) leave();
    else if (e.key === "Delete" && !typing) ask("remove")();
    else return;
    e.preventDefault();
    e.stopPropagation();
  };

  // By filters, nobody knows: the daemon leaves out those it does not apply to.
  const stopped = !rows || rows.some((r) => r.stopped !== false);
  const running = !rows || rows.some((r) => r.stopped !== true);
  const downloads = picks.marks && (!rows || partial.length > 0);
  const one = rows?.length === 1 ? rows[0] : undefined;
  const which = sub.value?.which;
  const trackers = trackersOf(now);
  const LABELS: Record<Sub, string> = {
    category: t("torrent.category"),
    tags: t("torrent.tags"),
    limits: t("limit.menu"),
    tracker: t("torrent.tracker"),
    engine: t("send.menu"),
    copy: t("copy.menu"),
    export: t("export.menu"),
  };
  return (
    <div ref={box} onKeyDown={keys} onContextMenu={(e) => e.preventDefault()}>
      <Floating at={at} otherwise={at.x} class="w-64" label={t("selection.count", { count: n, n: count(n) })}>
        {!one && (
          <p class="px-2 pt-1 text-xs font-semibold text-muted">{t("selection.count", { count: n, n: count(n) })}</p>
        )}
        {one && (
          <ul class="border-b border-line pb-2">
            {line(PanelRight, t("panel.open"), () => {
              close();
              props.onOpen(one);
            }, { end: t("panel.open_key") })}
          </ul>
        )}
        <ul>
          {stopped && line(Play, t("action.start"), act("start"))}
          {running && line(Pause, t("action.stop"), act("stop"))}
          {/* Both stay, or the lines under them would move while they are read. */}
          {downloads && line(Zap, t("action.pin"), act("pin"), { off: rows !== null && (forced.value === undefined || forced.value === true) })}
          {downloads && line(ZapOff, t("action.unpin"), act("unpin"), { off: rows !== null && (forced.value === undefined || forced.value === false) })}
          {line(Megaphone, t("action.announce"), act("reannounce"))}
          {line(ShieldCheck, t("action.recheck"), act("recheck"))}
        </ul>
        <ul class="border-t border-line pt-2">
          {opens(Folder, LABELS.category, "category")}
          {picks.marks && opens(Tag, LABELS.tags, "tags")}
          {line(FolderInput, t("action.move"), ask("move"))}
          {opens(Gauge, LABELS.limits, "limits")}
          {trackers === "one" && opens(RadioTower, LABELS.tracker, "tracker")}
          {trackers === "several" && line(RadioTower, t("tracker.replace"), ask("announce"))}
          {elsewhere(status.value?.engines ?? []) && opens(Server, LABELS.engine, "engine")}
          {one && opens(Copy, LABELS.copy, "copy")}
          {opens(Download, LABELS.export, "export")}
        </ul>
        <ul class="border-t border-line pt-2">
          {line(Trash2, t("action.remove"), ask("remove"), { end: t("action.delete_key"), tone: "text-bad" })}
        </ul>
      </Floating>
      {sub.value && which && (
        <Floating
          key={which}
          at={sub.value.at}
          otherwise={sub.value.otherwise}
          class="w-72"
          label={LABELS[which]}
          onEnter={() => clearTimeout(timer.current)}
        >
          {which === "category" && <CategoryChoice picks={picks} close={close} />}
          {which === "tags" && <TagChoice picks={picks} />}
          {which === "limits" && <LimitChoice picks={picks} ask={(kind) => ask(kind)()} />}
          {which === "tracker" && one && <TrackerChoice row={one} close={close} edit={ask("edit_trackers")} />}
          {which === "engine" && (
            <SendChoice picks={picks} close={close} ask={(target) => ask("leave", target)()} />
          )}
          {which === "copy" && one && <CopyChoice row={one} close={close} />}
          {which === "export" && <ExportChoice picks={picks} close={close} ask={ask("torrent_files")} />}
        </Floating>
      )}
    </div>
  );
}
