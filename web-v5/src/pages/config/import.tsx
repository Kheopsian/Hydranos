import { CircleAlert, CircleCheck } from "lucide-preact";
import { useSignal } from "@preact/signals";
import type { ComponentProps } from "preact";
import { useEffect, useId, useRef } from "preact/hooks";
import { bytes, count } from "../../format";
import { type Key, t } from "../../i18n";
import { every } from "../../state/drain";
import { type Client, EMPTY, type Import as Job, last, type Paths, type Preview, preview, readImport, retry, type Source, start, unseen, upload } from "../../state/import";
import { mask } from "../../state/private";
import { BUTTON } from "../../ui/button";
import { DialogButton } from "../../ui/dialog";
import { useSaving } from "../../ui/saving";
import { Switch } from "../../ui/switch";
import { TextInput } from "../../ui/text-input";
import { Block } from "./list";
import { Setting } from "./section";

const EVERY_MS = 2000;

export function Import() {
  const unread = useSignal(false);
  useEffect(
    () =>
      every(async () => {
        try {
          await readImport();
          unread.value = false;
        } catch {
          unread.value = true;
        }
      }, EVERY_MS),
    [],
  );
  const job = last.value;
  return (
    <div id="config-import" class="flex flex-col gap-4">
      {unread.value && (
        <p role="alert" class="text-bad">
          {t("imp.unread")}
        </p>
      )}
      {job && <Last key={job.job_id} job={job} />}
      {/* Another cannot start before this one ends. */}
      {!job?.running && <From />}
    </div>
  );
}

const Text = ({ name, hint, ...input }: { name: string; hint?: string } & Omit<ComponentProps<typeof TextInput>, "id" | "name" | "describedby" | "class">) => {
  const id = useId();
  return (
    <Setting name={name} hint={hint} labels={id}>
      <TextInput {...input} id={id} describedby={hint && `${id}-hint`} class="w-full md:w-80" />
    </Setting>
  );
};

/** The library of another client, and what taking it over would do. */
function From() {
  const from = useSignal<Source>(EMPTY);
  const zip = useSignal<File | null>(null);
  const input = useRef<HTMLInputElement>(null);
  /** As it was read: what is typed since is not what would be imported. */
  const found = useSignal<{ source: Source; preview: Preview } | null>(null);
  const { busy, failed, reason, run } = useSaving();
  const now = from.value;
  const set = (change: Partial<Source>) => {
    // A password manager fills two fields before this is drawn again.
    from.value = { ...from.value, ...change };
    found.value = null;
    failed.value = false;
  };
  const ready = now.client === "qbit" ? now.url.trim() : now.dir.trim() || zip.value;
  const look = () =>
    void run(async () => {
      if (!ready) throw new Error(t(now.client === "qbit" ? "imp.give_url" : "imp.give_dir"));
      let source = now;
      if (now.client === "transmission" && zip.value) {
        source = { ...now, dir: await upload(zip.value) };
        zip.value = null;
        from.value = source;
      }
      found.value = { source, preview: await preview(source, {}) };
    });
  return (
    <>
      <Block title={t("imp.title")} about={t("imp.about")}>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            look();
          }}
        >
          <fieldset class="flex flex-wrap gap-x-6 border-t border-line">
            <legend class="sr-only">{t("imp.client")}</legend>
            {(["qbit", "transmission"] satisfies Client[]).map((c) => (
              <label key={c} class="flex h-11 cursor-pointer items-center gap-2.5 font-semibold">
                <input type="radio" name="import-client" checked={now.client === c} onChange={() => set({ client: c })} class="size-4 accent-accent" />
                {c === "qbit" ? "qBittorrent" : "Transmission"}
              </label>
            ))}
          </fieldset>
          {now.client === "qbit" ? (
            <>
              <Text name={t("imp.url")} hint={t("imp.url_hint")} placeholder="http://qbittorrent:8080" value={now.url} onInput={(url) => set({ url })} />
              <Text name={t("imp.user")} value={now.username} onInput={(username) => set({ username })} />
              <Text name={t("sign_in.password")} hint={t("imp.password_hint")} type="password" value={now.password} onInput={(password) => set({ password })} />
              <div class="border-t border-line">
                <Switch label={t("imp.insecure")} hint={t("imp.insecure_hint")} on={now.insecure} onChange={(insecure) => set({ insecure })} />
              </div>
            </>
          ) : (
            <>
              <Text
                name={t("imp.dir")}
                hint={t("imp.dir_hint")}
                placeholder="/config/transmission"
                value={now.dir}
                onInput={(dir) => {
                  zip.value = null;
                  set({ dir });
                }}
              />
              <Setting group name={t("imp.zip")} hint={zip.value ? mask.file(zip.value.name) : t("imp.zip_hint")}>
                <button type="button" onClick={() => input.current?.click()} class={BUTTON}>
                  {t("imp.zip_choose")}
                </button>
                <input
                  ref={input}
                  type="file"
                  hidden
                  accept=".zip"
                  onChange={(e) => {
                    zip.value = e.currentTarget.files?.[0] ?? null;
                    e.currentTarget.value = "";
                    set({ dir: "" });
                  }}
                />
              </Setting>
              <div class="border-t border-line">
                <Switch label={t("imp.dirs")} hint={t("imp.dirs_hint")} on={now.categories_from_dirs} onChange={(categories_from_dirs) => set({ categories_from_dirs })} />
              </div>
              <div class="border-t border-line">
                <Switch label={t("imp.labels")} hint={t("imp.labels_hint")} on={now.import_labels} onChange={(import_labels) => set({ import_labels })} />
              </div>
            </>
          )}
          <div class="flex flex-wrap items-center gap-x-4 gap-y-2 border-t border-line pt-3">
            <button type="submit" aria-disabled={busy.value} class={BUTTON}>
              {t(busy.value ? "imp.looking" : "imp.look")}
            </button>
            <p class="min-w-0 flex-1 basis-60 text-xs text-muted">{t("imp.look_hint")}</p>
          </div>
          <p role="alert" class="pt-2 text-bad wrap-anywhere empty:hidden">
            {failed.value ? mask.text(reason.value) : ""}
          </p>
        </form>
      </Block>
      {found.value && <Found key={found.value.preview} source={found.value.source} first={found.value.preview} />}
    </>
  );
}

