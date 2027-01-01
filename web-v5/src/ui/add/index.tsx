import { useSignal } from "@preact/signals";
import { ArrowRight, ChevronDown, ChevronRight, File as FileIcon, FileX, Upload, X } from "lucide-preact";
import { useEffect, useId, useRef } from "preact/hooks";
import { api } from "../../api/client";
import { status } from "../../api/stream";
import { bytes, count } from "../../format";
import { t } from "../../i18n";
import {
  addAll,
  type AddedFile,
  addFiles,
  adding,
  canChoose,
  type Choice,
  dropFile,
  freeAt,
  isAway,
  itemsOf,
  leaveOut,
  linksIn,
  outOf,
  type Place,
  placeOf,
  sourceOf,
  unfolded,
  type Volume,
} from "../../state/add";
import { categories, readLabels, unread } from "../../state/labels";
import { canShow, leavePreviews, previews, showFiles, stopPreview } from "../../state/preview";
import { mask } from "../../state/private";
import { BUTTON } from "../button";
import { Dialog, DialogButton } from "../dialog";
import { FileChoice } from "../file-choice";
import { dragging } from "./drop";
import { Magnets } from "./magnets";
import { Folder } from "../folder";
import { Switch } from "../switch";
import { TextInput } from "../text-input";

const FIELD = "h-11 w-full min-w-0 rounded-md border border-line-strong bg-page px-2 text-base md:h-9 md:text-[0.8125rem]";
/** Shown before the rest is asked for. */
const FEW = 5;

/** Kept from one time to the next: torrents often come in the same category. */
let last = "";

/** The window that adds torrents. It is open for as long as `adding` holds files, or none. */
export function AddWindow() {
  return adding.value && <Open files={adding.value} />;
}

