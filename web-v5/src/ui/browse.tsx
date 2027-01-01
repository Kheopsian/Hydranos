import { useSignal } from "@preact/signals";
import { CornerLeftUp, Folder as FolderIcon } from "lucide-preact";
import { useEffect, useRef } from "preact/hooks";
import { count } from "../format";
import { t } from "../i18n";
import { above, inside, type Listing, listFolder, startFrom } from "../state/folders";
import { mask } from "../state/private";
import { BUTTON } from "./button";

const ROW = "flex min-h-11 w-full cursor-pointer items-center gap-2.5 px-3 text-left -outline-offset-2 hover:bg-raised md:min-h-8";

/** The folders of the server, one level at a time, from the one typed. */
export function Browse({ from, onUse }: { from: string; onUse: (path: string) => void }) {
  const now = useSignal<Listing | null>(null);
  const wrong = useSignal("");
  const box = useRef<HTMLDivElement>(null);
  /** The last folder asked for is the one shown. */
  const asked = useRef(0);
  const go = async (ask: () => Promise<Listing>) => {
    const mine = ++asked.current;
    try {
      const got = await ask();
      if (mine !== asked.current) return;
      now.value = got;
      wrong.value = "";
      // What was pressed is gone from the list.
      setTimeout(() => {
        box.current?.querySelector("ul")?.scrollTo(0, 0);
        box.current?.querySelector<HTMLElement>("ul button")?.focus();
      });
    } catch (e) {
      if (mine === asked.current) wrong.value = e instanceof Error ? e.message : String(e);
    }
  };
  useEffect(() => {
    void go(() => startFrom(from));
    return () => void asked.current++;
  }, []);
  const at = now.value;
  const up = at && above(at.path);
  return (
    <div ref={box} class="mt-1.5 overflow-hidden rounded-lg border border-line bg-page text-[0.8125rem]">
      {wrong.value && (
        <p role="alert" class="px-3 py-2 text-xs text-bad wrap-anywhere">
          {t("browse.failed", { reason: wrong.value })}
        </p>
      )}
      {at ? (
        <>
          <div class="flex flex-wrap items-center justify-end gap-x-2 gap-y-1 border-b border-line py-1.5 pr-1.5 pl-3">
            <p role="status" class="min-w-0 flex-1 basis-60 font-semibold wrap-anywhere">
              {mask.folder(at.path)}
            </p>
            <button type="button" onClick={() => onUse(at.path)} class={BUTTON}>
              {t("browse.use")}
            </button>
          </div>
          <ul class="max-h-52 overflow-y-auto">
            {up && (
              <li>
                <button type="button" onClick={() => void go(() => listFolder(up))} class={`${ROW} text-muted`}>
                  <CornerLeftUp size={15} class="shrink-0" aria-hidden="true" />
                  {t("browse.up")}
                </button>
              </li>
            )}
            {[...at.dirs]
              .sort((a, b) => a.localeCompare(b, undefined, { numeric: true }))
              .map((name) => (
                <li key={name}>
                  <button type="button" onClick={() => void go(() => listFolder(inside(at.path, name)))} class={ROW}>
                    <FolderIcon size={15} class="shrink-0 text-muted" aria-hidden="true" />
                    <span class="min-w-0 wrap-anywhere">{mask.folder(name)}</span>
                  </button>
                </li>
              ))}
          </ul>
          {(at.dirs.length === 0 || at.truncated) && (
            <p class="px-3 py-2 text-xs text-muted">{at.truncated ? t("browse.cut", { n: count(at.dirs.length) }) : t("browse.none")}</p>
          )}
        </>
      ) : (
        !wrong.value && <p class="px-3 py-2 text-xs text-muted">{t("add.reading")}</p>
      )}
    </div>
  );
}
