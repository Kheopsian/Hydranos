import { useSignal } from "@preact/signals";
import { useEffect, useRef } from "preact/hooks";
import { count, moment } from "../../format";
import { t } from "../../i18n";
import { every } from "../../state/drain";
import { readLabels } from "../../state/labels";
import { asksLinks, type Deed, deeds, links, readWorkflows, turn, type Workflow, workflows, workflowsFailed } from "../../state/workflows";
import { useSaving } from "../../ui/saving";
import { Toggle } from "../../ui/switch";
import { useUnsaved } from "../../ui/unsaved";
import { DeleteDialog } from "./ask";
import { Editor } from "./editor";
import { does, runs, told } from "./words";

const BUTTON =
  "h-11 cursor-pointer rounded-lg border border-line-strong px-3 text-[0.8125rem] font-semibold hover:bg-raised md:h-8.5";

export function Workflows() {
  useEffect(() => every(readWorkflows, 15_000), []);
  useEffect(() => void readLabels(), []);
  const open = useSignal<Workflow | "new" | null>(null);
  const deleting = useSignal<Workflow | null>(null);
  /** Said on the page, as the form is closed by then. */
  const late = useSignal("");
  const page = useRef<HTMLDivElement>(null);
  const { setChanged, unlessKept, question } = useUnsaved();
  const known = workflows.value;
  const here = open.value === "new" ? "" : open.value?.id;

  const show = (subject: Workflow | "new") => {
    if (open.value && here === (subject === "new" ? "" : subject.id)) return;
    late.value = "";
    unlessKept(() => (open.value = subject));
  };
  const close = (id = here ?? "") => {
    open.value = null;
    setChanged(false);
    setTimeout(() => {
      const rows = [...(page.current?.querySelectorAll<HTMLElement>("[data-id]") ?? [])];
      (rows.find((r) => r.dataset.id === id) ?? page.current?.querySelector<HTMLElement>("[data-new]"))?.focus();
    });
  };
  return (
    <div ref={page} class="flex items-start gap-4">
      <div class={`flex min-w-0 gap-4 ${open.value ? "flex-1 flex-col lg:max-w-88 wide:max-w-92" : "flex-1 flex-col wide:flex-row wide:items-start"}`}>
        <div class="flex w-full min-w-0 flex-1 flex-col gap-3">
          <div class="flex flex-wrap items-center gap-3">
            <p class="min-w-0 flex-1 text-[0.8125rem] text-muted">
              {known && t("wf.count", { count: known.length, n: count(known.length), on: count(known.filter((w) => w.enabled).length) })}
            </p>
            <button type="button" data-new onClick={() => show("new")} class={BUTTON}>
              {t("wf.new")}
            </button>
          </div>
          {workflowsFailed.value && (
            <p role="status" class="text-[0.8125rem] text-bad">
              {t(known ? "wf.stale" : "wf.unread")}
            </p>
          )}
          {late.value && (
            <p role="alert" class="text-[0.8125rem] text-bad wrap-anywhere">
              {late.value}
            </p>
          )}
          {known ? (
            known.length ? (
              <ul class="overflow-hidden rounded-xl border border-line bg-surface">
                {known.map((w) => (
                  <Line key={w.id} workflow={w} here={here === w.id} onOpen={() => show(w)} />
                ))}
              </ul>
            ) : (
              <p class="rounded-xl border border-line bg-surface px-4 py-12 text-center text-muted">{t("wf.empty")}</p>
            )
          ) : (
            !workflowsFailed.value && <div aria-busy="true" class="h-60 animate-pulse rounded-xl border border-line bg-surface" />
          )}
          {known?.some((w) => asksLinks(w.when)) && <Linked />}
        </div>
        {deeds.value && <Deeds deeds={deeds.value} />}
      </div>
      {open.value && (
        <Editor
          key={here}
          subject={open.value === "new" ? null : open.value}
          onChanged={setChanged}
          onDelete={(w) => (deleting.value = w)}
          onLeave={() => unlessKept(close)}
          onSaved={close}
          onLate={(problem) => (late.value = problem)}
        />
      )}
      {deleting.value && (
        <DeleteDialog
          workflow={deleting.value}
          onClose={(done) => {
            deleting.value = null;
            // The question gives the focus back first.
            if (done) setTimeout(() => close(""));
          }}
        />
      )}
      {question}
    </div>
  );
}

