import { useSignal } from "@preact/signals";
import { TriangleAlert } from "lucide-preact";
import { count } from "../../../format";
import { t } from "../../../i18n";
import { mask } from "../../../state/private";
import { countOf, type Selection, type TorrentPicks } from "../../../state/selection";
import { run } from "../../../state/tasks";
import { Dialog, DialogButton } from "../../dialog";

/** Remove a selection, taken when the question opened. Keeping the files is the default. */
export function RemoveDialog(props: {
  picks: TorrentPicks;
  selection: Selection;
  onClose: () => void;
}) {
  const { selection, onClose } = props;
  const files = useSignal(false);
  const n = countOf(selection);
  const one = selection.by === "rows" && n === 1 ? [...selection.rows.values()][0] : undefined;
  const go = () => {
    // Closed first: once it is sent, Cancel is on the task, not here.
    onClose();
    void run("remove", selection, props.picks, { delete_files: files.value });
  };
  const choice = (deletes: boolean) => {
    const on = files.value === deletes;
    return (
      <label
        class={`flex cursor-pointer gap-3 rounded-xl border p-3.5 ${on ? "border-accent bg-accent/20" : "border-line-strong"}`}
      >
        <input
          type="radio"
          name="files"
          checked={on}
          onChange={() => (files.value = deletes)}
          class="mt-0.5 size-4 shrink-0 accent-accent"
        />
        <span>
          <span class={`block font-semibold ${deletes ? "text-bad" : ""}`}>
            {t(deletes ? "remove.delete" : "remove.keep", { count: n })}
          </span>
          <span class="block text-[0.8125rem] text-muted">
            {t(deletes ? "remove.delete_hint" : "remove.keep_hint", { count: n })}
          </span>
        </span>
      </label>
    );
  };
  return (
    <Dialog
      title={one ? t("remove.title_named", { name: mask.name(one.name) }) : t("remove.title", { count: n, n: count(n) })}
      onClose={onClose}
      footer={
        <>
          <DialogButton tone="plain" autofocus onClick={onClose}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone={files.value ? "danger" : "main"} onClick={go}>
            {t(files.value ? "remove.go_delete" : "remove.go_keep", { n: count(n) })}
          </DialogButton>
        </>
      }
    >
      <fieldset class="flex flex-col gap-3">
        <legend class="sr-only">{t("remove.files")}</legend>
        {choice(false)}
        {choice(true)}
      </fieldset>
      {files.value && (
        <p class="mt-4 flex items-center gap-2 text-[0.8125rem] font-semibold">
          <TriangleAlert size={16} class="shrink-0 text-bad" aria-hidden="true" />
          {t("remove.warning")}
        </p>
      )}
    </Dialog>
  );
}
