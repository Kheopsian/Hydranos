import { useSignal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useEffect, useId, useRef } from "preact/hooks";
import { count } from "../../format";
import { t } from "../../i18n";
import { categories } from "../../state/labels";
import { mask } from "../../state/private";
import { rss, feedName } from "../../state/rss";
import {
  feedPath,
  NameTaken,
  OnlyRenamed,
  previewRule,
  removeRule,
  type RssRule,
  ruleBody,
  type RuleDraft,
  ruleDraft,
  RuleMoved,
  type RulePreview,
  saveRule,
  siteOf,
  wrongInRule,
} from "../../state/rss-rules";
import { full, phone } from "../../state/screen";
import { Dialog, DialogButton } from "../../ui/dialog";
import { Folder } from "../../ui/folder";
import { useSaving } from "../../ui/saving";
import { Side } from "../../ui/side";
import { SkipRules } from "../../ui/skip-rules";
import { Switch } from "../../ui/switch";
import { TextInput } from "../../ui/text-input";
import { Fault, Pick } from "../../ui/value-fields";
import { became } from "./articles";
import { Conditions } from "./conditions";

/** The form of a rule: which articles it takes, and where they go. */
export function RuleEditor(props: {
  rule: RssRule | null;
  onChanged: (is: boolean) => void;
  onDelete: (rule: RssRule) => void;
  onLeave: () => void;
  onSaved: (name: string) => void;
  /** It could not be saved, and the form is closed by now. */
  onLate: (said: () => string) => void;
}) {
  const id = useId();
  /** The one that saving replaces. */
  const was = useSignal(props.rule);
  const start = useRef<RuleDraft>(null);
  start.current ??= ruleDraft(props.rule);
  const draft = useSignal(start.current);
  const tried = useSignal(false);
  const saving = useSaving();
  const looking = useSaving();
  const seen = useSignal<{ of: string; found: RulePreview } | null>(null);
  const box = useRef<HTMLFormElement>(null);
  const closed = useRef(false);
  useEffect(() => () => void (closed.current = true), []);

  // Turned on or off in the list meanwhile: that is no change of this form.
  const on = rss.value?.rules.find((r) => r.name === was.value?.name)?.enabled;
  useEffect(() => {
    if (on === undefined || !was.value || on === was.value.enabled) return;
    was.value = { ...was.value, enabled: on };
    start.current = { ...(start.current as RuleDraft), enabled: on };
    draft.value = { ...draft.value, enabled: on };
  }, [on]);

  const d = draft.value;
  const words = (of: RuleDraft) => JSON.stringify([of.name.trim(), ruleBody(of, props.rule)]);
  const put = (next: Partial<RuleDraft>) => {
    draft.value = { ...draft.value, ...next };
    saving.failed.value = looking.failed.value = false;
    props.onChanged(words(draft.value) !== words(start.current as RuleDraft));
  };
  const wrong = wrongInRule(d);
  const shown: typeof wrong = tried.value ? wrong : new Map();
  const sound = (named = true) => {
    if (![...wrong.keys()].some((key) => named || key !== "name")) return true;
    tried.value = true;
    // Once it is marked: it may be out of sight.
    setTimeout(() => box.current?.querySelector<HTMLElement>("[aria-invalid=true]")?.focus());
    return false;
  };
  const now = JSON.stringify(ruleBody(d, was.value));
  const look = async () => {
    if (sound(false)) await looking.run(async () => (seen.value = { of: now, found: await previewRule(draft.value, was.value) }));
  };
  const store = async () => {
    if (!sound()) return;
    const problem = (e: unknown) => {
      if (e instanceof NameTaken) return t("rss.rule_taken");
      if (e instanceof OnlyRenamed) was.value = e.now;
      if (!(e instanceof RuleMoved)) return e instanceof Error ? e.message : String(e);
      was.value = e.now;
      if (closed.current) return t(e.now ? "rss.rule_changed_now" : "rss.rule_gone_now");
      return t(e.now ? "rss.rule_changed" : "rss.rule_gone");
    };
    await saving.run(async () => {
      try {
        const name = await saveRule(draft.value, was.value);
        if (!closed.current) props.onSaved(name);
      } catch (e) {
        const why = problem(e);
        const name = draft.value.name.trim();
        if (closed.current) props.onLate(() => t("cat.late", { name: mask.title(name), reason: why }));
        throw new Error(why);
      }
    });
  };

  const preview = seen.value?.of === now ? seen.value.found : null;
  const outcome = <Outcome found={preview} on={d.enabled} busy={looking.busy.value} old={!!seen.value} onLook={() => void look()} />;
  const stored = was.value;
  const text = (name: "name" | "must" | "mustNot" | "episodes", label: string, hint?: string) => (
    <div class="min-w-0">
      <label for={`${id}-${name}`} class="mb-1 block font-semibold">
        {label}
      </label>
      <TextInput id={`${id}-${name}`} value={d[name]} invalid={shown.has(name)} describedby={`${id}-${name}-hint`} onInput={(value) => put({ [name]: value })} />
      <Fault id={`${id}-${name}-hint`} wrong={shown.get(name)} hint={hint} />
    </div>
  );
  const footer = (
    <>
      <p role="status" class="w-full text-[0.8125rem] empty:hidden">
        {preview && said(preview, d.enabled)}
      </p>
      {(saving.failed.value || looking.failed.value) && (
        <p role="alert" class="w-full text-[0.8125rem] text-bad wrap-anywhere">
          {saving.failed.value ? t("cat.not_saved", { reason: saving.reason.value }) : t("wf.preview_failed", { reason: looking.reason.value })}
        </p>
      )}
      {tried.value && wrong.size > 0 && (
        <p role="alert" class="w-full text-[0.8125rem] text-bad">
          {t("wf.wrong")}
        </p>
      )}
      {stored && (
        <span class="mr-auto">
          <DialogButton tone="plain" onClick={() => props.onDelete(stored)}>
            {t("rss.delete")}
          </DialogButton>
        </span>
      )}
      <DialogButton tone="plain" busy={looking.busy.value} onClick={() => void look()}>
        {t("wf.preview")}
      </DialogButton>
      {/* The cross does the same, and a phone has little room. */}
      {!phone.value && (
        <DialogButton tone="plain" onClick={props.onLeave}>
          {t("common.cancel")}
        </DialogButton>
      )}
      <DialogButton tone="main" busy={saving.busy.value} onClick={() => void store()}>
        {t("cat.save")}
      </DialogButton>
    </>
  );
  return (
    <>
      <Side form={!props.rule} roomy title={mask.title(props.rule?.name ?? "") || t("rss.new_rule")} onClose={props.onLeave} footer={footer}>
        <form
          ref={box}
          class="flex flex-col gap-6 text-[0.8125rem]"
          onSubmit={(e) => {
            e.preventDefault();
            void store();
          }}
        >
          <div class="flex flex-col gap-3">
            {text("name", t("cat.name"))}
            <Switch label={t("rss.rule_on")} hint={t("rss.rule_on_hint")} on={d.enabled} onChange={(enabled) => put({ enabled })} />
          </div>
          <Part title={t("rss.part_feeds")}>
            <FeedPicks chosen={d.feeds} was={start.current.feeds} onChange={(feeds) => put({ feeds })} />
          </Part>
          <Part title={t("rss.part_articles")}>
            <div class="grid gap-4 md:grid-cols-2">
              {text("must", t("rss.must"), t(d.regex ? "rss.regex_hint" : "rss.must_hint"))}
              {text("mustNot", t("rss.must_not"), t("rss.must_not_hint"))}
            </div>
            <Switch label={t("rss.regex")} hint={t("rss.regex_on_hint")} on={d.regex} onChange={(regex) => put({ regex })} />
            <div>
              <h4 class="pb-2 font-semibold">{t("rss.conditions")}</h4>
              <Conditions root={d.when} wrong={shown} onChange={(when) => put({ when })} />
            </div>
          </Part>
          <Part title={t("rss.part_episodes")}>
            {text("episodes", t("rss.episodes"), t("rss.episodes_hint"))}
            <Switch label={t("rss.smart")} hint={t("rss.smart_hint")} on={d.smart} onChange={(smart) => put({ smart })} />
            <div>
              <label for={`${id}-ignore`} class="mb-1 block font-semibold">
                {t("rss.ignore")}
              </label>
              <TextInput
                id={`${id}-ignore`}
                decimal
                value={d.ignore}
                invalid={shown.has("ignore")}
                describedby={`${id}-ignore-hint`}
                onInput={(ignore) => put({ ignore })}
                class="w-20 text-right tabular-nums"
              />
              <Fault id={`${id}-ignore-hint`} wrong={shown.get("ignore")} hint={t("rss.ignore_hint")} />
            </div>
          </Part>
          <Part title={t("rss.part_then")}>
            <div class="grid gap-4 md:grid-cols-2">
              <div class="flex min-w-0 flex-col">
                <span class="mb-1 font-semibold">{t("rss.category")}</span>
                <Pick
                  name={t("rss.category")}
                  value={d.category}
                  masked={mask.category}
                  none={t("filter.no_category")}
                  options={categories.value?.map((c) => ({ value: c.name, label: mask.category(c.name) })) ?? []}
                  onChange={(category) => put({ category })}
                  class="w-full"
                />
                <p class="pt-1 text-xs text-muted">{t("rss.category_hint")}</p>
              </div>
              <div class="min-w-0">
                <label for={`${id}-folder`} class="mb-1 block font-semibold">
                  {t("rss.save_to")}
                </label>
                <Folder id={`${id}-folder`} value={d.folder} invalid={shown.has("folder")} onInput={(folder) => put({ folder })} />
                <Fault id={`${id}-folder-hint`} wrong={shown.get("folder")} hint={t("rss.save_to_hint")} />
              </div>
            </div>
            <Switch label={t("rss.stopped")} hint={t("rss.stopped_hint")} on={d.stopped} onChange={(stopped) => put({ stopped })} />
            <SkipRules value={d.skips} hint={t("rss.rules_hint")} onInput={(skips) => put({ skips })} />
          </Part>
          {!full.value && <Part title={t("wf.preview")}>{outcome}</Part>}
          <button type="submit" hidden />
        </form>
      </Side>
      {full.value && (
        <section
          aria-label={t("wf.preview")}
          class="sticky top-0 max-h-[calc(100dvh-7rem)] w-100 shrink-0 overflow-y-auto rounded-xl border border-line bg-surface p-4 text-[0.8125rem] huge:w-130"
        >
          <h2 class="pb-3 text-base font-semibold">{t("wf.preview")}</h2>
          {outcome}
        </section>
      )}
    </>
  );
}

