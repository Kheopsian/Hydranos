import { useSignal } from "@preact/signals";
import { useEffect, useId, useRef } from "preact/hooks";
import { bytes, count } from "../../../format";
import { t } from "../../../i18n";
import { guess, isBelow, isChanged, type Matches, type Missing, pointAt, readMatches, seedOnlyByDefault, setSeedOnly } from "../../../state/matches";
import { mask } from "../../../state/private";
import { engineOf, type Picked, type Selection, type TorrentPicks } from "../../../state/selection";
import { complain, run } from "../../../state/tasks";
import { BUTTON } from "../../button";
import { Dialog, DialogButton } from "../../dialog";
import { Switch } from "../../switch";
import { TextInput } from "../../text-input";

const LOOK_MS = 1500;
/** Drawn at once. */
const MANY = 100;
/** The choice to type a path. No path can hold it. */
const TYPED = "\\";

const shownPath = (path: string) => {
  const cut = path.lastIndexOf("/") + 1;
  return (cut ? `${mask.folder(path.slice(0, cut - 1))}/` : "") + mask.file(path.slice(cut));
};

/** Points a stopped torrent at files that are on disk under another name. */
export function MatchDialog(props: { row: Picked; picks: TorrentPicks; selection: Selection; onClose: () => void }) {
  const { row, picks, selection, onClose } = props;
  const engine = engineOf(row) ?? "";
  const now = useSignal<Matches | null>(null);
  const chosen = useSignal<ReadonlyMap<number, string>>(new Map());
  /** Null until it is changed here. */
  const only = useSignal<boolean | null>(null);
  const trouble = useSignal("");
  const busy = useSignal(false);
  const shown = useSignal(MANY);
  const here = useRef(true);
  useEffect(() => () => void (here.current = false), []);

  const look = async () => {
    try {
      const got = await readMatches(row.hash, engine);
      if (!here.current) return;
      // What was chosen stays, for the files still missing.
      const kept = [...chosen.value].filter(([index]) => got.files.some((f) => f.index === index));
      chosen.value = new Map(now.value ? kept : guess(got.files));
      now.value = got;
    } catch (e) {
      if (here.current) trouble.value = t("match.failed", { reason: e instanceof Error ? e.message : String(e) });
    }
  };
  const waits = now.value?.can_rename === false;
  useEffect(() => void look(), []);
  // Until it is stopped, or its check is over. Each search reads the disk: never two at once.
  useEffect(() => {
    if (!waits) return;
    let timer: ReturnType<typeof setTimeout>;
    const again = () => {
      timer = setTimeout(() => void look().then(() => here.current && again()), LOOK_MS);
    };
    again();
    return () => clearTimeout(timer);
  }, [waits]);

  const files = now.value?.files ?? [];
  const seedOnly = only.value ?? (now.value !== null && seedOnlyByDefault(now.value, chosen.value));
  const wrong = files.some((f) => chosen.value.has(f.index) && !isBelow(chosen.value.get(f.index) ?? "", f));
  const n = chosen.value.size;
  const choose = (file: Missing, path: string | null) => {
    const next = new Map(chosen.value);
    if (path === null) next.delete(file.index);
    else next.set(file.index, path);
    // Turned off before this changed file was chosen: that was not about it.
    if (path !== null && isChanged(file, path) && only.value === false) only.value = null;
    chosen.value = next;
    trouble.value = "";
  };
  const go = async () => {
    busy.value = true;
    trouble.value = "";
    // Before the files are its own: from then on, a start could write over them.
    // When on, it is always sent: it may have been turned off elsewhere since the last look.
    if (seedOnly || now.value?.seed_only) {
      try {
        await setSeedOnly(row.hash, engine, seedOnly);
      } catch (e) {
        const why = t("match.seed_only_failed", { reason: e instanceof Error ? e.message : String(e) });
        if (!here.current) return complain("seed_only", why, row.name);
        busy.value = false;
        trouble.value = why;
        return;
      }
    }
    const { done, refused } = await pointAt(row.hash, engine, files, chosen.value);
    // Whether the files are the right ones is only known once they are read.
    if (done) void run("recheck", selection, picks);
    if (!refused) return here.current && onClose();
    const why = t("match.refused", { name: mask.file(refused.file.path), reason: refused.reason });
    if (!here.current) return complain("recheck", why, row.name);
    busy.value = false;
    await look();
    trouble.value = why;
  };
  return (
    <Dialog
      title={t("match.title", { name: mask.name(row.name) })}
      onClose={onClose}
      footer={
        <>
          <DialogButton tone="plain" onClick={onClose}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="main" disabled={!n || wrong || waits} busy={busy.value} onClick={() => void go()}>
            {t("match.go", { count: n, n: count(n) })}
          </DialogButton>
        </>
      }
    >
      <div class="flex flex-col gap-3 text-[0.8125rem]">
        <p role="status" class="text-muted empty:hidden">
          {now.value
            ? files.length
              ? t("match.about")
              : t("match.none")
            : !trouble.value && t("match.reading")}
        </p>
        {waits && files.length > 0 && (
          <div class="flex items-center gap-3 rounded-lg bg-raised px-3.5 py-2.5">
            <p class="min-w-0 flex-1">{t("match.stop_first")}</p>
            <button type="button" onClick={() => void run("stop", selection, picks)} class={BUTTON}>
              {t("action.stop")}
            </button>
          </div>
        )}
        {files.length > 0 && (
          <ul class="divide-y divide-line rounded-lg border border-line">
            {files.slice(0, shown.value).map((file) => (
              <Line key={file.index} file={file} path={chosen.value.get(file.index)} choose={(path) => choose(file, path)} />
            ))}
          </ul>
        )}
        {files.length > shown.value && (
          <button type="button" onClick={() => (shown.value += MANY)} class={BUTTON}>
            {t("panel.show_more", { n: count(Math.min(MANY, files.length - shown.value)) })}
          </button>
        )}
        {now.value?.truncated && <p class="text-muted">{t("match.cut")}</p>}
        {files.length > 0 && (
          <>
            <p class="text-muted">{t("match.careful")}</p>
            <div>
              <Switch
                label={t("limit.seed_only")}
                hint={t("match.seed_only_hint")}
                on={seedOnly}
                disabled={busy.value}
                onChange={(on) => (only.value = on)}
              />
            </div>
          </>
        )}
        <p role="alert" class="wrap-anywhere text-bad empty:hidden">
          {mask.text(trouble.value)}
        </p>
      </div>
    </Dialog>
  );
}