const LEFT: Readonly<Record<string, Key>> = { force_start: "imp.left_force", super_seeding: "imp.left_super", auto_tmm: "imp.left_auto", queue_position: "imp.left_queue" };

function Found({ source, first }: { source: Source; first: Preview }) {
  const box = useRef<HTMLDivElement>(null);
  const now = useSignal(first);
  const paths = useSignal<Paths>(Object.fromEntries(first.path_prefixes.map((p) => [p, p])));
  /** What the look at the folders found, until one is changed. */
  const missing = useSignal<ReadonlySet<string> | null>(null);
  /** One was changed since the data was looked for. */
  const changed = useSignal(false);
  const stopped = useSignal(true);
  const looks = useSaving();
  const starts = useSaving();
  useEffect(() => box.current?.focus(), []);
  const p = now.value;
  const check = () =>
    void looks.run(async () => {
      const asked = paths.value;
      const [gone, seen] = await Promise.all([unseen(asked), preview(source, asked)]);
      if (paths.value !== asked) return;
      missing.value = gone;
      changed.value = false;
      now.value = seen;
    });
  const none = !changed.value && p.data_checked > 0 && p.data_found + p.data_elsewhere + p.data_incomplete === 0;
  const left = p.not_carried.flatMap(({ what, count: n }) => (LEFT[what] ? [`${t(LEFT[what])} (${count(n)})`] : []));
  const facts: readonly (string | false)[] = [
    t("imp.categories", { count: p.categories.length, names: p.categories.map((c) => mask.category(c.name)).join(", ") }),
    p.carried_uploaded_bytes > 0 && t("imp.carried", { size: bytes(p.carried_uploaded_bytes) }),
    p.limits_carried > 0 && t("imp.limits", { count: p.limits_carried, n: count(p.limits_carried) }),
    p.order_carried > 0 && t("imp.order", { count: p.order_carried, n: count(p.order_carried) }),
  ];
  const warnings: readonly (string | false)[] = [
    left.length > 0 && t("imp.left", { list: left.join(", ") }),
    p.likely_isolated > 0 && t("imp.isolated", { count: p.likely_isolated, n: count(p.likely_isolated) }),
    p.problems.length > 0 && t("imp.unreadable", { count: p.problems.length, n: count(p.problems.length) }),
    p.without_resume > 0 && t("imp.no_folder", { count: p.without_resume, n: count(p.without_resume) }),
  ];
  return (
    <div ref={box} tabIndex={-1} class="flex flex-col gap-4 outline-none">
      <Block title={t("imp.found", { count: p.total, n: count(p.total) })} about={t("imp.split", { complete: count(p.completed), partial: count(p.incomplete), stopped: count(p.stopped) })}>
        <ul class="flex flex-col gap-1.5 border-t border-line pt-2.5">
          {facts.map((line) => line && <li key={line}>{line}</li>)}
          {warnings.map(
            (line) =>
              line && (
                <li key={line} class="text-warn">
                  {line}
                </li>
              ),
          )}
        </ul>
      </Block>
      <Block
        title={t("imp.paths")}
        about={t("imp.paths_about")}
        actions={
          <button type="button" aria-disabled={looks.busy.value} onClick={check} class={BUTTON}>
            {t(looks.busy.value ? "imp.looking" : "imp.check")}
          </button>
        }
      >
        <PathList
          paths={paths.value}
          missing={missing.value}
          onChange={(next) => {
            paths.value = next;
            missing.value = null;
            changed.value = true;
          }}
        />
        <p role="status" class={`border-t border-line pt-2.5 empty:hidden ${none ? "text-bad" : "text-muted"}`}>
          {changed.value ? t("imp.data_changed") : none ? t("imp.data_none", { n: count(p.data_checked) }) : p.data_checked > 0 ? t("imp.data", { found: count(p.data_found), n: count(p.data_checked) }) : ""}
        </p>
        {!changed.value && p.data_elsewhere > 0 && <p class="pt-1 text-warn">{t("imp.data_elsewhere", { count: p.data_elsewhere, n: count(p.data_elsewhere) })}</p>}
        {!changed.value && p.data_incomplete > 0 && <p class="pt-1 text-warn">{t("imp.data_incomplete", { count: p.data_incomplete, n: count(p.data_incomplete) })}</p>}
        <p role="alert" class="pt-1 text-bad wrap-anywhere empty:hidden">
          {looks.failed.value ? t("ip.failed", { reason: looks.reason.value }) : ""}
        </p>
      </Block>
      <Block title={t("imp.go_title")} about={t("imp.go_about")}>
        <div class="border-t border-line">
          <Switch label={t("imp.stopped")} hint={t("imp.stopped_hint")} on={stopped.value} onChange={(on) => (stopped.value = on)} />
        </div>
        <div class="flex flex-wrap items-center gap-x-4 gap-y-2 border-t border-line pt-3">
          <DialogButton tone="main" disabled={p.total === 0} busy={starts.busy.value} onClick={() => void starts.run(() => start(source, paths.value, stopped.value))}>
            {t(starts.busy.value ? "ip.busy_short" : "imp.go", { count: p.total, n: count(p.total) })}
          </DialogButton>
          <p role="alert" class="min-w-0 flex-1 basis-60 text-bad wrap-anywhere">
            {starts.failed.value ? t("imp.not_started", { reason: starts.reason.value }) : none ? t("imp.data_none_go") : ""}
          </p>
        </div>
      </Block>
    </div>
  );
}

