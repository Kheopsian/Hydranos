import { useSignal } from "@preact/signals";
import { Search } from "lucide-preact";
import { useEffect, useMemo, useRef } from "preact/hooks";
import { status } from "../../api/stream";
import { clock, count, moment } from "../../format";
import { language, named, t } from "../../i18n";
import { followLog, issueLink, LEVELS, type Level, log, logFailed, type LogFilter, type LogLine, logText, PERIODS, shortModule } from "../../state/logs";
import { BUTTON } from "../../ui/button";
import { copy } from "../../ui/copy";
import { Toggle } from "../../ui/switch";
import { PICK } from "../../ui/value-fields";
import { isPrivate } from "../../state/private";

const FIRST = 200;
const TYPING_MS = 300;
const SAID_MS = 5000;
const NONE: LogFilter = { level: "", module: "", since: "", text: "" };
const LEVEL_KEY = { "": "logs.any_level", INFO: "logs.info_up", WARN: "logs.warn_up", ERROR: "logs.errors" } as const;
const PERIOD_KEY = { "": "logs.any_time", "5m": "logs.last_5m", "1h": "logs.last_1h", "24h": "logs.last_24h" } as const;

export function Logs() {
  const filter = useSignal(NONE);
  const live = useSignal(true);
  const typed = useSignal("");
  const most = useSignal(FIRST);
  const copied = useSignal<boolean | null>(null);
  const tries = useSignal(0);
  const level = useRef<HTMLSelectElement>(null);
  const f = filter.value;
  const put = (part: Partial<LogFilter>) => {
    filter.value = { ...filter.value, ...part };
    most.value = FIRST;
    copied.value = null;
  };
  useEffect(() => followLog(f, live.value), [f, live.value, tries.value]);
  useEffect(
    () => () => {
      log.value = logFailed.value = null;
    },
    [],
  );
  useEffect(() => {
    if (copied.value === null) return;
    const gone = setTimeout(() => (copied.value = null), SAID_MS);
    return () => clearTimeout(gone);
  }, [copied.value]);
  useEffect(() => {
    if (typed.value === f.text) return;
    const later = setTimeout(() => put({ text: typed.value }), TYPING_MS);
    return () => clearTimeout(later);
  }, [typed.value]);

  const lines = log.value?.lines;
  const today = new Date().toDateString();
  const shown = lines?.slice(-most.value).reverse() ?? [];
  const errors = f.level === "ERROR" ? [] : (lines?.filter((l) => l.level === "ERROR") ?? []);
  const last = errors.at(-1);
  const asked = JSON.stringify({ ...f, text: typed.value }) !== JSON.stringify(NONE);
  const save = () => {
    const link = document.createElement("a");
    link.href = URL.createObjectURL(new Blob([`${logText(lines ?? [])}\n`], { type: "text/plain" }));
    link.download = `hydranos-${new Date().toISOString().slice(0, 19).replace(/[T:]/g, "-")}.log`;
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 1000);
  };
  return (
    <div class="flex flex-col gap-3 text-[0.8125rem]">
      <div class="flex flex-wrap items-center gap-2">
        <label class="flex h-11 min-w-0 flex-1 basis-44 items-center gap-2 rounded-lg border border-line-strong bg-surface px-3 text-muted focus-within:outline-2 focus-within:outline-accent md:h-8.5 md:max-w-70">
          <Search size={16} aria-hidden="true" class="shrink-0" />
          <input
            type="search"
            aria-label={t("logs.search")}
            placeholder={t("logs.search")}
            value={typed.value}
            onInput={(e) => (typed.value = e.currentTarget.value)}
            class="h-full min-w-0 flex-1 bg-transparent text-base text-text outline-none placeholder:text-muted md:text-[0.8125rem]"
          />
        </label>
        <div class="gap-2 max-md:grid max-md:w-full max-md:grid-cols-2 md:contents [&>select]:min-w-0">
          <select ref={level} aria-label={t("logs.level")} value={f.level} onChange={(e) => put({ level: e.currentTarget.value as Level })} class={PICK}>
            {LEVELS.map((level) => (
              <option key={level} value={level}>
                {t(LEVEL_KEY[level])}
              </option>
            ))}
          </select>
          <select aria-label={t("logs.module")} value={f.module} onChange={(e) => put({ module: e.currentTarget.value })} class={`${PICK} max-w-50`}>
            <option value="">{t("logs.any_module")}</option>
            {/* The one chosen stays, when no line that is held has it any more. */}
            {[...new Set([...(log.value?.modules ?? []), ...(f.module ? [f.module] : [])])].map((m) => (
              <option key={m} value={m}>
                {shortModule(m)}
              </option>
            ))}
          </select>
          <select aria-label={t("logs.period")} value={f.since} onChange={(e) => put({ since: e.currentTarget.value as LogFilter["since"] })} class={PICK}>
            {PERIODS.map((p) => (
              <option key={p} value={p}>
                {t(PERIOD_KEY[p])}
              </option>
            ))}
          </select>
          <div class="flex items-center gap-2 px-1">
            <Toggle on={live.value} name={t("logs.live")} describedby="logs-live-hint" onChange={(on) => (live.value = on)} />
            <span aria-hidden="true">{t("logs.live")}</span>
            <span id="logs-live-hint" hidden>
              {t("logs.live_hint")}
            </span>
          </div>
        </div>
        <div class="flex flex-wrap items-center gap-2 md:ml-auto">
          <button type="button" aria-disabled={!lines?.length} onClick={async () => {
              if (!lines?.length) return;
              // Said again when it is copied again.
              copied.value = null;
              copied.value = await copy(logText(lines));
            }} class={BUTTON}>
            {t("logs.copy")}
          </button>
          <button type="button" aria-disabled={!lines?.length} onClick={() => lines?.length && save()} class={BUTTON}>
            {t("logs.export")}
          </button>
          <a href={issueLink(status.value?.version ?? "")} target="_blank" rel="noreferrer" class={`${BUTTON} flex items-center`}>
            {t("logs.report")}
          </a>
        </div>
      </div>
      <p role="status" class={`empty:hidden ${copied.value === false ? "text-bad" : "text-muted"}`}>
        {copied.value !== null && t(copied.value ? "logs.copied" : "logs.not_copied")}
      </p>
      {logFailed.value !== null && (
        <div class="flex flex-wrap items-center gap-3">
          <p role="alert" class="text-bad wrap-anywhere">
            {t(live.value ? "logs.unread_live" : "logs.unread", { reason: logFailed.value })}
          </p>
          {!live.value && (
            <button type="button" onClick={() => tries.value++} class={BUTTON}>
              {t("common.retry")}
            </button>
          )}
        </div>
      )}
      {last && (
        <div class="flex flex-wrap items-center gap-x-3 gap-y-1 rounded-lg bg-raised px-4 py-2.5">
          <span aria-hidden="true" class="size-2 shrink-0 rounded-full bg-bad" />
          <p class="line-clamp-2 min-w-0 flex-1 basis-60 wrap-anywhere">
            <span class="font-semibold text-bad">{t("logs.error_count", { count: errors.length, n: count(errors.length) })}</span>{" "}
            {t("logs.last_error", { time: at(last.ts, today).time, message: isPrivate.value ? t("private.log") : last.msg })}
          </p>
          <button type="button" onClick={() => {
              put({ level: "ERROR" });
              // This button goes.
              level.current?.focus();
            }}
            class={BUTTON}>
            {t("logs.show_errors")}
          </button>
        </div>
      )}
      {lines ? (
        <section aria-label={t("nav.logs")} class="overflow-hidden rounded-xl border border-line bg-surface">
          <header class="flex min-h-9 items-center gap-3 px-4 py-1.5 text-xs text-muted">
            <p class="flex-1">{t("logs.lines", { count: lines.length, n: count(lines.length) })}</p>
            <p>{t("logs.newest")}</p>
          </header>
          {shown.length ? (
            <ol>
              {shown.map((line) => (
                <Line key={`${line.seq} ${line.ts}`} line={line} today={today} />
              ))}
            </ol>
          ) : (
            <p class="border-t border-line px-4 py-10 text-center text-muted">{t(asked ? "logs.none_fits" : "logs.none")}</p>
          )}
          {lines.length > most.value && (
            <button type="button" onClick={() => (most.value += 500)} class="w-full cursor-pointer border-t border-line px-4 py-3 text-left font-semibold text-accent hover:underline">
              {t("logs.more")}
            </button>
          )}
        </section>
      ) : (
        logFailed.value === null && <div aria-busy="true" class="h-80 animate-pulse rounded-xl border border-line bg-surface" />
      )}
    </div>
  );
}