function Open({ files }: { files: readonly AddedFile[] }) {
  const id = useId();
  const link = useSignal("");
  const choice = useSignal<Choice>({ category: last, engine: "", folder: "", subfolder: null, skip: false, stopped: false });
  const more = useSignal(false);
  const ready = useSignal(false);
  const volumes = useSignal<readonly Volume[]>([]);
  const set = (next: Partial<Choice>) => (choice.value = { ...choice.value, ...next });
  useEffect(() => {
    void readLabels();
    void api<{ create_subfolder: boolean }>("/api/torrents/add-defaults").then(
      (d) => {
        set({ subfolder: d.create_subfolder });
        ready.value = true;
      },
      // It can still be said, and the daemon does as set up if it is not.
      () => (ready.value = true),
    );
    void api<{ volumes: Volume[] }>("/api/storage/volumes").then(
      (got) => (volumes.value = got.volumes),
      () => {},
    );
    return leavePreviews;
  }, []);

  const engines = status.value?.engines ?? [];
  const known = categories.value ?? [];
  const links = linksIn(link.value);
  // One taken out of the field is not wanted any more.
  useEffect(() => previews.value.filter((p) => !links.includes(p.link)).forEach(stopPreview), [link.value]);
  // It may be gone since it was chosen.
  const chosen = known.some((c) => c.name === choice.value.category) ? choice.value : { ...choice.value, category: "" };
  const wrong = links.some((one) => !sourceOf(one));
  const good = files.filter((f) => f.meta);
  const reading = files.some((f) => !f.meta && !f.wrong);
  const n = good.length + links.length;
  const all = files.length + links.length;
  const place = placeOf(chosen, known, engines);
  const able = canChoose(place, engines);
  const rules = (able && !chosen.skip && known.find((c) => c.name === chosen.category)?.skip_files) || [];
  /** All of its files were left out. */
  const empty = able && good.some((f) => f.meta && f.out?.size === f.meta.files.length);
  const blocked = !n || wrong || reading || !place || empty;
  const close = () => (adding.value = null);
  const go = () => {
    if (blocked) return;
    last = chosen.category;
    leavePreviews(true);
    close();
    void addAll(good, links, chosen, able);
  };
  return (
    <Dialog
      title={all > 1 ? t("add.title_many", { count: all, n: count(all) }) : t("add.title")}
      onClose={close}
      footer={
        <>
          <DialogButton tone="plain" onClick={close}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="main" disabled={blocked} onClick={go}>
            {n > 1 ? t("add.go_many", { count: n, n: count(n) }) : t("add.go")}
          </DialogButton>
        </>
      }
    >
      <form
        class="flex flex-col gap-3"
        onSubmit={(e) => {
          e.preventDefault();
          go();
        }}
      >
        <Choose />
        <FileList files={files} able={able} rules={rules} />
        <div>
          <label for={`${id}-link`} class="mb-1 block text-xs font-semibold text-muted">
            {t("add.link")}
          </label>
          <TextInput
            id={`${id}-link`}
            value={link.value}
            onInput={(text) => (link.value = text)}
            placeholder="magnet:?xt=urn:btih:"
            describedby={`${id}-link-hint`}
            invalid={wrong}
          />
          <p id={`${id}-link-hint`} class={`mt-1 text-xs ${wrong ? "text-bad" : "text-muted"}`}>
            {t(wrong ? "add.link_wrong" : "add.link_hint")}
          </p>
          <Previews />
          {!wrong && canShow(links) && (
            <div class="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1">
              <button
                type="button"
                aria-describedby={`${id}-preview-hint`}
                onClick={() =>
                  showFiles(links, chosen, (found) => {
                    link.value = linksIn(link.value).filter((one) => one !== found).join(" ");
                  })
                }
                class={BUTTON}
              >
                {t("preview.show")}
              </button>
              <p id={`${id}-preview-hint`} class="min-w-0 flex-1 basis-60 text-xs text-muted">
                {t("preview.about")}
              </p>
            </div>
          )}
        </div>
        <div>
          <label for={`${id}-category`} class="mb-1 block text-xs font-semibold text-muted">
            {t("torrent.category")}
          </label>
          <select
            id={`${id}-category`}
            value={chosen.category}
            onChange={(e) => set({ category: e.currentTarget.value })}
            class={FIELD}
          >
            <option value="">{t(categories.value || unread.value ? "add.no_category" : "add.reading")}</option>
            {known.map(({ name }) => (
              <option key={name} value={name}>
                {mask.category(name)}
              </option>
            ))}
          </select>
          {unread.value && <p class="mt-1 text-xs text-bad">{t("add.unread")}</p>}
        </div>
        <Where
          place={place}
          size={good.reduce((sum, f) => sum + wantedOf(f, able, rules), 0)}
          many={good.length > 1 && !links.length}
          there={chosen.skip}
          volumes={volumes.value}
        />
        {!able && place && good.some((f) => f.out?.size) && (
          <p role="status" class="text-xs text-warn">
            {t("add.takes_all")}
          </p>
        )}
        <div>
          <button
            type="button"
            aria-expanded={more.value}
            onClick={() => (more.value = !more.value)}
            class="flex h-11 cursor-pointer items-center gap-1.5 text-[0.8125rem] font-semibold md:h-6"
          >
            {more.value ? <ChevronDown size={16} aria-hidden="true" /> : <ChevronRight size={16} aria-hidden="true" />}
            {t("add.more")}
            {!more.value && <span class="text-xs font-normal text-muted">{t("add.more_hint")}</span>}
          </button>
          {more.value && <Options choice={chosen} ready={ready.value} set={set} />}
        </div>
        {/* Several fields: Enter only sends a form that has a button. */}
        <button type="submit" hidden />
      </form>
      <Magnets spare={`${id}-link`} />
    </Dialog>
  );
}

