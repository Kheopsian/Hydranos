import { useSignal } from "@preact/signals";
import { Ban } from "lucide-preact";
import { count } from "../../../format";
import { t } from "../../../i18n";
import { held, toggled } from "../../../state/filters";
import type { TorrentList } from "../../../state/list";
import { isPrivate } from "../../../state/private";
import { MarkIcon } from "../mark";
import type { Choice, Group } from "./groups";
import { TextInput } from "../../text-input";

function Line({ list, choice }: { list: TorrentList; choice: Choice }) {
  const { field, value, name } = choice;
  const filters = list.filters.value;
  const now = value ? held(filters, field, value) : filters.some((f) => f.field === field) ? undefined : "in";
  const press = (not?: boolean) =>
    list.filterBy(
      value ? toggled(filters, { field, value, not }) : filters.filter((f) => f.field !== field),
    );
  return (
    <li
      class={`group flex h-11 items-center rounded-md wide:h-6.5 md:h-8 ${now === "in" ? "bg-raised" : "hover:bg-raised/50"}`}
    >
      <button
        type="button"
        aria-pressed={now === "in"}
        title={name}
        onClick={() => press()}
        class={`flex h-full min-w-0 flex-1 cursor-pointer items-center gap-2 rounded-md px-2 text-left ${now === "in" ? "font-semibold text-text" : "text-muted group-hover:text-text"}`}
      >
        {choice.mark && <MarkIcon mark={choice.mark} size={14} />}
        <span class={`truncate ${now === "out" ? "line-through" : ""}`}>{name}</span>
      </button>
      {/* The daemon has no way to leave out a state. */}
      {field !== "state" && (
        <button
          type="button"
          aria-pressed={now === "out"}
          aria-label={t("filter.leave_out", { name })}
          title={t("filter.leave_out", { name })}
          onClick={() => press(true)}
          class={`flex h-full w-11 shrink-0 cursor-pointer items-center justify-center rounded-md hover:text-text focus-visible:opacity-100 md:w-6 ${now === "out" ? "text-bad" : "text-muted group-hover:opacity-100 pointer-fine:opacity-0"}`}
        >
          <Ban size={13} aria-hidden="true" />
        </button>
      )}
      <span class="shrink-0 pr-2 text-xs text-muted tabular-nums">
        {choice.count !== null && count(choice.count)}
      </span>
    </li>
  );
}

/** Values shown before "Show all": a library can have hundreds of trackers. */
const FEW = 8;
/** From this many on, the list has a box to find one. */
const MANY = 20;

export function Choices({ list, group, whole }: { list: TorrentList; group: Group; whole?: boolean }) {
  const open = useSignal(false);
  const find = useSignal("");
  const { choices } = group;
  const all = whole || open.value;
  const wanted = find.value.trim().toLowerCase();
  const found = all && wanted ? choices.filter((c) => (isPrivate.value ? `${c.name}\n${c.value}` : c.name).toLowerCase().includes(wanted)) : choices;
  // One that is on never hides behind "Show all".
  const shown = all
    ? found
    : choices.filter((c, i) => i < FEW || held(list.filters.value, c.field, c.value));
  return (
    <>
      {all && choices.length >= MANY && (
        <TextInput
          type="search"
          name={t("filter.find")}
          placeholder={t("filter.find")}
          value={find.value}
          onInput={(value) => (find.value = value)}
          class="mb-1 w-full"
        />
      )}
      <ul class="text-[0.8125rem]">
        {shown.map((c) => (
          <Line key={`${c.field} ${c.value}`} list={list} choice={c} />
        ))}
      </ul>
      {!whole && choices.length > FEW && (
        <button
          type="button"
          aria-expanded={open.value}
          onClick={() => {
            open.value = !open.value;
            find.value = "";
          }}
          class="h-11 cursor-pointer px-2 text-xs font-semibold text-accent hover:underline md:h-7"
        >
          {open.value ? t("filter.less") : t("filter.more", { n: count(choices.length) })}
        </button>
      )}
    </>
  );
}

export function Groups({ list, groups }: { list: TorrentList; groups: Group[] }) {
  return (
    <>
      {groups.map((g) => (
        <section key={g.id} aria-label={t(g.label)}>
          <h2 class="mb-1 px-2 text-sm font-semibold md:text-xs">{t(g.label)}</h2>
          <Choices list={list} group={g} />
        </section>
      ))}
    </>
  );
}
