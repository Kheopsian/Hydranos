import { useSignal } from "@preact/signals";
import { ChevronDown, ChevronUp, X } from "lucide-preact";
import type { ComponentChildren } from "preact";
import { useEffect, useId, useRef } from "preact/hooks";
import type { Role } from "../../api/types";
import { count } from "../../format";
import { t } from "../../i18n";
import {
  bodyOf,
  type CategoryDraft,
  draftOf,
  foldersUnder,
  held,
  readTargets,
  reserveOf,
  saveCategory,
  SPREADS,
  type Spread,
  spreadOf,
  type Target,
} from "../../state/categories";
import { categories, homesIn } from "../../state/labels";
import { ROLES } from "../../state/roles";
import { narrow } from "../../state/screen";
import { Dialog, DialogButton } from "../../ui/dialog";
import { Switch } from "../../ui/switch";
import { TextInput } from "../../ui/text-input";
import type { Subject } from ".";

const FIELD = "h-11 w-full min-w-0 cursor-pointer rounded-md border border-line-strong bg-page px-2.5 text-base md:h-9 md:text-[0.8125rem]";
type Put = (next: Partial<CategoryDraft>) => void;

/** The form of a category: beside the list, or over it where there is no room. */
export function Editor(props: {
  subject: Subject;
  onChanged: (is: boolean) => void;
  onDelete: (name: string) => void;
  onClose: (name?: string) => void;
}) {
  const { subject, onClose } = props;
  const from = useRef(subject === "new" ? null : subject).current;
  const was = from && !("torrents" in from) ? from : null;
  const orphan = from && "torrents" in from ? from : null;
  const start = useRef(draftOf(from)).current;
  const draft = useSignal(start);
  const saving = useSignal(false);
  const failed = useSignal("");
  const tried = useSignal(false);
  const box = useRef<HTMLElement>(null);
  const fields = useRef<HTMLFormElement>(null);
  const title = useId();
  const put: Put = (next) => {
    draft.value = { ...draft.value, ...next };
    props.onChanged(JSON.stringify(draft.value) !== JSON.stringify(start));
  };
  // Beside the list nothing else moves the focus. The first field is the name.
  useEffect(() => box.current?.querySelector("input")?.focus(), []);

  const save = async () => {
    tried.value = true;
    const body = bodyOf(was, draft.value);
    if (!body) {
      // Once it is marked: it may be out of sight.
      setTimeout(() => fields.current?.querySelector<HTMLElement>("[aria-invalid=true]")?.focus());
      return;
    }
    if (saving.value) return;
    saving.value = true;
    failed.value = "";
    try {
      await saveCategory(was, body);
      onClose(draft.value.name.trim());
    } catch (e) {
      failed.value = e instanceof Error ? e.message : String(e);
      saving.value = false;
    }
  };

  const n = was ? held.value?.[was.name] : undefined;
  const heading = from ? from.name : t("cat.new");
  const about =
    n !== undefined && was
      ? `${t("header.torrents", { count: n, n: count(n) })}, ${t(`nav.${was.mode}`)}`
      : orphan && t("cat.adopt_hint", { count: orphan.torrents, n: count(orphan.torrents) });
  const form = (
    <form
      ref={fields}
      class="flex flex-col gap-4 text-[0.8125rem]"
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      <Fields draft={draft.value} put={put} tried={tried.value} was={was?.name ?? null} />
      <button type="submit" hidden />
    </form>
  );
  const buttons = (
    <>
      {failed.value && (
        <p role="alert" class="w-full text-[0.8125rem] text-bad wrap-anywhere">
          {t("cat.not_saved", { reason: failed.value })}
        </p>
      )}
      {was && (
        <span class="mr-auto">
          <DialogButton tone="plain" onClick={() => props.onDelete(was.name)}>
            {t("cat.delete")}
          </DialogButton>
        </span>
      )}
      <DialogButton tone="plain" onClick={() => onClose()}>
        {t("common.cancel")}
      </DialogButton>
      <DialogButton tone="main" busy={saving.value} onClick={() => void save()}>
        {t(orphan ? "cat.adopt" : "cat.save")}
      </DialogButton>
    </>
  );
  if (narrow.value)
    return (
      <Dialog title={heading} onClose={() => onClose()} footer={buttons}>
        {about && <p class="-mt-2 pb-4 text-[0.8125rem] text-muted tabular-nums">{about}</p>}
        {form}
      </Dialog>
    );
  return (
    <aside
      ref={box}
      aria-labelledby={title}
      onKeyDown={(e) => e.key === "Escape" && onClose()}
      class="sticky top-0 flex max-h-[calc(100dvh-7rem)] w-111 shrink-0 flex-col overflow-hidden rounded-xl border border-line-strong bg-surface"
    >
      <header class="flex items-start gap-2 pt-4 pr-2 pb-3 pl-5">
        <div class="min-w-0 flex-1">
          <h2 id={title} class="text-lg leading-6 font-semibold wrap-anywhere">
            {heading}
          </h2>
          {about && <p class="text-[0.8125rem] text-muted tabular-nums">{about}</p>}
        </div>
        <button
          type="button"
          aria-label={t("common.close")}
          onClick={() => onClose()}
          class="flex size-10 shrink-0 cursor-pointer items-center justify-center rounded-lg text-muted hover:text-text"
        >
          <X size={18} aria-hidden="true" />
        </button>
      </header>
      <div class="min-h-0 flex-1 overflow-y-auto px-5 pb-5">{form}</div>
      <footer class="flex flex-wrap items-center justify-end gap-2 border-t border-line bg-raised px-5 py-3">{buttons}</footer>
    </aside>
  );
}