/** The magnets whose files are looked for. */
function Previews() {
  return (
    <ul role="status" class="empty:hidden">
      {previews.value.map((preview) => (
        <li key={preview.link} class="mt-2 flex items-center rounded-lg border border-line pl-3">
          <div class="min-w-0 flex-1 py-1.5">
            <p class="truncate text-[0.8125rem] font-semibold">{mask.name(preview.name)}</p>
            <p class={`text-xs wrap-anywhere ${preview.failed === undefined ? "text-muted" : "text-bad"}`}>
              {preview.failed === undefined ? t("preview.asking") : t("preview.failed", { reason: preview.failed })}
            </p>
          </div>
          <button
            type="button"
            aria-label={t("preview.stop", { name: mask.name(preview.name) })}
            title={t("common.cancel")}
            onClick={() => stopPreview(preview)}
            class="flex h-11 w-11 shrink-0 cursor-pointer items-center justify-center text-muted hover:text-text"
          >
            <X size={15} aria-hidden="true" />
          </button>
        </li>
      ))}
    </ul>
  );
}

function Choose() {
  const input = useRef<HTMLInputElement>(null);
  return (
    <div
      class={`flex min-h-15 flex-wrap items-center justify-center gap-x-2.5 rounded-lg border border-dashed px-3 py-2 text-[0.8125rem] font-semibold ${dragging.value ? "border-accent bg-accent/20" : "border-line-strong bg-page"}`}
    >
      <Upload size={18} class="text-muted" aria-hidden="true" />
      {/* A phone has nothing to drop. */}
      <span class="max-md:hidden">{t("add.drop")}</span>
      <button
        type="button"
        autofocus
        onClick={() => input.current?.click()}
        class="h-11 cursor-pointer text-accent hover:underline md:h-7"
      >
        <span class="max-md:hidden">{t("add.choose")}</span>
        <span class="md:hidden">{t("add.choose_only")}</span>
      </button>
      <input
        ref={input}
        type="file"
        multiple
        hidden
        // Phones know no type for .torrent, and would grey every file out.
        accept={matchMedia("(pointer: coarse)").matches ? undefined : ".torrent"}
        onChange={(e) => {
          void addFiles(e.currentTarget.files ?? []);
          // The same one can be chosen again.
          e.currentTarget.value = "";
        }}
      />
    </div>
  );
}

/** Those that cannot be read come first. */
const wantedOf = (file: AddedFile, able: boolean, rules: readonly string[]) => {
  const out = able ? outOf(file, rules) : null;
  return file.meta?.files.reduce((sum, f, i) => sum + (out?.has(i) ? 0 : f.size), 0) ?? 0;
};