/** The folders of the old client, and the same ones as Hydranos sees them. */
function PathList({ paths, missing, onChange }: { paths: Paths; missing: ReadonlySet<string> | null; onChange: (paths: Paths) => void }) {
  const id = useId();
  return (
    <ul>
      {Object.entries(paths).map(([from, to], i) => {
        const gone = missing?.has(from);
        return (
          <li key={from} class="grid items-center gap-x-3 gap-y-1 border-t border-line py-2 md:grid-cols-[minmax(0,1fr)_minmax(0,1fr)_1.25rem]">
            <span class="wrap-anywhere">{mask.folder(from)}</span>
            <TextInput name={t("imp.here", { path: mask.folder(from) })} value={to} invalid={gone} describedby={gone ? `${id}-${i}` : undefined} onInput={(v) => onChange({ ...paths, [from]: v })} />
            {missing && !gone && <CircleCheck size={16} class="text-good max-md:hidden" aria-label={t("imp.seen")} />}
            {gone && (
              <p id={`${id}-${i}`} class="text-xs text-bad md:col-start-2 md:row-start-2">
                {t("imp.unseen")}
              </p>
            )}
          </li>
        );
      })}
    </ul>
  );
}

const TITLE: Readonly<Record<Job["phase"], Key>> = {
  connect: "imp.connect",
  categories: "imp.making",
  torrents: "imp.running",
  done: "imp.done",
  paused: "imp.paused",
  error: "imp.error",
};

