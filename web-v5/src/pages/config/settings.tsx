import { useSignal } from "@preact/signals";
import { useId } from "preact/hooks";
import { percent } from "../../format";
import { named, t } from "../../i18n";
import { type Cardful, cards, change, type ConfigPage, draftOf, drafts, readFile, type Setting as One, unread, judged, waiting } from "../../state/config";
import { BUTTON } from "../../ui/button";
import { Card } from "../../ui/card";
import { Toggle } from "../../ui/switch";
import { TextInput } from "../../ui/text-input";
import { Pick } from "../../ui/value-fields";
import { Setting } from "./section";
import { mask } from "../../state/private";

/** Without accents or capitals. */
const plain = (text: string) => text.normalize("NFD").replace(/\p{M}/gu, "").toLowerCase();
const textOf = ({ name, about }: One) => about.text ?? name;
const nameOf = (s: One) => named(`set.${textOf(s)}`, s.name);
const hintOf = (s: One) => named(`set.${textOf(s)}_hint`, "");
const titleOf = ({ id, section }: Cardful) => (id ? named(`set.card_${id}`, id) : `[${section}]`);
const PAGE_NAMES = { race: "nav.race", hoard: "nav.hoard", general: "config.general", speedtest: "config.speedtest" } as const;

/** What gets the focus stays clear of the bar at the bottom. */
const GRID = "grid items-start gap-4 full:grid-cols-2 huge:grid-cols-3 [&_:is(input,select,button)]:scroll-mb-28";

/** The settings of one part of the daemon. */
export function Settings({ page }: { page: ConfigPage }) {
  const all = useSignal(false);
  const mine = cards.value?.filter((c) => c.page === page);
  if (!mine) return <Unread />;
  const hidden = mine.reduce((n, c) => n + c.settings.filter((s) => s.about.advanced).length, 0);
  const shown = mine.map((c) => ({ ...c, settings: c.settings.filter((s) => all.value || !s.about.advanced) })).filter((c) => c.settings.length);
  return (
    <div class="flex flex-col gap-4">
      <h2 class="sr-only">{t(PAGE_NAMES[page])}</h2>
      <div class={GRID}>
        {shown.map((c) => (
          <Group key={`${c.id} ${c.section}`} of={c} title={titleOf(c)} />
        ))}
      </div>
      {hidden > 0 && (
        <button type="button" aria-expanded={all.value} onClick={() => (all.value = !all.value)} class={`${BUTTON} self-start`}>
          {all.value ? t("config.less") : t("config.more", { count: hidden })}
        </button>
      )}
    </div>
  );
}

/** Whatever has the words that are looked for, by its texts or by its name in the file. */
export function Found({ text }: { text: string }) {
  const words = plain(text).split(/\s+/).filter(Boolean);
  if (!cards.value) return <Unread />;
  const found = cards.value.flatMap((c) => {
    const where = `${t(PAGE_NAMES[c.page])} ${titleOf(c)}`;
    const settings = c.settings.filter((s) => {
      const said = plain(`${where} ${nameOf(s)} ${hintOf(s)} ${s.id}`);
      return words.every((w) => said.includes(w));
    });
    return settings.length ? [{ ...c, settings }] : [];
  });
  const count = found.reduce((n, c) => n + c.settings.length, 0);
  return (
    <div class="flex flex-col gap-4">
      <p role="status" class="text-muted">
        {t("config.found", { count })}
      </p>
      <div class={GRID}>
        {found.map((c) => (
          <Group key={`${c.page} ${c.id} ${c.section}`} of={c} title={`${t(PAGE_NAMES[c.page])}, ${titleOf(c)}`} />
        ))}
      </div>
    </div>
  );
}

function Unread() {
  if (!unread.value) return <div aria-busy="true" class="h-80 animate-pulse rounded-xl border border-line bg-surface" />;
  return (
    <div role="alert" class="flex flex-wrap items-center gap-3 text-bad">
      {t("config.unread")}
      <button type="button" onClick={() => void readFile()} class={`${BUTTON} text-text`}>
        {t("common.retry")}
      </button>
    </div>
  );
}

function Group({ of, title }: { of: Cardful; title: string }) {
  const about = of.id && named(`set.card_${of.id}_about`, "");
  return (
    <Card label={title}>
      <h3 class="pb-2 text-base font-semibold wrap-anywhere">{title}</h3>
      {about && <p class="-mt-1 pb-2.5 text-xs text-muted">{about}</p>}
      {of.settings.map((s) => (
        <Field key={s.id} of={s} />
      ))}
    </Card>
  );
}

const shownAs = (s: One, value: One["value"]) => {
  if (typeof value === "boolean") return t(value ? "config.on" : "config.off");
  if (s.about.choices) return named(`set.${s.name}_${value}`, String(value));
  const shown = draftOf({ ...s, value });
  if (s.about.unit === "percent") return percent(Number(shown) / 100);
  return `${shown}${s.about.unit ? ` ${t(`set.unit_${s.about.unit}`)}` : ""}`;
};

function Field({ of }: { of: One }) {
  const id = useId();
  const { value, about } = of;
  const typed = drafts.value[of.id];
  const draft = typed ?? draftOf(of);
  // What is in the file is in use: only what is typed can be wrong.
  const result = typed === undefined ? { value } : judged(of, typed);
  const wrong = "wrong" in result ? result.wrong : null;
  const name = nameOf(of);
  const set = (next: string | boolean) => change(of, next);
  const said = `${id}-hint ${id}-said`;
  const note = wrong
    ? t(`config.wrong_${wrong}`, { n: (wrong === "high" ? about.most : about.least) ?? 0 })
    : !of.fixed && "value" in result && result.value !== value
      ? t("config.was", { value: (typeof value === "string" && !about.choices ? mask.hidden(value) : shownAs(of, value)) || t("config.empty") })
      : waiting.value.includes(of.id)
        ? t("config.waits")
        : "";
  return (
    <Setting
      name={name}
      hint={hintOf(of)}
      labels={id}
      note={
        <p id={`${id}-said`} class={`text-xs empty:hidden ${wrong ? "text-bad" : "text-warn"}`}>
          {note}
        </p>
      }
    >
      {of.fixed ? (
        <span class="text-right">
          <output id={id} class="font-mono text-xs wrap-anywhere">
            {mask.hidden(of.fixed)}
          </output>
          <span class="block text-xs text-muted">{t("config.list")}</span>
        </span>
      ) : typeof value === "boolean" ? (
        <Toggle on={draft === true} name={name} describedby={said} onChange={set} />
      ) : about.choices ? (
        <Pick name={name} value={String(draft)} describedby={said} options={about.choices.map((c) => ({ value: c, label: shownAs(of, c) }))} onChange={set} />
      ) : (
        <TextInput
          id={id}
          value={String(draft)}
          describedby={said}
          invalid={wrong !== null}
          decimal={typeof value === "number"}
          onInput={set}
          class={typeof value === "number" ? "w-24 text-right tabular-nums" : "w-56 max-w-full"}
        />
      )}
      {about.unit && <span class="text-muted">{t(`set.unit_${about.unit}`)}</span>}
    </Setting>
  );
}
