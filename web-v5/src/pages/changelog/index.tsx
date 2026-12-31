import { useSignal } from "@preact/signals";
import { Search } from "lucide-preact";
import { useEffect, useRef } from "preact/hooks";
import { status } from "../../api/stream";
import { count, longDate } from "../../format";
import { named, t } from "../../i18n";
import { type Entry, lookFor, pieces, readChangelog, type Section, type Version, versions } from "../../state/changelog";
import { useSaving } from "../../ui/saving";
import { PICK } from "../../ui/value-fields";

const FIRST = 12;
/** What a section shows before all of it is asked for. */
const FEW = 3;

const called = (v: Version) => (v.name === "Unreleased" ? t("changes.unreleased") : v.name);
const sectionName = (name: string) => (name ? named(`changes.in_${name.toLowerCase()}`, name) : t("changes.notes"));
const changesIn = (v: Version) => v.sections.reduce((sum, s) => sum + s.entries.length, 0);

export function Changelog() {
  const running = status.value?.version ?? "";
  const { failed, reason, run } = useSaving();
  const read = () => void run(() => readChangelog(running));
  useEffect(read, [running]);
  const asked = useSignal("");
  const chosen = useSignal("");
  const every = useSignal(false);
  const box = useRef<HTMLElement>(null);
  const all = versions.value;
  if (!all)
    return failed.value ? (
      <div class="py-20 text-center text-muted">
        <p role="alert">{t("changes.unread", { reason: reason.value })}</p>
        <button type="button" onClick={read} class="cursor-pointer py-2.5 font-semibold text-accent hover:underline">
          {t("common.retry")}
        </button>
      </div>
    ) : (
      <div aria-busy="true" class="h-80 animate-pulse rounded-xl border border-line bg-surface" />
    );
  const looking = !!asked.value.trim();
  const found = lookFor(all, asked.value);
  const shown = found.find((v) => v.name === chosen.value) ?? found[0];
  const listed = every.value || looking ? found : found.filter((v, i) => i < FIRST || v === shown);
  const pick = (name: string) => {
    chosen.value = name;
    box.current?.closest("main")?.scrollTo({ top: 0 });
  };
  return (
    <div class="flex items-start gap-4 max-lg:flex-col max-lg:items-stretch">
      <nav aria-label={t("changes.versions")} class="flex flex-col gap-2 lg:sticky lg:top-0 lg:max-h-[calc(100dvh-7rem)] lg:w-62 lg:shrink-0 full:w-80">
        <label class="flex h-11 shrink-0 items-center gap-2 rounded-lg border border-line-strong bg-surface px-3 text-muted focus-within:outline-2 focus-within:outline-accent md:h-9">
          <Search size={16} aria-hidden="true" class="shrink-0" />
          <input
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
                {v.name === running ? ` (${t("changes.running")})` : ""}
              </option>
            ))}
          </select>
        )}
        <ul class="flex min-h-0 flex-col gap-0.5 overflow-y-auto max-lg:hidden">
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
                  <span class="text-xs text-muted">
                    {v.name === running ? t("changes.running") : looking ? t("changes.count", { count: changesIn(v), n: count(changesIn(v)) }) : v.date && longDate(v.date)}
                  </span>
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
              <button type="button" onClick={() => (every.value = true)} class="cursor-pointer px-3 py-2 font-semibold text-accent hover:underline">
                {t("changes.older")}
              </button>
            </li>
          )}
        </ul>
      </nav>
      <article ref={box} class="min-w-0 flex-1 rounded-xl border border-line bg-surface p-4 md:p-5">
        {shown ? <Changes key={shown.name} version={shown} whole={looking} /> : <p class="py-12 text-center text-muted">{t("changes.none")}</p>}
      </article>
    </div>
  );
}

const capital = (text: string) => text.charAt(0).toUpperCase() + text.slice(1);

/** `whole`: what is looked for, so nothing is held back. */
function Changes({ version, whole }: { version: Version; whole: boolean }) {
  const { title, date, sections } = version;
  const only = useSignal<string | null>(null);
  const one = sections.find((s) => s.name === only.value);
  const shown = one ? [one] : sections;
  const tab = (name: string | null, label: string, n?: number) => (
    <button
      key={label}
      type="button"
      aria-pressed={only.value === name}
      onClick={() => (only.value = name)}
      class="flex h-11 cursor-pointer items-center gap-1.5 rounded-lg px-3 font-semibold text-muted hover:text-text aria-pressed:bg-raised aria-pressed:text-text md:h-8"
    >
      {label}
      {n !== undefined && <span class="font-normal tabular-nums">{count(n)}</span>}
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
          {sections.map((s) => tab(s.name, sectionName(s.name), s.entries.length))}
        </div>
      )}
      <div class={one || whole ? "" : "full:columns-2 full:gap-8"}>
        {shown.map((s) => (
          // A few of each, unless there is hardly more.
          <Kind key={s.name} section={s} most={one || whole || s.entries.length <= FEW + 1 ? Infinity : FEW} onAll={() => (only.value = s.name)} />
        ))}
      </div>
    </>
  );
}

function Kind({ section, most, onAll }: { section: Section; most: number; onAll: () => void }) {
  const { name, entries } = section;
  return (
    <section class="break-inside-avoid pt-5">
      <h3 class="flex items-baseline gap-3 border-b border-line pb-1.5 font-semibold">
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

function Change({ entry: { kind, parts, sub } }: { entry: Entry }) {
  if (kind === "code") return <pre class="mt-3 overflow-x-auto rounded-lg bg-raised p-3 text-xs">{parts[0]}</pre>;
  return (
    <div class={kind === "item" ? "border-b border-line py-2.5 last:border-b-0" : "pt-3"}>
      {parts.map((part, i) => (
        <p key={i} class={`wrap-anywhere ${i ? "pt-2" : ""}`}>
          <Words text={part} />
        </p>
      ))}
      {sub.length > 0 && (
        <ul class="list-disc pt-1 pl-5">
          {sub.map((line, i) => (
            <li key={i} class="wrap-anywhere">
              <Words text={line} />
            </li>
          ))}
        </ul>
      )}
    </div>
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
          <em key={i}>{p.text}</em>
        ) : (
          p.text
        ),
      )}
    </>
  );
}
