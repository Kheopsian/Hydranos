import { useComputed, useSignal } from "@preact/signals";
import { Search } from "lucide-preact";
import { useEffect, useMemo, useRef } from "preact/hooks";
import { status } from "../../api/stream";
import { count, longDate } from "../../format";
import { named, t } from "../../i18n";
import { type Block, changesIn, type Entry, isNamed, lookFor, pieces, readChangelog, type Section, type Version, versions } from "../../state/changelog";
import { useSaving } from "../../ui/saving";
import { PICK } from "../../ui/value-fields";

const FIRST = 12;
/** What a section shows before all of it is asked for. */
const FEW = 3;

/** What a build has on top of the last version. It is that build that shows it. */
const UNRELEASED = "Unreleased";
const called = (v: Version) => (v.name === UNRELEASED ? t("changes.unreleased") : v.name);
const sectionName = (name: string) => (name ? named(`changes.in_${name.toLowerCase()}`, name) : t("changes.notes"));

export function Changelog() {
  // On its own: the status comes each second.
  const running = useComputed(() => status.value?.version ?? "").value;
  const { busy, failed, reason, run } = useSaving();
  const read = () => void (running && run(() => readChangelog(running)));
  useEffect(read, [running]);
  const again = useSignal(false);
  const search = useRef<HTMLInputElement>(null);
  const asked = useSignal("");
  const chosen = useSignal("");
  const every = useSignal(false);
  const box = useRef<HTMLElement>(null);
  const all = versions.value;
  const found = useMemo(() => lookFor(all ?? [], asked.value), [all, asked.value]);
  // The button that was pressed is gone.
  useEffect(() => void (all && again.value && search.current?.focus()), [all]);
  if (!all)
    return failed.value || again.value ? (
      <div class="py-20 text-center text-muted">
        <p role="alert">{failed.value && t("changes.unread", { reason: reason.value })}</p>
        <button
          type="button"
          aria-disabled={busy.value}
          onClick={() => {
            again.value = true;
            read();
          }}
          class="cursor-pointer py-2.5 font-semibold text-accent hover:underline"
        >
          {t("common.retry")}
        </button>
      </div>
    ) : (
      <div aria-busy="true" class="h-80 animate-pulse rounded-xl border border-line bg-surface" />
    );
  const looking = !!asked.value.trim();
  const now = all[0]?.name === UNRELEASED ? UNRELEASED : running;
  const shown = found.find((v) => isNamed(v, asked.value)) ?? found.find((v) => v.name === chosen.value) ?? found[0];
  const listed = every.value || looking ? found : found.filter((v, i) => i < FIRST || v === shown);
  const pick = (name: string) => {
    chosen.value = name;
    box.current?.closest("main")?.scrollTo({ top: 0 });
  };
  const list = useRef<HTMLUListElement>(null);
  const older = () => {
    every.value = true;
    setTimeout(() => list.current?.querySelectorAll("button")[listed.length]?.focus());
  };
  const aside = (v: Version) => {
    const n = looking ? changesIn(v.sections) : 0;
    return v.name === now ? t("changes.running") : n ? t("changes.count", { count: n, n: count(n) }) : v.date && longDate(v.date);
  };
  return (
    <div class="flex items-start gap-4 max-lg:flex-col max-lg:items-stretch">
      <nav aria-label={t("changes.versions")} class="flex flex-col gap-2 lg:sticky lg:top-0 lg:max-h-[calc(100dvh-7rem)] lg:w-62 lg:shrink-0 full:w-80">
        <label class="flex h-11 shrink-0 items-center gap-2 rounded-lg border border-line-strong bg-surface px-3 text-muted focus-within:outline-2 focus-within:outline-accent md:h-9">
          <Search size={16} aria-hidden="true" class="shrink-0" />
          <input
            ref={search}
            type="search"
            aria-label={t("changes.search")}
            placeholder={t("changes.search")}
            value={asked.value}
            onInput={(e) => (asked.value = e.currentTarget.value)}
            class="h-full min-w-0 flex-1 bg-transparent text-base text-text outline-none placeholder:text-muted md:text-[0.8125rem]"
          />
        </label>
        <p role="status" class="text-xs text-muted empty:hidden">
          {looking && t("changes.found", { count: found.length, n: count(found.length) })}
        </p>
        {shown && (
          <select aria-label={t("changes.version")} value={shown.name} onChange={(e) => pick(e.currentTarget.value)} class={`${PICK} w-full lg:hidden`}>
            {found.map((v) => (
              <option key={v.name} value={v.name}>
                {called(v)}
                {v.name === now ? ` (${t("changes.running")})` : ""}
              </option>
            ))}
          </select>
        )}
        <ul ref={list} class="flex min-h-0 flex-col gap-0.5 overflow-y-auto max-lg:hidden">
          {listed.map((v) => (
            <li key={v.name}>
              <button
                type="button"
                aria-current={v === shown || undefined}
                onClick={() => pick(v.name)}
                class="w-full cursor-pointer rounded-lg px-3 py-2 text-left -outline-offset-2 hover:bg-raised aria-[current]:bg-raised"
              >
                <span class="flex items-baseline justify-between gap-2">
                  <span class="font-semibold">{called(v)}</span>
                  <span class="text-xs text-muted">{aside(v)}</span>
                </span>
                {v.title && (
                  <span lang="en" class="line-clamp-2 text-xs text-muted">
                    {capital(v.title)}
                  </span>
                )}
              </button>
            </li>
          ))}
          {listed.length < found.length && (
            <li>
              <button type="button" onClick={older} class="cursor-pointer px-3 py-2 font-semibold text-accent hover:underline">
                {t("changes.older")}
              </button>
            </li>
          )}
        </ul>
      </nav>
      <article ref={box} class="min-w-0 flex-1 rounded-xl border border-line bg-surface p-4 md:p-5">
        {failed.value && (
          <p role="alert" class="pb-3 text-[0.8125rem] text-bad">
            {t("changes.unread", { reason: reason.value })}
          </p>
        )}
        {shown ? <Changes key={shown.name} version={shown} asked={asked.value.trim()} /> : <p class="py-12 text-center text-muted">{t("changes.none")}</p>}
      </article>
    </div>
  );
}

