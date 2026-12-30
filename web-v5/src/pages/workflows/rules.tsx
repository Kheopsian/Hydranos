import { FolderPlus, Plus, X } from "lucide-preact";
import { useEffect, useId, useRef } from "preact/hooks";
import { status } from "../../api/stream";
import { named, t } from "../../i18n";
import { readTrackers, trackers } from "../../state/announce";
import { categories, tags } from "../../state/labels";
import { about, canBeNone, catalogue as known, type Field, type Group, isGroup, newGroup, newRule, nextTo, put, type Rule } from "../../state/workflows";
import { TextInput } from "../../ui/text-input";
import { Amount, Fault, Pick, PICK, Suggest, type Wrongs } from "./fields";

type Catalogue = NonNullable<typeof known.value>;
const ICON = "flex size-11 shrink-0 cursor-pointer items-center justify-center rounded-md text-muted hover:text-text md:size-8";

interface Shared {
  timed: boolean;
  wrong: Wrongs;
  catalogue: Catalogue;
  /** Replaces one item of the tree, or takes it out. */
  swap: (id: number, next: Rule | Group | null) => void;
}

/** Which torrents it is about. */
export function Conditions(props: { root: Group; timed: boolean; wrong: Wrongs; catalogue: Catalogue; onChange: (root: Group) => void }) {
  const { root } = props;
  const box = useRef<HTMLDivElement>(null);
  /** What takes the focus once it is drawn. */
  const next = useRef<number | null>(null);
  useEffect(() => {
    if (next.current === null) return;
    const at = box.current?.querySelector<HTMLElement>(`[data-item="${next.current}"]`);
    next.current = null;
    (at?.querySelector<HTMLElement>("select") ?? at)?.focus();
  });
  useEffect(() => {
    if (!trackers.value) void readTrackers();
  }, []);
  const swap = (id: number, item: Rule | Group | null) => {
    if (!item) next.current = nextTo(root, id);
    // A new one was put in this group: it is the last.
    else if (isGroup(item) && item.of.length > (find(root, id)?.of.length ?? 0)) {
      const last = item.of.at(-1);
      next.current = last ? (isGroup(last) ? (last.of[0]?.id ?? last.id) : last.id) : null;
    }
    props.onChange(id === root.id && item && isGroup(item) ? item : put(root, id, item));
  };
  return (
    <div ref={box}>
      <Items group={root} {...props} swap={swap} />
    </div>
  );
}

const find = (group: Group, id: number): Group | undefined =>
  group.id === id ? group : group.of.flatMap((x) => (isGroup(x) ? (find(x, id) ?? []) : []))[0];
function Items({ group, nested, ...shared }: Shared & { group: Group; nested?: boolean }) {
  const { swap, wrong, timed } = shared;
  const id = useId();
  const add = (item: Rule | Group) => swap(group.id, { ...group, of: [...group.of, item] });
  const button = "inline-flex h-11 cursor-pointer items-center gap-1.5 rounded-md border border-line-strong px-2.5 font-semibold hover:bg-raised md:h-8";
  return (
    <div
      role="group"
      aria-label={t(`wf.${group.kind}`)}
      data-item={group.id}
      tabIndex={-1}
      class={`flex flex-col gap-2 outline-none ${nested ? "rounded-lg bg-raised p-2.5" : ""}`}
    >
      <div class="flex items-center gap-2">
        <select
          aria-label={t("wf.group_kind")}
          value={group.kind}
          aria-invalid={wrong.has(group.id)}
          aria-describedby={`${id}-wrong`}
          onChange={(e) => swap(group.id, { ...group, kind: e.currentTarget.value as Group["kind"] })}
          class={`${PICK} font-semibold`}
        >
          {(["all", "any", "none"] as const).map((kind) => (
            <option key={kind} value={kind}>
              {t(`wf.${kind}`)}
            </option>
          ))}
        </select>
        {nested && (
          <button type="button" aria-label={t("wf.remove_group")} title={t("wf.remove_group")} onClick={() => swap(group.id, null)} class={`${ICON} ml-auto`}>
            <X size={16} aria-hidden="true" />
          </button>
        )}
      </div>
      <Fault id={`${id}-wrong`} wrong={wrong.get(group.id)} hint={!group.of.length && !timed && group.kind !== "none" ? t("wf.anyone") : undefined} />
      {group.of.map((item) => (isGroup(item) ? <Items key={item.id} group={item} nested {...shared} /> : <Line key={item.id} rule={item} {...shared} />))}
      <div class="flex gap-2">
        <button type="button" onClick={() => add(newRule())} class={button}>
          <Plus size={15} aria-hidden="true" />
          {t("wf.condition")}
        </button>
        <button type="button" onClick={() => add(newGroup())} class={button}>
          <FolderPlus size={15} aria-hidden="true" />
          {t("wf.group")}
        </button>
      </div>
    </div>
  );
}