function Last({ job }: { job: Job }) {
  const { busy, failed, reason, run } = useSaving();
  const paths = useSignal<Paths>({});
  // Known only once it ended, and not while another try is asked for: what was typed stays.
  const known = job.retry_paths.map((p) => p.from).join("\n");
  useEffect(() => void (paths.value = { ...Object.fromEntries(job.retry_paths.map((p) => [p.from, p.to])), ...paths.value }), [known]);
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    // The button that started it is gone.
    if (job.running && document.activeElement === document.body) box.current?.focus();
  }, []);
  const share = job.total ? job.done / job.total : 0;
  const again = job.failed + job.not_attempted;
  const facts: readonly (string | false)[] = [
    t("imp.n_complete", { count: job.seeded, n: count(job.seeded) }),
    job.downloading > 0 && t("imp.n_check", { count: job.downloading, n: count(job.downloading) }),
    job.stopped > 0 && t("imp.n_stopped", { count: job.stopped, n: count(job.stopped) }),
    job.skipped > 0 && t("imp.n_skipped", { count: job.skipped, n: count(job.skipped) }),
    job.isolated > 0 && t("imp.n_isolated", { count: job.isolated, n: count(job.isolated) }),
    job.failed > 0 && t("imp.n_failed", { count: job.failed, n: count(job.failed) }),
  ];
  const says = t("jobs.done_of", { done: count(job.done), total: count(job.total) });
  const title = t(TITLE[job.phase] ?? "imp.running");
  return (
    <div ref={box} tabIndex={-1} class="outline-none">
      <Block title={title} about={job.total ? says : t("imp.reading")}>
        <p role="status" class="sr-only">
          {title}
        </p>
        {job.running && (
          <div
            role="progressbar"
            aria-label={t("imp.running")}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={Math.floor(share * 100)}
            aria-valuetext={says}
            class="h-1.5 overflow-hidden rounded-full bg-raised"
          >
            <div class="h-full bg-accent" style={{ width: `${share * 100}%` }} />
          </div>
        )}
        {job.error && (
          <p role="alert" class="flex items-start gap-2 border-t border-line pt-2.5 text-bad">
            <CircleAlert size={16} class="mt-0.5 shrink-0" aria-hidden="true" />
            <span class="min-w-0 wrap-anywhere">{mask.text(job.error)}</span>
          </p>
        )}
        {job.stalled_at && <p class="pt-1 text-muted wrap-anywhere">{t(job.last_ok ? "imp.stalled_after" : "imp.stalled", { name: mask.name(job.stalled_at), last: mask.name(job.last_ok) })}</p>}
        <p class="pt-2.5">{facts.filter(Boolean).join(" · ")}</p>
        {!job.running && job.stopped > 0 && <p class="pt-1 text-muted">{t("imp.stopped_note")}</p>}
        <Names title={t("imp.isolated_list")} all={job.isolated} lines={job.isolations.map((i) => [mask.name(i.name), mask.folder(i.save_path)])} />
        <Names title={t("imp.failed_list")} all={job.failed} lines={job.failures.map((f) => [mask.name(f.name), mask.text(f.error)])} />
        {!job.running && (job.retryable || busy.value) && again > 0 && (
          <div class="mt-3">
            {Object.keys(paths.value).length > 0 && (
              <>
                <p class="pb-2 text-xs text-muted">{t("imp.retry_paths")}</p>
                <PathList paths={paths.value} missing={null} onChange={(next) => (paths.value = next)} />
              </>
            )}
            <div class="flex flex-wrap items-center gap-x-4 gap-y-2 border-t border-line pt-3">
              <button type="button" aria-disabled={busy.value} onClick={() => void run(() => retry(paths.value))} class={BUTTON}>
                {t(busy.value ? "ip.busy_short" : "imp.retry", { count: again, n: count(again) })}
              </button>
              <p role="alert" class="min-w-0 flex-1 basis-60 text-bad wrap-anywhere">
                {failed.value ? t("imp.not_started", { reason: reason.value }) : ""}
              </p>
            </div>
          </div>
        )}
      </Block>
    </div>
  );
}

function Names({ title, all, lines }: { title: string; all: number; lines: readonly (readonly [name: string, what: string])[] }) {
  if (!lines.length) return null;
  return (
    <details open={lines.length <= 5} class="mt-2.5 border-t border-line pt-2.5">
      <summary class="cursor-pointer font-semibold">{title}</summary>
      <ul tabIndex={0} aria-label={title} class="mt-1.5 max-h-64 overflow-auto">
        {lines.map(([name, what], i) => (
          <li key={i} class="border-t border-line py-1.5 first:border-t-0">
            <p class="wrap-anywhere">{name}</p>
            <p class="text-xs text-muted wrap-anywhere">{what}</p>
          </li>
        ))}
        {all > lines.length && <li class="py-1.5 text-muted">{t("imp.more", { count: all - lines.length, n: count(all - lines.length) })}</li>}
      </ul>
    </details>
  );
}