function Labelled(props: { id: string; label: string; hint?: string; wrong?: string; children: ComponentChildren }) {
  return (
    <div class="min-w-0">
      <label for={props.id} class="mb-1 block font-semibold">
        {props.label}
      </label>
      {props.children}
      {(props.wrong || props.hint) && (
        <p id={`${props.id}-hint`} class={`pt-1 text-xs ${props.wrong ? "text-bad" : "text-muted"}`}>
          {props.wrong || props.hint}
        </p>
      )}
    </div>
  );
}

function Fields(props: { draft: CategoryDraft; put: Put; tried: boolean; was: string | null }) {
  const { draft, put, tried, was } = props;
  const id = useId();
  const race = draft.mode === "race";
  const found = useSignal<{ targets: Target[]; unreachable: { node: string }[] } | null>(null);
  useEffect(
    () =>
      void readTargets().then(
        (got) => (found.value = got),
        () => {},
      ),
    [],
  );
  const known = categories.value ?? [];
  const homes = homesIn(known).filter((name) => name !== was);
  const missing = tried && t("cat.needed");
  const noName = (!draft.name.trim() && missing) || undefined;
  const noFolder = (!draft.folder.trim() && missing) || undefined;

  const into = (mode: Role) =>
    // An engine of the other role cannot take them.
    put({
      mode,
      targets: draft.targets.filter((key) => (found.value?.targets.find((x) => x.target === key)?.role ?? mode) === mode),
    });
  return (
    <>
      <Labelled id={`${id}-name`} label={t("cat.name")} wrong={noName}>
        <TextInput
          id={`${id}-name`}
          value={draft.name}
          invalid={!!noName}
          describedby={noName && `${id}-name-hint`}
          onInput={(name) => put({ name })}
          class="w-full md:h-9"
        />
      </Labelled>
      <fieldset>
        <legend class="mb-1 font-semibold">{t("cat.mode")}</legend>
        <div class="flex rounded-lg border border-line-strong bg-page p-0.75">
          {ROLES.map((mode) => (
            <label
              key={mode}
              class="flex h-9.5 flex-1 cursor-pointer items-center justify-center gap-2 rounded-md text-muted has-checked:bg-raised has-checked:font-semibold has-checked:text-text has-focus-visible:outline-2 has-focus-visible:outline-accent md:h-7.5"
            >
              <input type="radio" name={`${id}-mode`} checked={draft.mode === mode} onChange={() => into(mode)} class="sr-only" />
              <span class={`size-2 rounded-full ${mode === "race" ? "bg-race" : "bg-hoard"}`} />
              {t(`nav.${mode}`)}
            </label>
          ))}
        </div>
      </fieldset>
      <Labelled
        id={`${id}-folder`}
        label={t("add.folder")}
        hint={was === null ? t("cat.folder_hint") : t("cat.folder_change")}
        wrong={noFolder}
      >
        <Folder id={`${id}-folder`} value={draft.folder} invalid={!!noFolder} onInput={(folder) => put({ folder })} />
      </Labelled>
      {race ? (
        <Labelled id={`${id}-next`} label={t("cat.next")} hint={t(draft.next ? "cat.next_hint" : "cat.next_none")}>
          <select
            id={`${id}-next`}
            value={draft.next}
            aria-describedby={`${id}-next-hint`}
            onChange={(e) => put({ next: e.currentTarget.value })}
            class={FIELD}
          >
            <option value="">{t("cat.nowhere")}</option>
            {/* One that is gone stays shown: saving must not drop it unseen. */}
            {draft.next && !homes.includes(draft.next) && (
              <option value={draft.next}>{t("cat.next_gone", { name: draft.next })}</option>
            )}
            {homes.map((name) => (
              <option key={name} value={name}>
                {name}
              </option>
            ))}
          </select>
        </Labelled>
      ) : (
        <Switch
          label={t("cat.transit")}
          hint={t("cat.transit_hint")}
          on={draft.transit}
          onChange={(transit) => put({ transit })}
        />
      )}
      <Engines draft={draft} put={put} targets={found.value?.targets ?? []} away={found.value?.unreachable.map((u) => u.node) ?? []} />
      <Switch
        label={t("cat.seed_only")}
        hint={t("cat.seed_only_hint")}
        on={draft.seedOnly}
        onChange={(seedOnly) => put({ seedOnly })}
      />
    </>
  );
}