function Part({ title, children }: { title: string; children: ComponentChildren }) {
  const id = useId();
  return (
    <section aria-labelledby={id} class="border-t border-line pt-4">
      <h3 id={id} class="pb-3 text-sm font-semibold">
        {title}
      </h3>
      <div class="flex flex-col gap-4">{children}</div>
    </section>
  );
}

/** `was` stay on show once unticked, even those that are no feed any more. */
function FeedPicks({ chosen, was, onChange }: { chosen: readonly string[]; was: readonly string[]; onChange: (feeds: string[]) => void }) {
  const feeds = rss.value?.feeds ?? [];
  const lost = was.filter((url) => !feeds.some((f) => f.url === url));
  const all = [
    ...feeds.map((f) => ({ url: f.url, name: feedName(f.path) })).sort((a, b) => a.name.localeCompare(b.name)),
    ...lost.map((url) => ({ url, name: t("wf.lost", { name: mask.tracker(siteOf(url)) }) })),
  ];
  return (
    <div>
      {all.length > 0 && (
        <div role="group" aria-label={t("rss.part_feeds")} class="grid gap-x-4 md:grid-cols-2">
          {all.map(({ url, name }) => (
            <label key={url} class="flex min-h-11 cursor-pointer items-center gap-2 md:min-h-8">
              <input
                type="checkbox"
                checked={chosen.includes(url)}
                onChange={(e) => onChange(e.currentTarget.checked ? [...chosen, url] : chosen.filter((x) => x !== url))}
                class="size-4 shrink-0 accent-accent"
              />
              <span class="min-w-0 wrap-anywhere">{name}</span>
            </label>
          ))}
        </div>
      )}
      {!chosen.some((url) => feedPath(url) !== null) && <p class="pt-1 text-xs text-warn">{t(feeds.length ? "rss.no_feed_picked" : "rss.no_feed_yet")}</p>}
    </div>
  );
}