const capital = (text: string) => text.charAt(0).toUpperCase() + text.slice(1);

function Changes({ version, asked }: { version: Version; asked: string }) {
  const { title, date, sections } = version;
  // Nothing of what is looked for is held back.
  const whole = !!asked;
  const only = useSignal<string | null>(null);
  useEffect(() => void (only.value = null), [asked]);
  const box = useRef<HTMLDivElement>(null);
  const open = (name: string) => {
    only.value = name;
    // Its button is gone, and so is what stood above it.
    setTimeout(() => box.current?.querySelector("h3")?.focus());
  };
  const one = sections.find((s) => s.name === only.value);
  const shown = one ? [one] : sections;
  const tab = (name: string | null, label: string, n?: number) => (
    <button
      key={label}
      type="button"
      aria-pressed={(one?.name ?? null) === name}
      onClick={() => (only.value = name)}
      class="flex h-11 cursor-pointer items-center gap-1.5 rounded-lg px-3 font-semibold text-muted hover:text-text aria-pressed:bg-raised aria-pressed:text-text md:h-8"
    >
      {label}
      {!!n && <span class="font-normal tabular-nums">{count(n)}</span>}
    </button>
  );
  return (
    <>
      <h2 class="text-lg font-semibold">{called(version)}</h2>
      {date && <p class="text-[0.8125rem] text-muted">{longDate(date)}</p>}
      {title && (
        <p lang="en" class="max-w-[80ch] text-muted">
          {capital(title)}
        </p>
      )}
      {sections.length > 1 && (
        <div role="group" aria-label={t("changes.kinds")} class="-mx-1 flex flex-wrap gap-1 pt-3 text-[0.8125rem]">
          {tab(null, t(whole ? "changes.everything" : "changes.summary"))}
          {sections.map((s) => tab(s.name, sectionName(s.name), changesIn([s])))}
        </div>
      )}
      <div ref={box} class={one || whole ? "" : "full:columns-2 full:gap-8"}>
        {shown.map((s) => (
          // A few of each, unless there is hardly more.
          <Kind key={s.name} section={s} most={one || whole || sections.length === 1 || s.entries.length <= FEW + 1 ? Infinity : FEW} onAll={() => open(s.name)} />
        ))}
      </div>
    </>
  );
}

function Kind({ section, most, onAll }: { section: Section; most: number; onAll: () => void }) {
  const { name, entries } = section;
  return (
    <section class="break-inside-avoid pt-5">
      <h3 tabIndex={-1} class="scroll-mt-4 outline-none flex items-baseline gap-3 border-b border-line pb-1.5 font-semibold">
        {sectionName(name)}
        {entries.length > most && (
          <button type="button" onClick={onAll} class="ml-auto cursor-pointer py-1 text-[0.8125rem] text-accent hover:underline">
            {t("changes.all", { n: count(entries.length) })}
          </button>
        )}
      </h3>
      <div lang="en" class="max-w-[90ch] text-[0.8125rem] leading-relaxed">
        {entries.slice(0, most).map((entry, i) => (
          <Change key={i} entry={entry} />
        ))}
      </div>
    </section>
  );
}

function Change({ entry: { item, blocks } }: { entry: Entry }) {
  return (
    <div class={`flex flex-col gap-2 wrap-anywhere ${item ? "border-b border-line py-2.5 last:border-b-0" : "pt-3"}`}>
      {blocks.map((block, i) => (
        <Part key={i} block={block} />
      ))}
    </div>
  );
}

function Part({ block }: { block: Block }) {
  if (block.as === "code") return <pre class="overflow-x-auto rounded-lg bg-raised p-3 text-xs">{block.text}</pre>;
  if (block.as === "list")
    return (
      <ul class="-mt-1 list-disc pl-5">
        {block.lines.map((line, i) => (
          <li key={i}>
            <Words text={line} />
          </li>
        ))}
      </ul>
    );
  const Tag = block.as === "quote" ? "blockquote" : "p";
  return (
    <Tag class={block.as === "quote" ? "border-l-2 border-line-strong pl-3 text-muted" : ""}>
      <Words text={block.text} />
    </Tag>
  );
}

function Words({ text }: { text: string }) {
  return (
    <>
      {pieces(text).map((p, i) =>
        p.as === "link" ? (
          <a key={i} href={p.href} target="_blank" rel="noreferrer" class="text-accent hover:underline">
            {p.text}
          </a>
        ) : p.as === "code" ? (
          <code key={i} class="rounded bg-raised px-1 py-0.5 text-xs">
            {p.text}
          </code>
        ) : p.as === "strong" ? (
          // Other marks can stand inside.
          <strong key={i} class="font-semibold">
            <Words text={p.text} />
          </strong>
        ) : p.as === "em" ? (
          <em key={i}>
            <Words text={p.text} />
          </em>
        ) : (
          p.text
        ),
      )}
    </>
  );
}
