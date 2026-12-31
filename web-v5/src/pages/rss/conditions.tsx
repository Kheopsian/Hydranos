import { X } from "lucide-preact";
import { useId } from "preact/hooks";
import { named, t } from "../../i18n";
import { aboutField, AGE_UNITS, FIELDS, kindOf, newTest, NUMBER_OPS, type Test, TEXT_OPS } from "../../state/rss-rules";
import type { Group } from "../../state/tree";
import { ConditionTree, ICON } from "../../ui/condition-tree";
import { TextInput } from "../../ui/text-input";
import { Amount, Fault, PICK, type Wrongs } from "../../ui/value-fields";

/** What an article has to be, beside its title. */
export function Conditions({ root, wrong, onChange }: { root: Group<Test>; wrong: Wrongs; onChange: (root: Group<Test>) => void }) {
  return (
    <ConditionTree
      root={root}
      kinds={["all", "any"]}
      wrong={wrong}
      newLine={newTest}
      line={(test, put) => <Line test={test} wrong={wrong} put={put} />}
      onChange={onChange}
    />
  );
}

function Line({ test, wrong, put }: { test: Test; wrong: Wrongs; put: (next: Test | null) => void }) {
  const id = useId();
  const { field, op, value, value2 } = test;
  const kind = kindOf(field);
  const label = named(`rss.field_${field}`, field);
  const bad = wrong.get(test.id);
  const hint = [named(`rss.hint_${field}`, ""), /contains$/.test(op) && t("rss.contains_hint")].filter(Boolean).join(" ") || undefined;
  const marks = { invalid: !!bad, describedby: bad || hint ? `${id}-hint` : undefined };
  const set = (next: Partial<Test>) => put({ ...test, ...next });
  const end = (name: string, value: string, onInput: (value: string) => void) =>
    kind === "text" ? (
      <TextInput name={name} value={value} {...marks} onInput={onInput} class="min-w-0 flex-1 basis-40" />
    ) : (
      <Amount kind={kind} units={kind === "duration" ? AGE_UNITS : undefined} name={name} value={value} {...marks} onInput={onInput} />
    );
  return (
    <>
      <div class="flex items-start gap-1">
        <div class="flex min-w-0 flex-1 flex-wrap items-center gap-1.5">
          <select aria-label={t("wf.field")} value={field} onChange={(e) => put(aboutField(test, e.currentTarget.value))} class={`${PICK} md:w-36`}>
            {FIELDS.map((f) => (
              <option key={f} value={f}>
                {t(`rss.field_${f}`)}
              </option>
            ))}
          </select>
          <select aria-label={t("wf.op")} value={op} onChange={(e) => set({ op: e.currentTarget.value })} class={PICK}>
            {(kind === "text" ? TEXT_OPS : NUMBER_OPS).map((o) => (
              <option key={o} value={o}>
                {t(`rss.op_${o}`)}
              </option>
            ))}
          </select>
          {end(t("wf.value", { name: label }), value, (value) => set({ value }))}
          {op === "between" && (
            <>
              <span>{t("rss.and")}</span>
              {end(t("rss.value2", { name: label }), value2, (value2) => set({ value2 }))}
            </>
          )}
        </div>
        <button type="button" aria-label={t("wf.remove_named", { name: label })} title={t("wf.remove")} onClick={() => put(null)} class={ICON}>
          <X size={16} aria-hidden="true" />
        </button>
      </div>
      <Fault id={`${id}-hint`} wrong={bad} hint={hint} />
    </>
  );
}
