import { t } from "../../i18n";
import { mask } from "../../state/private";
import { type Action, deletes, Moved, type Ran, remove, runNow, type Workflow } from "../../state/workflows";
import { count } from "../../format";
import { Dialog, DialogButton } from "../../ui/dialog";
import { useSaving } from "../../ui/saving";
import { does } from "../../ui/workflow-words";

export function DeleteDialog({ workflow, onClose }: { workflow: Workflow; onClose: (done: boolean) => void }) {
  const { busy, failed, reason, run } = useSaving();
  return (
    <Dialog
      title={t("wf.delete_title", { name: mask.title(workflow.name) })}
      onClose={() => onClose(false)}
      footer={
        <>
          <DialogButton tone="plain" autofocus onClick={() => onClose(false)}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="danger" busy={busy.value} onClick={async () => (await run(() => remove(workflow.id))) && onClose(true)}>
            {t("wf.delete")}
          </DialogButton>
        </>
      }
    >
      <p>{t("wf.delete_body")}</p>
      {failed.value && (
        <p role="alert" class="pt-3 text-bad wrap-anywhere">
          {t("wf.not_deleted", { reason: reason.value })}
        </p>
      )}
    </Dialog>
  );
}

const forGood = (actions: readonly Action[] | null) => actions?.some((a) => deletes(a.type));
/** It acts on real torrents at once, as it does on its timer. */
export function RunDialog({ workflow, onClose }: { workflow: Workflow; onClose: (ran: Ran | null) => void }) {
  const { busy, failed, reason, run } = useSaving();
  const go = () =>
    run(async () => {
      const ran = await runNow(workflow).catch((e) => {
        throw e instanceof Moved ? new Error(t("wf.run_moved")) : e;
      });
      onClose(ran);
    });
  return (
    <Dialog
      title={t("wf.run_title", { name: mask.title(workflow.name) })}
      onClose={() => onClose(null)}
      footer={
        <>
          <DialogButton tone="plain" autofocus onClick={() => onClose(null)}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone={forGood(workflow.then) ? "danger" : "main"} busy={busy.value} onClick={() => void go()}>
            {t("wf.run")}
          </DialogButton>
        </>
      }
    >
      <p class="font-semibold wrap-anywhere">{does(workflow.then)}</p>
      <p class="pt-2">{t("wf.run_body", { n: count(workflow.cap ?? 500) })}</p>
      {forGood(workflow.then) && <p class="pt-2 text-bad">{t(workflow.then?.some((a) => a.with_files) ? "wf.run_files" : "wf.run_deletes")}</p>}
      {failed.value && (
        <p role="alert" class="pt-3 text-bad wrap-anywhere">
          {t("wf.run_failed", { reason: reason.value })}
        </p>
      )}
    </Dialog>
  );
}
