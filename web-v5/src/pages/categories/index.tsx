import { useSignal } from "@preact/signals";
import { ArrowRight, ChevronRight } from "lucide-preact";
import { useEffect, useRef } from "preact/hooks";
import { status } from "../../api/stream";
import { count } from "../../format";
import { t } from "../../i18n";
import { held, type Orphan, orphans, readCategories } from "../../state/categories";
import { every } from "../../state/drain";
import { categories, type Category, homesIn, unread } from "../../state/labels";
import { byRole, ROLES } from "../../state/roles";
import { holdPage } from "../../state/route";
import { Dialog, DialogButton } from "../../ui/dialog";
import { DeleteDialog } from "./delete";
import { Editor } from "./editor";

/** What the form is about: a category, a label to make one of, or nothing yet. */
export type Subject = Category | Orphan | "new";
const keyOf = (subject: Subject) => (subject === "new" ? "" : subject.name);

export function Categories() {
  useEffect(() => every(readCategories, 60_000), []);
  const open = useSignal<Subject | null>(null);
  /** What was asked for while the form holds something unsaved. */
  const next = useSignal<{ go: () => void } | null>(null);
  const late = useSignal("");
  const deleting = useSignal<string | null>(null);
  const changed = useRef(false);
  const page = useRef<HTMLDivElement>(null);
  const known = categories.value;

  const setChanged = (is: boolean) => {
    changed.current = is;
    holdPage(is ? unlessKept : null);
  };
  /** At once, or once the user lets go of what is typed. */
  const unlessKept = (go: () => void) => {
    if (open.value && changed.current) next.value = { go };
    else go();
  };
  useEffect(() => () => holdPage(null), []);
  const show = (subject: Subject) => {
    if (open.value && keyOf(open.value) === keyOf(subject)) return;
    late.value = "";
    unlessKept(() => (open.value = subject));
  };
  const close = (name = open.value ? keyOf(open.value) : "") => {
    open.value = null;
    setChanged(false);
    // The form had the focus: back to its row, or to the button of a new one.
    setTimeout(() => {
      const rows = [...(page.current?.querySelectorAll<HTMLElement>("[data-name]") ?? [])];
      (rows.find((r) => r.dataset.name === name) ?? page.current?.querySelector<HTMLElement>("[data-new]"))?.focus();
    });
  };

  return (
    <div ref={page} class="flex items-start gap-4">
      <div class="flex min-w-0 flex-1 flex-col gap-3">
        <div class="flex flex-wrap items-center gap-3">
          <p class="min-w-0 flex-1 basis-60 text-[0.8125rem] text-muted">{t("cat.intro")}</p>
          <button
            type="button"
            data-new
            onClick={() => show("new")}
            class="h-11 cursor-pointer rounded-lg border border-line-strong px-3 text-[0.8125rem] font-semibold hover:bg-raised md:h-8.5"
          >
            {t("cat.new")}
          </button>
        </div>
        {unread.value && (
          <p role="status" class="text-[0.8125rem] text-bad">
            {t("cat.unread")}
          </p>
        )}
        {late.value && (
          <p role="alert" class="text-[0.8125rem] text-bad wrap-anywhere">
            {late.value}
          </p>
        )}
        {known ? (
          known.length > 0 ? (
            <Table known={known} open={open.value} onOpen={show} />
          ) : (
            <p class="rounded-xl border border-line bg-surface px-4 py-12 text-center text-muted">{t("cat.none")}</p>
          )
        ) : (
          !unread.value && <div class="h-60 animate-pulse rounded-xl border border-line bg-surface" />
        )}
        {orphans.value.map((orphan) => (
          <Lost key={orphan.name} orphan={orphan} onAdopt={() => show(orphan)} onDelete={() => (deleting.value = orphan.name)} />
        ))}
      </div>
      {open.value && (
        <Editor
          key={keyOf(open.value)}
          subject={open.value}
          onChanged={setChanged}
          onDelete={(name) => (deleting.value = name)}
          onLeave={() => unlessKept(close)}
          onSaved={close}
          onLate={(problem) => (late.value = problem)}
        />
      )}
      {deleting.value !== null && (
        <DeleteDialog
          name={deleting.value}
          onClose={(done) => {
            const name = deleting.value;
            deleting.value = null;
            if (!done) return;
            if (open.value && keyOf(open.value) === name) close();
            // What asked for it is about to go. The question goes first, and gives the focus back.
            setTimeout(() => page.current?.querySelector<HTMLElement>("[data-new]")?.focus());
          }}
        />
      )}
      {next.value && (
        <Dialog
          title={t("cat.discard_title")}
          onClose={() => (next.value = null)}
          footer={
            <>
              <DialogButton tone="plain" autofocus onClick={() => (next.value = null)}>
                {t("cat.keep_editing")}
              </DialogButton>
              <DialogButton
                tone="danger"
                onClick={() => {
                  const go = next.value?.go;
                  setChanged(false);
                  next.value = null;
                  go?.();
                }}
              >
                {t("cat.discard")}
              </DialogButton>
            </>
          }
        >
          <p>{t("cat.discard_body")}</p>
        </Dialog>
      )}
    </div>
  );
}