function said({ count: fit, would_add }: RulePreview, on: boolean): string {
  if (!fit) return t("rss.none_fits");
  // At most: each one taken can leave out others, by its episode or the days to wait.
  const added = would_add ? t(on ? "rss.would_add" : "rss.would_add_on", { count: would_add, n: count(would_add) }) : t("rss.would_add_none");
  return `${t("rss.would_match", { count: fit, n: count(fit) })} ${added}`;
}

const FIRST = 40;
/** The articles it would take of those the feeds hold. */
function Outcome(props: {
  found: RulePreview | null;
  /** The rule is in use. */
  on: boolean;
  busy: boolean;
  /** One was made, for something that has changed since. */
  old: boolean;
  onLook: () => void;
}) {
  const { found } = props;
  const most = useSignal(FIRST);
  if (!found)
    return (
      <div aria-busy={props.busy}>
        <p class="text-muted">{t(props.busy ? "wf.looking" : props.old ? "wf.preview_old" : "rss.preview_hint")}</p>
        {!props.busy && (
          <button type="button" onClick={props.onLook} class="mt-1 cursor-pointer py-2.5 font-semibold text-accent hover:underline md:py-1">
            {t("wf.look")}
          </button>
        )}
      </div>
    );
  let left = most.value;
  return (
    <div>
      <p>{said(found, props.on)}</p>
      {found.feeds.map(({ id, path, articles }) => {
        const shown = articles.slice(0, Math.max(0, left));
        left -= shown.length;
        return (
          shown.length > 0 && (
            <section key={id} aria-label={feedName(path)}>
              <h4 class="pt-3 pb-1 text-xs font-semibold text-muted wrap-anywhere">{feedName(path)}</h4>
              <ul>
                {shown.map((a) => {
                  const note = a.taken ? became(a.taken).text : a.read ? t("rss.was_read") : a.size_unknown ? t("rss.size_unknown") : "";
                  return (
                    <li key={a.guid} class="border-t border-line py-1.5">
                      <p class={`wrap-anywhere ${a.taken || a.read ? "text-muted" : ""}`}>{mask.name(a.title)}</p>
                      {note && <p class="text-xs text-muted wrap-anywhere">{note}</p>}
                    </li>
                  );
                })}
              </ul>
            </section>
          )
        );
      })}
      {found.count > most.value && (
        <button type="button" onClick={() => (most.value += 200)} class="cursor-pointer py-2.5 font-semibold text-accent hover:underline">
          {t("wf.more")}
        </button>
      )}
    </div>
  );
}

export function DeleteRule({ rule, onClose }: { rule: RssRule; onClose: (done: boolean) => void }) {
  const { busy, failed, reason, run } = useSaving();
  return (
    <Dialog
      title={t("rss.delete_title", { name: mask.title(rule.name) })}
      onClose={() => onClose(false)}
      footer={
        <>
          <DialogButton tone="plain" autofocus onClick={() => onClose(false)}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="danger" busy={busy.value} onClick={async () => (await run(() => removeRule(rule.name))) && onClose(true)}>
            {t("rss.delete")}
          </DialogButton>
        </>
      }
    >
      <p>{t("rss.delete_rule_body")}</p>
      {failed.value && (
        <p role="alert" class="pt-3 text-bad wrap-anywhere">
          {t("rss.not_deleted", { reason: reason.value })}
        </p>
      )}
    </Dialog>
  );
}
