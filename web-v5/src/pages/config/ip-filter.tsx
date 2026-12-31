import { useSignal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useEffect, useId, useRef } from "preact/hooks";
import { count, moment } from "../../format";
import { t } from "../../i18n";
import { every } from "../../state/drain";
import { addList, ban, type Ban, changeIpFilter, dropList, ipFilter, isSource, type ListStatus, listsOf, readIpFilter, readListsAgain, shownSource, unban } from "../../state/ip-filter";
import { BUTTON } from "../../ui/button";
import { Dialog, DialogButton } from "../../ui/dialog";
import { useSaving } from "../../ui/saving";
import { Switch } from "../../ui/switch";
import { TextInput } from "../../ui/text-input";
import { PICK } from "../../ui/value-fields";
import { Section, Setting } from "./section";

const EVERY_MS = 15_000;
const HOURS = [1, 6, 12, 24, 48, 168];

export function IpFilterSection() {
  const unread = useSignal(false);
  const adding = useSignal<"list" | "ban" | null>(null);
  const { busy, failed, reason, run } = useSaving();
  useEffect(
    () =>
      every(async () => {
        // The answer to what is being sent is the newer one.
        if (busy.value) return;
        try {
          await readIpFilter();
          unread.value = false;
        } catch {
          unread.value = true;
        }
      }, EVERY_MS),
    [],
  );
  const now = ipFilter.value;
  const status = (
    <>
      {unread.value && (
        <p role="alert" class="py-2 text-bad">
          {t("ip.unread")}
        </p>
      )}
      <p role="alert" class="py-2 text-bad wrap-anywhere empty:hidden">
        {failed.value ? t("ip.failed", { reason: reason.value }) : ""}
      </p>
      <p role="status" class="py-2 text-muted empty:hidden">
        {busy.value ? t("ip.busy") : ""}
      </p>
    </>
  );
  if (!now)
    return (
      <Section id="ipfilter" title={t("ip.title")}>
        {status}
        {!unread.value && <p class="text-muted">{t("ip.reading")}</p>}
      </Section>
    );
  const { settings } = now;
  const lists = listsOf(now);
  const hours = HOURS.includes(settings.refresh_hours) ? HOURS : [...HOURS, settings.refresh_hours].sort((a, b) => a - b);
  const act = (send: () => Promise<unknown>) => void run(send);
  return (
    <>
      <Section id="ipfilter" title={t("ip.title")}>
        <p class="pb-2 text-muted">
          {t("ip.blocked", { count: now.ranges, n: count(now.ranges) })}{" "}
          {t("ip.done", { in: count(now.blocked_in), out: count(now.blocked_out), dropped: count(now.dropped) })}
        </p>
        <Switch
          label={t("ip.use")}
          hint={t("ip.use_hint")}
          on={settings.enabled}
          onChange={(enabled) => act(() => changeIpFilter(() => ({ enabled })))}
        />
        {status}
      </Section>
      <Block
        title={t("ip.lists")}
        about={t("ip.lists_about")}
        actions={
          <>
            <button type="button" aria-disabled={busy.value || !settings.enabled || !lists.length} onClick={() => settings.enabled && lists.length > 0 && act(readListsAgain)} class={BUTTON}>
              {t("ip.reload")}
            </button>
            <button type="button" onClick={() => (adding.value = "list")} class={BUTTON}>
              {t("ip.add_list")}
            </button>
          </>
        }
      >
        {lists.map(({ source, read }) => (
          <Line key={source} name={shownSource(source)} about={<Reading read={read} on={settings.enabled} />} busy={busy.value} onRemove={() => act(() => dropList(source))} />
        ))}
        {!lists.length && <p class="border-t border-line py-3 text-muted">{t("ip.no_list")}</p>}
        <Setting name={t("ip.again")} labels="ip-again">
          <select
            id="ip-again"
            value={settings.refresh_hours}
            onChange={(e) => {
              const refresh_hours = Number(e.currentTarget.value);
              act(() => changeIpFilter(() => ({ refresh_hours })));
            }}
            class={PICK}
          >
            {hours.map((h) => (
              <option key={h} value={h}>
                {h % 24 || h === 24 ? t("ip.hours", { count: h }) : t("ip.days", { count: h / 24 })}
              </option>
            ))}
          </select>
        </Setting>
      </Block>
      <Block
        title={t("ip.bans")}
        about={t("ip.bans_about")}
        actions={
          <button type="button" onClick={() => (adding.value = "ban")} class={BUTTON}>
            {t("ip.ban")}
          </button>
        }
      >
        {[...now.bans]
          .sort((a, b) => b.added_at - a.added_at)
          .map((b) => (
            <Line key={b.ip} name={b.ip} about={aboutBan(b)} busy={busy.value} onRemove={() => act(() => unban(b.ip))} />
          ))}
        {!now.bans.length && <p class="border-t border-line py-3 text-muted">{t("ip.no_ban")}</p>}
      </Block>
      {adding.value === "list" && <AddList onClose={() => (adding.value = null)} />}
      {adding.value === "ban" && <AddBan onClose={() => (adding.value = null)} />}
    </>
  );
}

const aboutBan = ({ reason, added_at }: Ban) => (reason ? t("ip.why", { reason, when: moment(added_at) }) : moment(added_at));

function Reading({ read, on }: { read?: ListStatus; on: boolean }) {
  if (!on) return <>{t("ip.not_used")}</>;
  if (!read) return <>{t("ip.not_read")}</>;
  const kept = read.ranges > 0;
  const ranges = t("ip.ranges", { count: read.ranges, n: count(read.ranges) });
  if (read.error)
    return (
      <span class={kept ? "text-warn" : "text-bad"}>
        {/* The daemon says itself that it kept a copy. */}
        {t("ip.list_failed", { reason: read.error })} {kept && ranges}
      </span>
    );
  return (
    <>
      {ranges}
      {read.unreadable > 0 && `, ${t("ip.unreadable", { count: read.unreadable, n: count(read.unreadable) })}`}
      {`, ${t("ip.read_at", { when: moment(read.loaded_at) })}`}
    </>
  );
}