const DOT = { race: "bg-race", hoard: "bg-hoard" };

function Table(props: { known: readonly Category[]; open: Subject | null; onOpen: (category: Category) => void }) {
  const roles = status.value && byRole(status.value.engines);
  const homes = homesIn(props.known);
  const sent = new Set(props.known.map((c) => c.graduate_to));
  return (
    <div class="overflow-hidden rounded-xl border border-line bg-surface">
      <table class="w-full table-fixed text-[0.8125rem] max-md:table-auto">
        <thead class="bg-raised text-xs max-md:sr-only">
          <tr class="h-8">
            <th scope="col" class="px-4 text-left font-semibold">
              {t("torrent.category")}
            </th>
            <th scope="col" class="w-40 px-2 text-left font-semibold full:w-64">
              {t("cat.after")}
            </th>
            <th scope="col" class="w-25 px-4 text-right font-semibold">
              {t("cat.torrents")}
            </th>
          </tr>
        </thead>
        {ROLES.map((role) => {
          const mine = props.known.filter((c) => c.mode === role);
          return (
            mine.length > 0 && (
              <tbody key={role}>
                <tr class="h-8 border-t border-line bg-page/40">
                  <th scope="rowgroup" colSpan={3} class="px-4 text-left font-semibold">
                    <span class={`mr-2 inline-block size-2 rounded-full ${DOT[role]}`} />
                    {t(`nav.${role}`)}
                    {roles && (
                      <span class="ml-2 font-normal text-muted tabular-nums">
                        {t("header.torrents", { count: roles[role].torrents, n: count(roles[role].torrents) })}
                      </span>
                    )}
                  </th>
                </tr>
                {mine.map((category) => (
                  <Line key={category.name} category={category} homes={homes} fed={sent.has(category.name)} here={props.open !== null && keyOf(props.open) === category.name} onOpen={props.onOpen} />
                ))}
              </tbody>
            )
          );
        })}
      </table>
    </div>
  );
}

function Line(props: { category: Category; homes: readonly string[]; fed: boolean; here: boolean; onOpen: (category: Category) => void }) {
  const { category, here } = props;
  const { graduate_to: next } = category;
  const goes = category.mode === "race" && next;
  const lost = goes && !props.homes.includes(goes);
  const after = goes
    ? lost
      ? t("cat.next_gone", { name: goes })
      : goes
    : t(category.mode === "race" ? "cat.nowhere" : category.transit && props.fed ? "cat.transits" : "cat.stays");
  return (
    <tr
      onClick={() => props.onOpen(category)}
      class={`h-13 cursor-pointer border-t border-line ${here ? "bg-accent/20" : "hover:bg-raised/50"}`}
    >
      <td class="px-4 max-md:w-full max-md:max-w-0 max-md:pr-0">
        <button
          type="button"
          data-name={category.name}
          aria-current={here || undefined}
          class="block w-full cursor-pointer truncate text-left text-sm font-semibold"
        >
          {category.name}
        </button>
        <p class="truncate text-xs text-muted">
          {goes ? <span class={`md:hidden ${lost ? "text-warn" : ""}`}>{t("cat.then", { category: after })}</span> : null}
          <span class={goes ? "max-md:hidden" : ""}>{category.save_path}</span>
        </p>
      </td>
      <td class="px-2 max-md:hidden">
        <span class={`flex items-center gap-2 ${lost ? "text-warn" : goes ? "" : "text-muted"}`}>
          {goes && <ArrowRight size={14} class="shrink-0 text-muted" aria-hidden="true" />}
          <span class="truncate" title={after}>{after}</span>
        </span>
      </td>
      <td class="px-4 text-right tabular-nums">
        <span class="inline-flex items-center gap-2">
          {held.value && count(held.value[category.name] ?? 0)}
          <ChevronRight size={16} class="text-muted md:hidden" aria-hidden="true" />
        </span>
      </td>
    </tr>
  );
}

function Lost(props: { orphan: Orphan; onAdopt: () => void; onDelete: () => void }) {
  const { name, torrents } = props.orphan;
  const button = "h-11 cursor-pointer rounded-lg border border-line-strong px-3 font-semibold hover:bg-raised md:h-8.5";
  return (
    <div class="flex flex-wrap items-center gap-x-3 gap-y-2 rounded-xl border border-warn/60 bg-surface px-4 py-3 text-[0.8125rem]">
      <div class="min-w-0 flex-1 basis-50">
        <p class="text-sm font-semibold wrap-anywhere">{t("cat.lost", { name })}</p>
        <p class="text-muted">{t("cat.lost_hint", { count: torrents, n: count(torrents) })}</p>
      </div>
      <button type="button" data-name={name} aria-label={t("cat.adopt_named", { name })} onClick={props.onAdopt} class={button}>
        {t("cat.adopt")}
      </button>
      <button type="button" aria-label={t("cat.delete_label_named", { name })} onClick={props.onDelete} class={button}>
        {t("cat.delete_label")}
      </button>
    </div>
  );
}