/** `able`: files can be left out. `rules`: those the category leaves out. */
function FileList({ files, able, rules }: { files: readonly AddedFile[]; able: boolean; rules: readonly string[] }) {
  const all = useSignal(false);
  const open = unfolded;
  const box = useRef<HTMLUListElement>(null);
  /** The row the focus goes to once what had it is gone. */
  const next = useRef<number | null>(null);
  useEffect(() => {
    if (next.current === null) return;
    const rows = box.current?.querySelectorAll<HTMLElement>("[data-out]");
    rows?.[Math.min(next.current, rows.length - 1)]?.focus();
    next.current = null;
  });
  if (!files.length) return null;
  const bad = files.filter((f) => f.wrong);
  const sorted = [...bad, ...files.filter((f) => !f.wrong)];
  const shown = all.value ? sorted : sorted.slice(0, Math.max(FEW, bad.length));
  return (
    <ul ref={box} class="overflow-hidden rounded-lg border border-line">
      {shown.map(({ id, file, meta, wrong, out }, i) => (
        <li key={id} class="border-t border-line first:border-t-0">
          <div class="flex items-center">
            <button
              type="button"
              disabled={!meta}
              aria-expanded={meta ? open.value === id : undefined}
              title={meta ? t("add.content") : undefined}
              onClick={() => (open.value = open.value === id ? null : id)}
              class="flex min-h-11 min-w-0 flex-1 cursor-pointer items-center gap-2.5 py-1 pl-3 text-left disabled:cursor-default"
            >
              {wrong ? (
                <FileX size={16} class="shrink-0 text-bad" aria-hidden="true" />
              ) : (
                <FileIcon size={16} class="shrink-0 text-muted" aria-hidden="true" />
              )}
              <span class="min-w-0">
                <span class="block truncate text-[0.8125rem] font-semibold">{mask.name(meta?.name ?? file.name)}</span>
                <span class={`block text-xs ${wrong ? "text-bad" : "text-muted"}`}>
                  {wrong
                    ? t(`add.${wrong}`)
                    : !meta
                      ? t("add.reading")
                      : about(files.find((f) => f.id === id), able ? rules : null)}
                </span>
              </span>
            </button>
            <button
              type="button"
              aria-label={t("add.leave_out", { name: mask.name(meta?.name ?? file.name) })}
              data-out
              onClick={() => {
                next.current = i;
                dropFile(id);
              }}
              class="flex h-11 w-11 shrink-0 cursor-pointer items-center justify-center text-muted hover:text-text"
            >
              <X size={15} aria-hidden="true" />
            </button>
          </div>
          {meta && open.value === id && (
            <div class="max-h-80 overflow-y-auto border-t border-line bg-page px-3 py-2 text-xs">
              <Content file={{ id, file, meta, out }} able={able} rules={rules} />
              <p class="pt-1 wrap-anywhere text-muted">
                {meta.private && `${t("add.private")} `}
                {meta.trackers.length ? t("add.trackers", { hosts: meta.trackers.map(mask.tracker).join(", ") }) : t("add.no_trackers")}
              </p>
            </div>
          )}
        </li>
      ))}
      {sorted.length > shown.length && (
        <li class="border-t border-line">
          <button
            type="button"
            onClick={() => {
              next.current = shown.length;
              all.value = true;
            }}
            class="h-11 w-full cursor-pointer px-3 text-left text-[0.8125rem] font-semibold text-accent hover:underline md:h-8.5"
          >
            {t("add.show_more", { n: count(sorted.length - shown.length) })}
          </button>
        </li>
      )}
    </ul>
  );
}

/** Its size and files, and how much of them is taken. */
function about(file: AddedFile | undefined, rules: readonly string[] | null): string {
  if (!file?.meta) return "";
  const { files, size } = file.meta;
  const out = rules ? outOf(file, rules).size : 0;
  const left = files.length - out;
  return out
    ? t("add.size_part", { size: bytes(wantedOf(file, true, rules ?? [])), whole: bytes(size), n: count(left), all: count(files.length) })
    : t("add.size_files", { count: files.length, n: count(files.length), size: bytes(size) });
}

/** The files of one torrent, to leave some out. */
function Content({ file, able, rules }: { file: AddedFile; able: boolean; rules: readonly string[] }) {
  const { id, meta } = file;
  if (!meta) return null;
  const items = itemsOf(meta);
  const out = able ? outOf(file, rules) : new Set<number>();
  const change = (some: readonly { index: number }[], on: boolean) => {
    const next = new Set(out);
    for (const { index } of some) next[on ? "delete" : "add"](index);
    leaveOut(id, next);
  };
  return (
    <>
      <FileChoice files={items} out={out} change={able && items.length > 1 ? change : undefined} />
      <p role="status" class="py-1 empty:hidden">
        {out.size === items.length && <span class="text-bad">{t("file.none_left")}</span>}
        {out.size > 0 && out.size < items.length && !file.out && <span class="text-muted">{t("add.by_category")} </span>}
        {out.size > 0 && out.size < items.length && meta.private && <span class="text-warn">{t("file.private")}</span>}
      </p>
    </>
  );
}

function nameOf(engine: string): string {
  if (engine === "race" || engine === "hoard") return t(`nav.${engine}`);
  const [node, there] = engine.split(":");
  return node && there ? `${mask.node(node)}: ${there}` : engine;
}