/** A path on the server, with the folders that are there to choose from. */
function Folder(props: { id: string; value: string; invalid: boolean; onInput: (value: string) => void }) {
  const { id, value } = props;
  const there = useSignal<readonly string[]>([]);
  const parent = value.slice(0, value.lastIndexOf("/") + 1);
  useEffect(() => {
    let late = false;
    if (parent)
      foldersUnder(parent).then(
        (got) => !late && (there.value = got),
        () => !late && (there.value = []),
      );
    return () => (late = true);
  }, [parent]);
  return (
    <>
      <input
        id={id}
        list={`${id}-there`}
        value={value}
        aria-invalid={props.invalid}
        aria-describedby={`${id}-hint`}
        autocomplete="off"
        autocapitalize="none"
        spellcheck={false}
        onInput={(e) => props.onInput(e.currentTarget.value)}
        class="h-11 w-full min-w-0 rounded-md border border-line-strong bg-page px-2.5 text-base aria-invalid:border-bad md:h-9 md:text-[0.8125rem]"
      />
      <datalist id={`${id}-there`}>
        {there.value.map((path) => (
          <option key={path} value={path} />
        ))}
      </datalist>
    </>
  );
}

/** Which engines take the new torrents, and how one is chosen. */
function Engines(props: { draft: CategoryDraft; put: Put; targets: readonly Target[]; away: readonly string[] }) {
  const { draft, put } = props;
  const id = useId();
  const chosen = draft.targets;
  const list = useRef<HTMLUListElement>(null);
  const nameOf = (key: string) => {
    const known = props.targets.find((x) => x.target === key);
    return known?.node ? t("cat.on_node", { engine: known.engine, node: known.node }) : (known?.engine ?? key);
  };
  const others = props.targets.filter((x) => x.role === draft.mode && !chosen.includes(x.target)).map((x) => x.target);
  const move = (key: string, by: number) => {
    const next = chosen.filter((k) => k !== key);
    const to = chosen.indexOf(key) + by;
    next.splice(to, 0, key);
    put({ targets: next });
    // At an end its button is off: the other one takes the focus.
    queueMicrotask(() => {
      const row = list.current?.children[to];
      const buttons = [...(row?.querySelectorAll<HTMLButtonElement>("button") ?? [])];
      const mine = buttons[by < 0 ? 0 : 1];
      (mine?.disabled ? buttons.find((b) => !b.disabled) : mine)?.focus();
    });
  };
  const spread = spreadOf(draft);
  const reserve = reserveOf(draft.reserve);
  const fixed = chosen.length > 0 || !!reserve;
  const arrow = "flex size-11 cursor-pointer items-center justify-center text-muted hover:text-text disabled:cursor-default disabled:opacity-30 md:size-8";
  return (
    <>
      <fieldset aria-describedby={`${id}-engines`}>
        <legend class="mb-1 font-semibold">{t("cat.engines")}</legend>
        {chosen.length + others.length > 0 && (
          <ul ref={list} class="rounded-md border border-line-strong bg-page">
            {[...chosen, ...others].map((key, i) => {
              const on = i < chosen.length;
              const name = nameOf(key);
              return (
                <li key={key} class="flex items-center border-t border-line first:border-t-0">
                  <label class="flex min-h-11 min-w-0 flex-1 cursor-pointer items-center gap-2.5 px-2.5 md:min-h-8">
                    <input
                      type="checkbox"
                      checked={on}
                      onChange={() => put({ targets: on ? chosen.filter((k) => k !== key) : [...chosen, key] })}
                      class="size-4 shrink-0 accent-accent"
                    />
                    <span class="truncate">{name}</span>
                  </label>
                  {on && chosen.length > 1 && (
                    <>
                      <button type="button" aria-label={t("cat.up", { name })} disabled={i === 0} onClick={() => move(key, -1)} class={arrow}>
                        <ChevronUp size={16} aria-hidden="true" />
                      </button>
                      <button
                        type="button"
                        aria-label={t("cat.down", { name })}
                        disabled={i === chosen.length - 1}
                        onClick={() => move(key, 1)}
                        class={arrow}
                      >
                        <ChevronDown size={16} aria-hidden="true" />
                      </button>
                    </>
                  )}
                </li>
              );
            })}
          </ul>
        )}
        <p id={`${id}-engines`} class="pt-1 text-xs text-muted">
          {chosen.length
            ? t(chosen.length > 1 ? "cat.engines_order" : "cat.engines_single")
            : t(spread ? "cat.engines_all" : "cat.engines_role", { role: t(`nav.${draft.mode}`), engine: draft.mode })}
          {props.away.length > 0 && ` ${t("cat.engines_away", { count: props.away.length, nodes: props.away.join(", ") })}`}
        </p>
      </fieldset>
      <div class="grid gap-4 md:grid-cols-2 md:gap-3.5">
        <Labelled id={`${id}-spread`} label={t("cat.spread")}>
          <select
            id={`${id}-spread`}
            value={spread}
            onChange={(e) => put({ spread: e.currentTarget.value as Spread | "" })}
            class={FIELD}
          >
            {/* With engines or a reserve, there is always a choice to make. */}
            {!fixed && <option value="">{t("cat.spread_none")}</option>}
            {SPREADS.map((way) => (
              <option key={way} value={way}>
                {t(`cat.spread_${way}`)}
              </option>
            ))}
          </select>
        </Labelled>
        <Labelled id={`${id}-reserve`} label={t("cat.reserve")} wrong={reserve === null ? t("cat.reserve_wrong") : undefined}>
          <div class="flex items-center gap-2">
            <TextInput
              id={`${id}-reserve`}
              value={draft.reserve}
              onInput={(value) => put({ reserve: value })}
              invalid={reserve === null}
              describedby={`${id}-reserve-about`}
              placeholder="0"
              decimal
              class="w-full tabular-nums md:h-9"
            />
            <span class="text-muted">GiB</span>
          </div>
        </Labelled>
      </div>
      <p id={`${id}-reserve-about`} class="-mt-2 text-xs text-muted">
        {t("cat.reserve_hint")}
        {spread === "fill" && !reserve && <span class="block pt-1 text-warn">{t("cat.fill_warn")}</span>}
      </p>
    </>
  );
}