/** In the time of this browser, with the day when it is another one. */
function at(ts: string, today: string): { time: string; ms: string; day: string } {
  const when = new Date(ts);
  if (Number.isNaN(when.getTime())) return { time: ts, ms: "", day: "" };
  return { time: clock(when), ms: `.${String(when.getMilliseconds()).padStart(3, "0")}`, day: when.toDateString() === today ? "" : (moment(when.getTime() / 1000).split(",")[0] ?? "") };
}

const TONE: Record<string, string> = { ERROR: "text-bad", WARN: "text-warn" };
/** Made once: thousands are on screen while others come in. */
const Line = ({ line, today }: { line: LogLine; today: string }) => useMemo(() => drawn(line, today), [line, today, language.value, isPrivate.value]);
function drawn({ ts, level, module, msg }: LogLine, today: string) {
  const { time, ms, day } = at(ts, today);
  return (
    <li class="grid gap-x-4 border-t border-line px-4 py-2 max-md:grid-cols-[auto_auto_1fr] md:grid-cols-[7.5rem_5.5rem_10rem_1fr]">
      <span class="tabular-nums">
        {day && <span class="text-muted">{day} </span>}
        {time}
        <span class="text-muted">{ms}</span>
      </span>
      <span class={TONE[level] ? `font-semibold ${TONE[level]}` : "text-muted"}>{named(`logs.level_${level.toLowerCase()}`, level)}</span>
      <span class="truncate text-muted" title={module}>
        {shortModule(module)}
      </span>
      <span lang={isPrivate.value ? undefined : "en"} class="font-mono text-xs leading-5 whitespace-pre-wrap wrap-anywhere max-md:col-span-3">
        {isPrivate.value ? t("private.log") : msg}
      </span>
    </li>
  );
}
