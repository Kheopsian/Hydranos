import { useSignal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useEffect, useId, useRef } from "preact/hooks";
import { count } from "../../format";
import { t } from "../../i18n";
import { mask } from "../../state/private";
import { full, phone } from "../../state/screen";
import {
  asksLinks,
  bodyOf,
  catalogue,
  type Doing,
  type Draft,
  draftOf,
  type Group,
  Moved,
  type Preview,
  type Ran,
  readFields,
  readPreview,
  save,
  TRIGGERS,
  type Trigger,
  type Workflow,
  workflows,
  wrongIn,
} from "../../state/workflows";
import { DialogButton } from "../../ui/dialog";
import { useSaving } from "../../ui/saving";
import { Side } from "../../ui/side";
import { TextInput } from "../../ui/text-input";
import { Actions } from "./actions";
import { RunDialog } from "./ask";
import { Amount, Fault, PICK, type Wrongs } from "../../ui/value-fields";
import { Linked } from "./linked";
import { Outcome, summary } from "./preview";
import { Conditions } from "./rules";

/** The form of a workflow: when it runs, on which torrents, and what it does to them. */
export function Editor(props: {
  subject: Workflow | null;
  onChanged: (is: boolean) => void;
  onDelete: (workflow: Workflow) => void;
  onLeave: () => void;
  onSaved: (id: string) => void;
  /** It could not be saved, and the form is closed by now. */
  onLate: (said: () => string) => void;
}) {
  const { onLeave } = props;
  const id = useId();
  /** The one that saving replaces. */
  const was = useSignal(props.subject);
  const start = useRef<Draft>(null);
  start.current ??= draftOf(props.subject);
  const draft = useSignal(start.current);
  const tried = useSignal(false);
  const { busy, failed, reason, run } = useSaving();
  const looking = useSaving();
  const seen = useSignal<{ of: string; found: Preview } | null>(null);
  const running = useSignal(false);
  const ran = useSignal<Ran | null>(null);
  const box = useRef<HTMLFormElement>(null);
  const fields = useSaving();
  const load = () => void fields.run(readFields);
  useEffect(load, []);
  const closed = useRef(false);
  useEffect(() => () => void (closed.current = true), []);

  const now = JSON.stringify(bodyOf(draft.value, was.value));
  const put = (next: Partial<Draft>) => {
    draft.value = { ...draft.value, ...next };
    failed.value = looking.failed.value = false;
    ran.value = null;
    props.onChanged(changed());
  };
  const changed = () =>
    JSON.stringify(bodyOf(draft.value, props.subject)) !== JSON.stringify(bodyOf(start.current as Draft, props.subject));

  const known = catalogue.value;
  const wrong: Wrongs = known ? wrongIn(draft.value, known.fields) : new Map();
  const shown: Wrongs = tried.value ? wrong : new Map();
  const sound = () => {
    if (!known) return false;
    if (!wrong.size) return true;
    tried.value = true;
    // Once it is marked: it may be out of sight.
    setTimeout(() => box.current?.querySelector<HTMLElement>("[aria-invalid=true]")?.focus());
    return false;
  };
  const look = async () => {
    if (!sound()) return;
    ran.value = null;
    await looking.run(async () => (seen.value = { of: now, found: await readPreview(draft.value, was.value) }));
  };
  const store = async () => {
    if (!sound()) return;
    const problem = (e: unknown) => {
      if (!(e instanceof Moved)) return e instanceof Error ? e.message : String(e);
      was.value = e.now;
      return t(e.now ? "wf.changed" : "wf.gone");
    };
    await run(async () => {
      try {
        const saved = await save(draft.value, was.value);
        if (!closed.current) props.onSaved(saved.id);
      } catch (e) {
        const why = problem(e);
        const name = draft.value.name.trim();
        if (closed.current) props.onLate(() => t("cat.late", { name: mask.title(name), reason: why }));
        throw new Error(why);
      }
    });
  };

  const d = draft.value;
  const timed = d.trigger === "schedule";
  const preview = seen.value?.of === now ? seen.value.found : null;
  const stored = was.value && workflows.value?.find((w) => w.id === was.value?.id);
  const outcome = <Outcome found={preview} busy={looking.busy.value} old={!!seen.value} onLook={() => void look()} />;
  const buttons = (
    <>
      <div role="status" class="w-full text-[0.8125rem] empty:hidden">
        {ran.value ? (
          <p class={ran.value.failed || ran.value.breaker ? "text-warn" : ""}>{ranWords(ran.value)}</p>
        ) : (
          preview && <p class={preview.breaker ? "text-bad" : ""}>{summary(preview, d.trigger)}</p>
        )}
      </div>
      {(failed.value || looking.failed.value) && (
        <p role="alert" class="w-full text-[0.8125rem] text-bad wrap-anywhere">
          {failed.value ? t("cat.not_saved", { reason: reason.value }) : t("wf.preview_failed", { reason: looking.reason.value })}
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
            {t("wf.delete")}
          </DialogButton>
        </span>
      )}
      <DialogButton tone="plain" busy={looking.busy.value || !known} onClick={() => void look()}>
        {t("wf.preview")}
      </DialogButton>
      {stored && timed && !changed() && (
        <DialogButton tone="plain" onClick={() => (running.value = true)}>
          {t("wf.run")}
        </DialogButton>
      )}
      {/* The cross does the same, and a phone has little room. */}
      {!phone.value && (
        <DialogButton tone="plain" onClick={onLeave}>
          {t("common.cancel")}
        </DialogButton>
      )}
      <DialogButton tone="main" busy={busy.value || !known} onClick={() => void store()}>
        {t("cat.save")}
      </DialogButton>
    </>
  );
  return (
    <>
      <Side form={!props.subject} roomy title={mask.title(props.subject?.name ?? "") || t("wf.new")} onClose={onLeave} footer={buttons}>
        <form
          ref={box}
          class="flex flex-col gap-5 text-[0.8125rem]"
          onSubmit={(e) => {
            e.preventDefault();
            void store();
          }}
        >
          <div>
            <label for={`${id}-name`} class="mb-1 block font-semibold">
              {t("cat.name")}
            </label>
            <TextInput
              id={`${id}-name`}
              value={d.name}
              invalid={shown.has("name")}
              describedby={`${id}-name-hint`}
              onInput={(name) => put({ name })}
              class="w-full md:h-9"
            />
            <Fault id={`${id}-name-hint`} wrong={shown.get("name")} />
            {!props.subject && <p class="pt-1 text-xs text-muted">{t("wf.starts_off")}</p>}
          </div>
          <Step n={1} title={t("wf.step_run")}>
            <When draft={d} put={put} wrong={shown} />
          </Step>
          {known ? (
            <>
              <Step n={2} title={t("wf.step_when")}>
                <Conditions root={d.when} timed={timed} wrong={shown} catalogue={known} onChange={(when: Group) => put({ when })} />
                {asksLinks(bodyOf(d, null).when) && (
                  <div class="pt-2">
                    <Linked />
                  </div>
                )}
              </Step>
              <Step n={3} title={t("wf.step_then")}>
                <Actions then={d.then} wrong={shown} onChange={(then: readonly Doing[]) => put({ then })} />
              </Step>
            </>
          ) : fields.failed.value ? (
            <p class="text-bad">
              {t("wf.no_fields")}{" "}
              <button type="button" onClick={load} class="cursor-pointer py-2 font-semibold text-accent hover:underline">
                {t("common.retry")}
              </button>
            </p>
          ) : (
            <div aria-busy="true" class="h-60 animate-pulse rounded-lg bg-raised" />
          )}
          {!full.value && known && (
            <Step n={4} title={t("wf.preview")}>
              {outcome}
            </Step>
          )}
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
      {running.value && was.value && (
        <RunDialog
          workflow={was.value}
          onClose={(done) => {
            running.value = false;
            if (!done) return;
            ran.value = done;
            seen.value = null;
          }}
        />
      )}
    </>
  );
}