const nameOf = (field: Field) => named(`wf.field_${field.name}`, field.label);

function Line({ rule, timed, wrong, catalogue, swap }: Shared & { rule: Rule }) {
  const id = useId();
  const { fields, groups } = catalogue;
  const field = fields.find((f) => f.name === rule.field);
  const label = field ? nameOf(field) : rule.field;
  const set = (next: Partial<Rule>) => swap(rule.id, { ...rule, ...next });
  const bad = wrong.get(rule.id);
  const hint = field && named(`wf.hint_${field.name}`, "");
  const sorted = [...groups, ...new Set(fields.map((f) => f.group).filter((g) => !groups.includes(g)))];
  const described = bad || hint ? `${id}-hint` : undefined;
  // Two ways to say no would be one too many, but one that is stored stays.
  const no = useRef(false);
  no.current ||= rule.op !== "eq";
  const usual = field?.kind === "bool" && !no.current ? ["eq"] : (field?.operators ?? []);
  const ops = usual.includes(rule.op) ? usual : [...usual, rule.op];
  return (
    <div data-item={rule.id} class="border-t border-line pt-2 first:border-t-0">
      <div class="flex items-start gap-1">
        <div class="flex min-w-0 flex-1 flex-wrap items-center gap-1.5">
          <select
            aria-label={t("wf.field")}
            value={rule.field}
            onChange={(e) => {
              const to = fields.find((f) => f.name === e.currentTarget.value);
              if (to) swap(rule.id, about(rule, to));
            }}
            class={`${PICK} max-md:w-full md:w-64`}
          >
            {!field && <option value={rule.field}>{t("wf.lost", { name: rule.field })}</option>}
            {sorted.map((group) => (
              <optgroup key={group} label={named(`wf.in.${group.split(" ")[0]?.toLowerCase()}`, group)}>
                {fields
                  .filter((f) => f.group === group)
                  .map((f) => (
                    <option key={f.name} value={f.name}>
                      {nameOf(f)}
                    </option>
                  ))}
              </optgroup>
            ))}
          </select>
          {field?.arg && (
            <Suggest
              name={t("wf.tag")}
              value={rule.tag}
              options={tags.value ?? []}
              invalid={bad === "needed" && !rule.tag}
              describedby={described}
              onChange={(tag) => set({ tag })}
              class="w-40"
            />
          )}
          {ops.length > 1 ? (
            <select aria-label={t("wf.op")} value={rule.op} onChange={(e) => set({ op: e.currentTarget.value })} class={PICK}>
              {ops.map((op) => (
                <option key={op} value={op}>
                  {named(`wf.op_${op}`, op)}
                </option>
              ))}
            </select>
          ) : (
            <span class="px-1">{named(`wf.op_${ops[0]}`, ops[0] ?? "")}</span>
          )}
          <Value rule={rule} field={field} label={label} invalid={!!bad && bad !== "hold"} describedby={described} set={set} />
          {timed && <Hold rule={rule} invalid={bad === "hold"} describedby={described} set={set} />}
        </div>
        <button type="button" aria-label={t("wf.remove_named", { name: label })} title={t("wf.remove")} onClick={() => swap(rule.id, null)} class={ICON}>
          <X size={16} aria-hidden="true" />
        </button>
      </div>
      <Fault id={`${id}-hint`} wrong={bad} hint={hint || undefined} />
    </div>
  );
}