function Line({ workflow, here, onOpen }: { workflow: Workflow; here: boolean; onOpen: () => void }) {
  const { id, name, enabled, problem } = workflow;
  const { failed, reason, run } = useSaving();
  /** Shown at once, and until the list is read again. */
  const asked = useSignal<boolean | null>(null);
  const on = asked.value ?? enabled;
  const flip = async (to: boolean) => {
    if (asked.value !== null) return;
    asked.value = to;
    await run(() => turn(id, to));
    asked.value = null;
  };
  return (
    <li class={`border-t border-line first:border-t-0 ${here ? "bg-accent/20" : ""}`}>
      <div class="flex items-center gap-2 pr-3">
        <button
          type="button"
          data-id={id}
          aria-current={here || undefined}
          onClick={onOpen}
          class="min-w-0 flex-1 cursor-pointer py-2.5 pl-4 text-left text-xs text-muted -outline-offset-2 hover:text-text"
        >
          <span class="block truncate text-sm font-semibold text-text">{name}</span>
          <span class="block truncate">{does(workflow.then)}</span>
          <span class="block truncate tabular-nums">{runs(workflow)}</span>
        </button>
        <Toggle on={on} name={t("wf.switch", { name })} onChange={(to) => void flip(to)} />
      </div>
      {problem && <p class="px-4 pb-2.5 text-xs text-bad wrap-anywhere">{t("wf.problem", { reason: problem })}</p>}
      {failed.value && (
        <p role="alert" class="px-4 pb-2.5 text-xs text-bad wrap-anywhere">
          {t("cat.not_saved", { reason: reason.value })}
        </p>
      )}
    </li>
  );
}

/** Rules on hardlinks see only the torrents whose files were looked at. */
export function Linked() {
  const known = links.value;
  if (!known?.catalogue) return null;
  const { catalogue, measured, data_missing: gone, partly_missing: partly } = known;
  return (
    <p class="text-xs text-muted">
      {measured >= catalogue ? t("wf.links_all") : t("wf.links", { n: count(measured), total: count(catalogue) })}
      {gone > 0 && ` ${t("wf.links_gone", { count: gone, n: count(gone) })}`}
      {partly > 0 && ` ${t("wf.links_partly", { count: partly, n: count(partly) })}`}
    </p>
  );
}

const FIRST = 12;
/** What was done in the last 7 days. */
function Deeds({ deeds }: { deeds: readonly Deed[] }) {
  const refused = useSignal(false);
  const most = useSignal(FIRST);
  const failed = deeds.filter((d) => d.outcome === "failed");
  const only = refused.value && failed.length > 0;
  const shown = only ? failed : deeds;
  return (
    <section class="w-full min-w-0 flex-1 overflow-hidden rounded-xl border border-line bg-surface text-[0.8125rem]">
      <header class="flex min-h-11 items-center gap-2 px-4">
        <h2 class="flex-1 text-sm font-semibold">{t("wf.recent")}</h2>
        {failed.length > 0 ? (
          <button
            type="button"
            aria-pressed={only}
            onClick={() => (refused.value = !only)}
            class="h-11 cursor-pointer rounded-md px-2 text-bad hover:bg-raised aria-pressed:bg-raised aria-pressed:font-semibold md:h-7"
          >
            {t("wf.failed_n", { count: failed.length, n: count(failed.length) })}
          </button>
        ) : (
          deeds.length > 0 && <span class="text-muted">{t("wf.failed_none")}</span>
        )}
      </header>
      {shown.length ? (
        <ul>
          {shown.slice(0, most.value).map((d) => (
            <li key={`${d.at}${d.info_hash}${d.action}${d.workflow_name}`} class="border-t border-line px-4 py-2">
              <p class="flex gap-3">
                <span class="min-w-0 flex-1 truncate" title={d.torrent_name}>
                  {d.torrent_name || d.workflow_name}
                </span>
                <span class="shrink-0 text-xs leading-5 text-muted tabular-nums">{moment(d.at)}</span>
              </p>
              <p class={`text-xs wrap-anywhere ${d.outcome === "failed" ? "text-bad" : "text-muted"}`}>
                {told(d)}
                {d.torrent_name && <span class="block truncate text-muted">{d.workflow_name}</span>}
              </p>
            </li>
          ))}
        </ul>
      ) : (
        <p class="border-t border-line px-4 py-8 text-center text-muted">{t("wf.recent_none")}</p>
      )}
      {shown.length > most.value && (
        <button
          type="button"
          onClick={() => (most.value += 50)}
          class="h-11 w-full cursor-pointer border-t border-line font-semibold text-accent -outline-offset-2 hover:bg-raised"
        >
          {t("wf.more")}
        </button>
      )}
    </section>
  );
}