/** Said before Add is pressed. */
function Where(props: {
  place: Place | null;
  /** Of what will be downloaded, as far as it is known. */
  size: number;
  /** There are several, and it is the size of all. */
  many: boolean;
  /** The data is on the disk already. */
  there: boolean;
  volumes: readonly Volume[];
}) {
  const { place, size, volumes } = props;
  if (!place)
    return (
      <p role="status" class="rounded-lg bg-raised px-3.5 py-2.5 text-[0.8125rem]">
        {t("add.nowhere")}
      </p>
    );
  const { engines, folder, then } = place;
  const [only = ""] = engines;
  const names = engines.map(nameOf).join(", ");
  const free = folder === null || engines.some(isAway) ? null : freeAt(folder, volumes);
  const short = !props.there && free !== null && size > free;
  const words = [
    then && t("add.then", { category: mask.category(then) }),
    short
      ? t("add.short", { size: bytes(size), free: bytes(free) })
      : free !== null && t(props.many ? "add.size_free" : "add.free", { size: bytes(size), free: bytes(free) }),
  ];
  return (
    <div role="status" class="flex items-center gap-2.5 rounded-lg bg-accent/20 px-3.5 py-2.5">
      <ArrowRight size={16} class="shrink-0" aria-hidden="true" />
      <div class="min-w-0 wrap-anywhere">
        <p class="text-[0.8125rem] font-semibold">
          {folder === null
            ? t(engines.length > 1 ? "add.goes_one_of_nodes" : "add.goes_node", { engine: nameOf(only), engines: names })
            : t(engines.length > 1 ? "add.goes_one_of" : "add.goes", { engine: nameOf(only), engines: names, folder: mask.folder(folder) })}
        </p>
        <p class={`text-xs empty:hidden ${short ? "text-bad" : "text-muted"}`}>{words.filter(Boolean).join(" ")}</p>
      </div>
    </div>
  );
}

function Options(props: { choice: Choice; ready: boolean; set: (next: Partial<Choice>) => void }) {
  const { choice, set } = props;
  const id = useId();
  const engines = status.value?.engines ?? [];
  const fallback = choice.category ? undefined : engines.find((e) => e.id === choice.engine)?.default_save_path;
  return (
    <div class="mt-2 flex flex-col gap-2">
      <div class="flex flex-col gap-3">
        <div>
          <label for={`${id}-engine`} class="mb-1 block text-xs font-semibold text-muted">
            {t("add.engine")}
          </label>
          <select
            id={`${id}-engine`}
            value={choice.engine}
            onChange={(e) => set({ engine: e.currentTarget.value })}
            class={FIELD}
          >
            <option value="">{t("add.from_category")}</option>
            {engines.map((e) => (
              <option key={e.id} value={e.id}>
                {e.id === e.role ? e.id : t("add.engine_role", { engine: e.id, role: e.role })}
              </option>
            ))}
          </select>
        </div>
        <div>
          <label for={`${id}-folder`} class="mb-1 block text-xs font-semibold text-muted">
            {t("add.folder")}
          </label>
          <Folder
            id={`${id}-folder`}
            value={choice.folder}
            invalid={false}
            onInput={(folder) => set({ folder })}
            placeholder={mask.folder(fallback ?? "") || t("add.from_category")}
          />
        </div>
      </div>
      <div>
        <Switch
          label={t("add.subfolder")}
          hint={t("add.subfolder_hint")}
          on={choice.subfolder === true}
          disabled={!props.ready}
          onChange={(subfolder) => set({ subfolder })}
        />
        <Switch label={t("add.skip")} hint={t("add.skip_hint")} on={choice.skip} onChange={(skip) => set({ skip })} />
        <Switch
          label={t("add.stopped")}
          hint={t("add.stopped_hint")}
          on={choice.stopped}
          onChange={(stopped) => set({ stopped })}
        />
      </div>
    </div>
  );
}