const same = (value: string) => ({ value, label: value });
/** The values a field can have, where they are known. */
function listOf(rule: Rule, field: Field | undefined) {
  if (field?.kind === "bool") return ["true", "false"].map((value) => ({ value, label: t(value === "true" ? "wf.yes" : "wf.no") }));
  // The others look for a part of a text.
  if (!["eq", "ne", "has_tag", "not_has_tag"].includes(rule.op)) return null;
  if (field?.choices) return field.choices.map((value) => ({ value, label: named(`wf.value.${value}`, value) }));
  switch (field?.choices_from) {
    case "categories":
      return categories.value?.map((c) => same(c.name));
    case "trackers":
      return trackers.value?.map((x) => ({ value: x.host, label: x.name }));
    case "engines":
      return status.value?.engines.map((e) => same(e.id));
    default:
      return null;
  }
}

function Value(props: { rule: Rule; field?: Field; label: string; invalid: boolean; describedby?: string; set: (next: Partial<Rule>) => void }) {
  const { rule, field, label, set, ...marks } = props;
  const name = t("wf.value", { name: label });
  const { kind } = field ?? {};
  if (kind === "duration" || kind === "size")
    return <Amount kind={kind} rate={rule.field.endsWith("_rate")} name={name} value={rule.value ?? ""} {...marks} onInput={(value) => set({ value })} />;
  // Not only those worn now: a rule can be about one it is to add.
  if (field?.choices_from === "tags")
    return <Suggest name={name} value={rule.value ?? ""} options={tags.value ?? []} {...marks} onChange={(value) => set({ value })} class="min-w-0 flex-1 basis-32" />;
  const list = listOf(rule, field);
  // None, or not read yet: it can still be typed.
  if (list?.length)
    return (
      <Pick
        name={name}
        value={rule.value}
        options={list}
        none={canBeNone(rule) ? t("wf.none_of_it") : undefined}
        {...marks}
        onChange={(value) => set({ value })}
        class="flex-1 basis-32"
      />
    );
  const number = kind === "number" || kind === "percent";
  return (
    <span class={`flex items-center gap-1.5 ${number ? "" : "min-w-0 flex-1 basis-40"}`}>
      <TextInput
        name={name}
        value={rule.value ?? ""}
        {...marks}
        decimal={number}
        onInput={(value) => set({ value: number ? value.trim().replace(",", ".") : value })}
        class={number ? "w-24 text-right tabular-nums" : "w-full"}
      />
      {kind === "percent" && "%"}
    </span>
  );
}

/** For how long it has to have been true. */
function Hold(props: { rule: Rule; invalid: boolean; describedby?: string; set: (next: Partial<Rule>) => void }) {
  const { rule, set } = props;
  if (!rule.hold)
    return (
      <button
        type="button"
        onClick={(e) => {
          // The field that takes its place takes the focus too.
          const line = e.currentTarget.closest("[data-item]");
          set({ hold: "d" });
          setTimeout(() => line?.querySelector<HTMLElement>("[data-hold] input")?.focus());
        }}
        class="h-11 cursor-pointer rounded-md px-2 text-muted hover:bg-page hover:text-text md:h-8"
      >
        {t("wf.hold_any")}
      </button>
    );
  return (
    <span data-hold class="flex items-center gap-1.5">
      {t("wf.hold")}
      <Amount kind="duration" name={t("wf.hold_name")} value={rule.hold} invalid={props.invalid} describedby={props.describedby} onInput={(hold) => set({ hold })} />
      <button
        type="button"
        aria-label={t("wf.hold_any")}
        title={t("wf.hold_any")}
        onClick={(e) => {
          const line = e.currentTarget.closest("[data-item]");
          set({ hold: "" });
          setTimeout(() => line?.querySelector<HTMLElement>("select")?.focus());
        }}
        class={ICON}
      >
        <X size={14} aria-hidden="true" />
      </button>
    </span>
  );
}