function Line({ file, path, choose }: { file: Missing; path: string | undefined; choose: (path: string | null) => void }) {
  const id = useId();
  const typing = useSignal(false);
  const name = mask.file(file.path);
  const edited = !typing.value && isChanged(file, path);
  const bad = path !== undefined && path !== "" && !isBelow(path, file);
  return (
    <li class="flex flex-col gap-1.5 px-3 py-2.5">
      <label for={id} class="flex gap-3">
        <span class="min-w-0 flex-1 font-semibold wrap-anywhere">{name}</span>
        <span class="shrink-0 text-muted tabular-nums">{bytes(file.size)}</span>
      </label>
      <select
        id={id}
        value={typing.value ? TYPED : (path ?? "")}
        onChange={(e) => {
          const { value } = e.currentTarget;
          typing.value = value === TYPED;
          // Nothing is asked of the daemon until something is typed.
          choose(typing.value ? (path ?? "") : value || null);
        }}
        aria-describedby={edited ? `${id}-changed` : undefined}
        class="h-11 w-full min-w-0 rounded-md border border-line-strong bg-page px-2 text-base md:h-9 md:text-[0.8125rem]"
      >
        <option value="">{t(file.found.length ? "match.leave" : file.changed.length ? "match.only_changed" : "match.nothing")}</option>
        {file.found.map((one) => (
          <option key={one} value={one}>
            {shownPath(one)}
          </option>
        ))}
        {file.changed.length > 0 && (
          <optgroup label={t("match.changed")}>
            {file.changed.map((one) => (
              <option key={one.path} value={one.path}>
                {`${shownPath(one.path)} (${bytes(one.size)})`}
              </option>
            ))}
          </optgroup>
        )}
        <option value={TYPED}>{t("match.other")}</option>
      </select>
      {edited && (
        <p id={`${id}-changed`} class="text-xs text-muted">
          {t("match.changed_hint")}
        </p>
      )}
      {typing.value && (
        <>
          <TextInput
            value={path ?? ""}
            name={t("match.path", { name })}
            describedby={`${id}-hint`}
            invalid={bad}
            onInput={choose}
          />
          <p id={`${id}-hint`} class={`text-xs ${bad ? "text-bad" : "text-muted"}`}>
            {t(file.folder === null ? "match.path_hint_lone" : "match.path_hint")}
          </p>
        </>
      )}
    </li>
  );
}