function Block(props: { title: string; about: string; actions: ComponentChildren; children: ComponentChildren }) {
  return (
    <section aria-label={props.title} tabIndex={-1} class="rounded-xl outline-none border border-line bg-surface px-3.5 py-3.5 md:px-4.5">
      <div class="flex flex-wrap items-center gap-x-4 gap-y-2 pb-3">
        <div class="min-w-0 flex-1 basis-60">
          <h2 class="text-base font-semibold">{props.title}</h2>
          <p class="text-xs text-muted">{props.about}</p>
        </div>
        <div class="flex gap-2">{props.actions}</div>
      </div>
      {props.children}
    </section>
  );
}

function Line(props: { name: string; about: ComponentChildren; busy: boolean; onRemove: () => void }) {
  const { name, busy } = props;
  const line = useRef<HTMLDivElement>(null);
  // Removed, its button takes the focus with it.
  useEffect(() => {
    const block = line.current?.closest("section");
    return () => queueMicrotask(() => document.activeElement === document.body && block?.focus());
  }, []);
  return (
    <div ref={line} class="flex items-center gap-4 border-t border-line py-2.5">
      <div class="min-w-0 flex-1">
        <p class="font-semibold wrap-anywhere">{name}</p>
        <p class="text-xs text-muted wrap-anywhere">{props.about}</p>
      </div>
      <button type="button" aria-label={t("ip.remove_this", { name })} aria-disabled={busy} onClick={() => !busy && props.onRemove()} class={BUTTON}>
        {t("ip.remove")}
      </button>
    </div>
  );
}

/** One question with fields. Enter sends it. */
function Ask(props: { title: string; go: string; busy: boolean; wrong: string; onClose: () => void; onGo: () => void; children: ComponentChildren }) {
  const leave = () => !props.busy && props.onClose();
  return (
    <Dialog
      title={props.title}
      onClose={leave}
      footer={
        <>
          <DialogButton tone="plain" onClick={leave}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="main" busy={props.busy} onClick={props.onGo}>
            {props.busy ? t("ip.busy_short") : props.go}
          </DialogButton>
        </>
      }
    >
      <form
        class="flex flex-col gap-3 text-[0.8125rem]"
        onSubmit={(e) => {
          e.preventDefault();
          if (!props.busy) props.onGo();
        }}
      >
        {props.children}
        {/* Two fields and no button of its own: Enter needs one to send. */}
        <button type="submit" hidden />
        <p role="alert" class="text-bad wrap-anywhere empty:hidden">
          {props.wrong}
        </p>
      </form>
    </Dialog>
  );
}

function Field(props: { label: string; hint?: string; placeholder?: string; value: string; invalid?: boolean; autofocus?: boolean; onInput: (v: string) => void }) {
  const id = useId();
  return (
    <div class="flex flex-col gap-1">
      <label for={id} class="font-semibold">
        {props.label}
      </label>
      <TextInput
        id={id}
        value={props.value}
        placeholder={props.placeholder}
        invalid={props.invalid}
        autofocus={props.autofocus}
        describedby={props.hint && `${id}-hint`}
        onInput={props.onInput}
      />
      {props.hint && (
        <p id={`${id}-hint`} class="text-xs text-muted">
          {props.hint}
        </p>
      )}
    </div>
  );
}

function AddList({ onClose }: { onClose: () => void }) {
  const source = useSignal("");
  const wrong = useSignal(false);
  const { busy, failed, reason, run } = useSaving();
  const go = async () => {
    const text = source.value.trim();
    wrong.value = !isSource(text);
    if (!wrong.value && (await run(() => addList(text)))) onClose();
  };
  const type = (v: string) => {
    source.value = v;
    wrong.value = failed.value = false;
  };
  return (
    <Ask title={t("ip.add_title")} go={t("ip.add_list")} busy={busy.value} wrong={wrong.value ? t("ip.wrong_source") : failed.value ? t("ip.failed", { reason: reason.value }) : ""} onClose={onClose} onGo={go}>
      <Field label={t("ip.source")} hint={t("ip.source_hint")} placeholder="https://example.org/list.p2p.gz" value={source.value} invalid={wrong.value} autofocus onInput={type} />
    </Ask>
  );
}

function AddBan({ onClose }: { onClose: () => void }) {
  const ip = useSignal("");
  const why = useSignal("");
  const empty = useSignal(false);
  const { busy, failed, reason, run } = useSaving();
  const go = async () => {
    empty.value = !ip.value.trim();
    if (!empty.value && (await run(() => ban(ip.value.trim(), why.value.trim())))) onClose();
  };
  const type = (v: string) => {
    ip.value = v;
    empty.value = failed.value = false;
  };
  const refused = failed.value && reason.value.includes("is not an address");
  return (
    <Ask
      title={t("ip.ban")}
      go={t("ip.ban_go")}
      busy={busy.value}
      wrong={empty.value || refused ? t("ip.wrong_address") : failed.value ? t("ip.failed", { reason: reason.value }) : ""}
      onClose={onClose}
      onGo={go}
    >
      <Field label={t("ip.address")} hint={t("ip.address_hint")} placeholder="203.0.113.7" value={ip.value} invalid={empty.value || refused} autofocus onInput={type} />
      <Field label={t("ip.reason")} value={why.value} onInput={(v) => (why.value = v)} />
    </Ask>
  );
}