const ranWords = (ran: Ran) =>
  ran.breaker
    ? t("wf.breaker")
    : [
        t("wf.ran", { count: ran.applied, n: count(ran.applied) }),
        ran.failed ? t("wf.ran_failed", { count: ran.failed, n: count(ran.failed) }) : "",
        ran.capped ? t("wf.ran_capped") : "",
      ]
        .filter(Boolean)
        .join(" ");

function Step({ n, title, children }: { n: number; title: string; children: ComponentChildren }) {
  const id = useId();
  return (
    <section aria-labelledby={id}>
      <h3 id={id} class="flex items-center gap-2.5 pb-2 text-sm font-semibold">
        <span aria-hidden="true" class="flex size-6.5 shrink-0 items-center justify-center rounded-full bg-raised text-xs">
          {n}
        </span>
        {title}
      </h3>
      <div class="md:pl-9">{children}</div>
    </section>
  );
}

function When({ draft, put, wrong }: { draft: Draft; put: (next: Partial<Draft>) => void; wrong: Wrongs }) {
  const id = useId();
  const bad = wrong.get("every") ?? wrong.get("cap");
  return (
    <>
      <div class="flex flex-wrap items-center gap-2">
        <select
          aria-label={t("wf.step_run")}
          value={draft.trigger}
          onChange={(e) => put({ trigger: e.currentTarget.value as Trigger })}
          class={`${PICK} max-md:w-full`}
        >
          {TRIGGERS.map((trigger) => (
            <option key={trigger} value={trigger}>
              {t(`wf.on_${trigger}`)}
            </option>
          ))}
        </select>
        {draft.trigger === "schedule" && (
          <>
            <span id={`${id}-every`}>{t("wf.every_label")}</span>
            <Amount
              kind="duration"
              name={t("wf.interval")}
              value={draft.every}
              invalid={wrong.has("every")}
              describedby={`${id}-hint`}
              onInput={(every) => put({ every })}
            />
            <span>{t("wf.at_most")}</span>
            <TextInput
              name={t("wf.cap")}
              value={draft.cap}
              invalid={wrong.has("cap")}
              describedby={`${id}-hint`}
              decimal
              onInput={(cap) => put({ cap: cap.trim() })}
              class="w-20 text-right tabular-nums"
            />
            <span>{t("wf.each_time")}</span>
          </>
        )}
      </div>
      <Fault id={`${id}-hint`} wrong={bad} hint={t(`wf.on_${draft.trigger}_hint`)} />
    </>
  );
}
