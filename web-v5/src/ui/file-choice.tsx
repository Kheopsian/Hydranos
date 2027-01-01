import { useSignal } from "@preact/signals";
import { ChevronDown, ChevronRight } from "lucide-preact";
import type { ComponentChildren } from "preact";
import { useId } from "preact/hooks";
import { bytes, count } from "../format";
import { t } from "../i18n";
import { allIn, type Folder, foldersOf, found, type Item, sizeOf } from "../state/choice";
import { mask } from "../state/private";
import { TextInput } from "./text-input";

/** Lines drawn before more are asked for: a torrent can hold thousands of files. */
const MANY = 100;
/** With more files, the folders are closed at first. */
const OPEN = 30;
/** From this many on, there is a field to find some. */
const FIND = 8;

const LINK = "h-11 shrink-0 cursor-pointer font-semibold text-accent hover:underline disabled:cursor-default disabled:text-muted disabled:no-underline md:h-8";
const BOX = "size-4 shrink-0 accent-accent disabled:opacity-50";

interface Line<T extends Item> {
  deep: number;
  folder?: Folder<T>;
  file?: T;
}

/** The files of a torrent by folder, and which of them are downloaded. */
export function FileChoice<T extends Item>(props: {
  files: readonly T[];
  /** Those left out. */
  out: ReadonlySet<number>;
  /** Absent when all of them are downloaded, whatever one wants. */
  change?: (files: readonly T[], on: boolean) => void;
  /** Here already: there is nothing to choose. */
  fixed?: (file: T) => boolean;
  /** Under its name. Its size when absent. */
  about?: (file: T) => ComponentChildren;
  /** Lines drawn at once, when there is little room. */
  first?: number;
  /** What else can be done with it. */
  actions?: (file: T) => ComponentChildren;
}) {
  const { files, out, change } = props;
  const text = useSignal("");
  const more = useSignal(0);
  /** Opened or closed by hand. */
  const turned = useSignal<ReadonlyMap<string, boolean>>(new Map());
  const id = useId();
  const seen = found(text.value, files);
  const free = (some: readonly T[]) => (props.fixed ? some.filter((f) => !props.fixed?.(f)) : some);
  const isOpen = (path: string) => turned.value.get(path) ?? (!!text.value.trim() || files.length <= OPEN);
  const lines: Line<T>[] = [];
  const lay = (folder: Folder<T>, deep: number) => {
    for (const one of folder.folders) {
      lines.push({ deep, folder: one });
      if (isOpen(one.path)) lay(one, deep + 1);
    }
    for (const file of folder.files) lines.push({ deep, file });
  };
  lay(foldersOf(seen), 0);
  const shown = (props.first ?? MANY) + more.value;
  const choice = free(seen);
  const on = choice.filter((f) => !out.has(f.index)).length;
  const indent = (deep: number) => ({ paddingLeft: `${Math.min(deep, 6) * 1.25}rem` });
  return (
    <div>
      {files.length >= FIND && (
        <TextInput
          type="search"
          value={text.value}
          onInput={(typed) => {
            text.value = typed;
            turned.value = new Map();
            more.value = 0;
          }}
          name={t("file.find")}
          placeholder={t("file.find")}
        />
      )}
      {change && files.length > 1 && choice.length > 0 && (
        <div class="flex flex-wrap items-center gap-x-4">
          <button type="button" disabled={on === choice.length} onClick={() => change(choice, true)} class={LINK}>
            {t(text.value.trim() ? "file.check_found" : "file.check_all")}
          </button>
          <button type="button" disabled={!on} onClick={() => change(choice, false)} class={LINK}>
            {t(text.value.trim() ? "file.uncheck_found" : "file.uncheck_all")}
          </button>
        </div>
      )}
      <ul>
        {lines.slice(0, shown).map(({ deep, folder, file }) => {
          if (folder) {
            const inside = allIn(folder);
            const mine = free(inside);
            const taken = mine.filter((f) => !out.has(f.index)).length;
            const open = isOpen(folder.path);
            const name = mask.file(folder.name);
            return (
              <li key={`/${folder.path}`} style={indent(deep)} class="flex items-center gap-2">
                {change && (
                  <input
                    type="checkbox"
                    aria-label={t("file.take_folder", { name })}
                    disabled={!mine.length}
                    checked={!mine.length || taken === mine.length}
                    indeterminate={taken > 0 && taken < mine.length}
                    onChange={() => change(mine, taken < mine.length)}
                    class={BOX}
                  />
                )}
                <button
                  type="button"
                  aria-expanded={open}
                  onClick={() => (turned.value = new Map(turned.value).set(folder.path, !open))}
                  class="flex min-h-11 min-w-0 flex-1 cursor-pointer items-center gap-1.5 text-left md:min-h-8"
                >
                  {open ? <ChevronDown size={14} class="shrink-0" aria-hidden="true" /> : <ChevronRight size={14} class="shrink-0" aria-hidden="true" />}
                  <span class="min-w-0 flex-1 font-semibold wrap-anywhere">{name}</span>
                  <span class="shrink-0 text-xs text-muted tabular-nums">
                    {t("add.size_files", { count: inside.length, n: count(inside.length), size: bytes(sizeOf(inside)) })}
                  </span>
                </button>
              </li>
            );
          }
          if (!file) return null;
          const name = mask.file(file.path.slice(file.path.lastIndexOf("/") + 1));
          const left = out.has(file.index);
          return (
            <li key={file.index} style={indent(deep)} class="flex min-h-11 items-center gap-2 md:min-h-8">
              {change && (
                <input
                  type="checkbox"
                  id={`${id}-${file.index}`}
                  disabled={props.fixed?.(file)}
                  checked={!left || props.fixed?.(file)}
                  onChange={(e) => change([file], e.currentTarget.checked)}
                  class={BOX}
                />
              )}
              <label for={change && `${id}-${file.index}`} class={`min-w-0 flex-1 py-1 ${left ? "text-muted" : ""} ${change ? "cursor-pointer" : ""}`}>
                <span class="block wrap-anywhere">{name}</span>
                {props.about && <span class="block text-xs text-muted tabular-nums">{props.about(file)}</span>}
              </label>
              {!props.about && <span class="shrink-0 text-xs text-muted tabular-nums">{bytes(file.size)}</span>}
              {props.actions?.(file)}
            </li>
          );
        })}
      </ul>
      {!seen.length && <p class="py-1.5 text-muted">{t("file.none_found")}</p>}
      {lines.length > shown && (
        <button type="button" onClick={() => (more.value += MANY)} class={LINK}>
          {t("panel.show_more", { n: count(Math.min(MANY, lines.length - shown)) })}
        </button>
      )}
    </div>
  );
}
