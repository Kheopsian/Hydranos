import { Plus, X } from "lucide-preact";
import { useEffect, useId, useRef } from "preact/hooks";
import { status } from "../../api/stream";
import { named, t } from "../../i18n";
import { categories } from "../../state/labels";
import { mask } from "../../state/private";
import { type Doing, DOINGS, newDoing, type Wrong } from "../../state/workflows";
import { Folder } from "../../ui/folder";
import { TextInput } from "../../ui/text-input";
import { Fault, Pick, PICK, type Wrongs } from "../../ui/value-fields";

/** What it does to each torrent it finds. */
export function Actions(props: { then: readonly Doing[]; wrong: Wrongs; onChange: (then: readonly Doing[]) => void }) {
  const { then, wrong, onChange } = props;
  const list = useRef<HTMLUListElement>(null);
  const add = useRef<HTMLButtonElement>(null);
  /** The place in the list that takes the focus once it is drawn. */
  const next = useRef<number | null>(null);
  useEffect(() => {
    if (next.current === null) return;
    (list.current?.children[next.current]?.querySelector<HTMLElement>("select") ?? add.current)?.focus();
    next.current = null;
  });
  return (
    <>
      <ul ref={list}>
        {then.map((doing, i) => (
          <Line
            key={doing.id}
            doing={doing}
            wrong={wrong.get(doing.id)}
            onChange={(to) => onChange(then.map((x) => (x.id === doing.id ? to : x)))}
            onRemove={() => {
              next.current = Math.min(i, then.length - 2);
              onChange(then.filter((x) => x.id !== doing.id));
            }}
          />
        ))}
      </ul>
      <Fault id="wf-then" wrong={wrong.get("then")} />
      <button
        ref={add}
        type="button"
        aria-invalid={wrong.has("then")}
        aria-describedby={wrong.has("then") ? "wf-then" : undefined}
        onClick={() => {
          next.current = then.length;
          onChange([...then, newDoing()]);
        }}
        class="mt-2 inline-flex h-11 cursor-pointer items-center gap-1.5 rounded-md border border-line-strong px-2.5 font-semibold hover:bg-raised md:h-8"
      >
        <Plus size={15} aria-hidden="true" />
        {t("wf.action")}
      </button>
    </>
  );
}

function Line({ doing, wrong, onChange, onRemove }: { doing: Doing; wrong?: Wrong; onChange: (to: Doing) => void; onRemove: () => void }) {
  const id = useId();
  const { type } = doing;
  const label = named(`wf.do_${type}`, type);
  const hint = named(`wf.do_${type}_hint`, "");
  return (
    <li class="border-t border-line py-2 first:border-t-0 first:pt-0">
      <div class="flex items-start gap-1">
        <div class="flex min-w-0 flex-1 flex-wrap items-start gap-1.5">
          <select
            aria-label={t("wf.action")}
            value={type}
            aria-invalid={wrong === "alone"}
            aria-describedby={wrong || hint ? `${id}-hint` : undefined}
            // What was given to the one before does not fit another.
            onChange={(e) => onChange({ ...newDoing(e.currentTarget.value), id: doing.id })}
            class={`${PICK} max-md:w-full md:w-64`}
          >
            {!(DOINGS as readonly string[]).includes(type) && <option value={type}>{type}</option>}
            {DOINGS.map((one) => (
              <option key={one} value={one}>
                {t(`wf.do_${one}`)}
              </option>
            ))}
          </select>
          <With id={id} doing={doing} label={label} invalid={!!wrong} set={(next) => onChange({ ...doing, ...next })} />
        </div>
        <button
          type="button"
          aria-label={t("wf.remove_named", { name: label })}
          title={t("wf.remove")}
          onClick={onRemove}
          class="flex size-11 shrink-0 cursor-pointer items-center justify-center rounded-md text-muted hover:text-text md:size-8"
        >
          <X size={16} aria-hidden="true" />
        </button>
      </div>
      <Fault id={`${id}-hint`} wrong={wrong} hint={hint || undefined} />
    </li>
  );
}

/** What an action needs to know. */
function With(props: { id: string; doing: Doing; label: string; invalid: boolean; set: (next: Partial<Doing>) => void }) {
  const { id, doing, label, invalid, set } = props;
  const marks = { name: label, invalid, describedby: `${id}-hint` };
  const grow = "flex-1 basis-40";
  const known = categories.value ?? [];
  // None, or not read yet: it can still be typed.
  const category = !known.length ? (
    <TextInput {...marks} name={t("torrent.category")} value={doing.to ?? ""} onInput={(to) => set({ to })} class={grow} />
  ) : (
    <Pick
      {...marks}
      name={t("torrent.category")}
      value={doing.to || null}
      masked={mask.category}
      options={known.map((c) => ({ value: c.name, label: mask.category(c.name) }))}
      onChange={(to) => set({ to })}
      class={grow}
    />
  );
  const links = (
    <label class="flex min-h-11 w-full cursor-pointer items-center gap-2.5 md:min-h-7">
      <input
        type="checkbox"
        checked={!!doing.allow_breaking_hardlinks}
        onChange={(e) => set({ allow_breaking_hardlinks: e.currentTarget.checked })}
        class="size-4 shrink-0 accent-accent"
      />
      {t("wf.break_links")}
    </label>
  );
  switch (doing.type) {
    case "add_tags":
    case "remove_tags":
      return <TextInput {...marks} value={doing.tags} placeholder={t("wf.tags_example")} onInput={(tags) => set({ tags })} class={grow} />;
    case "set_category":
      return category;
    case "set_location":
      return (
        <>
          <div class={`min-w-0 ${grow}`}>
            <Folder id={id} name={label} value={doing.to ?? ""} invalid={invalid} onInput={(to) => set({ to })} />
          </div>
          {links}
        </>
      );
    case "graduate": {
      const mode = known.find((c) => c.name === doing.to)?.mode;
      return (
        <>
          {category}
          <Pick
            name={t("wf.engine")}
            value={doing.engine ?? ""}
            none={t("wf.engine_any")}
            options={(status.value?.engines ?? []).filter((e) => !mode || e.role === mode).map((e) => ({ value: e.id, label: e.id }))}
            onChange={(engine) => set({ engine })}
            class={grow}
          />
          {links}
        </>
      );
    }
    case "webhook":
      return <TextInput {...marks} value={doing.url ?? ""} placeholder="https://" onInput={(url) => set({ url })} class={grow} />;
    case "add_trackers":
      return (
        <div class={`flex min-w-0 flex-col gap-1.5 ${grow}`}>
          <textarea
            aria-label={t("wf.announce_urls")}
            aria-invalid={invalid}
            aria-describedby={`${id}-hint`}
            rows={2}
            value={doing.urls}
            placeholder={t("wf.announce_urls")}
            spellcheck={false}
            onInput={(e) => set({ urls: e.currentTarget.value })}
            class="w-full rounded-md border border-line-strong bg-page px-2.5 py-1.5 text-base aria-invalid:border-bad md:text-[0.8125rem]"
          />
          <TextInput name={t("wf.announce_list")} value={doing.list_url ?? ""} placeholder={t("wf.announce_list")} onInput={(list_url) => set({ list_url })} />
        </div>
      );
    default:
      return null;
  }
}
