import { useSignal } from "@preact/signals";
import { useId } from "preact/hooks";
import { count } from "../../../format";
import { t } from "../../../i18n";
import { countOf, type Selection, type TorrentPicks } from "../../../state/selection";
import { run } from "../../../state/tasks";
import { Dialog, DialogButton } from "../../dialog";
import { TextInput } from "../../text-input";

/** Move the files of a selection, taken when the question opened. */
export function MoveDialog(props: { picks: TorrentPicks; selection: Selection; onClose: () => void }) {
  const { selection, onClose } = props;
  const n = countOf(selection);
  const folders = selection.by === "rows" ? new Set([...selection.rows.values()].map((r) => r.folder)) : null;
  const typed = useSignal(folders?.size === 1 ? ([...folders][0] ?? "") : "");
  const id = useId();
  const target = typed.value.trim();
  const go = () => {
    if (!target) return;
    onClose();
    void run("location", selection, props.picks, { location: target }, target);
  };
  return (
    <Dialog
      title={t("move.title", { count: n, n: count(n) })}
      onClose={onClose}
      footer={
        <>
          <DialogButton tone="plain" onClick={onClose}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="main" disabled={!target} onClick={go}>
            {t("move.go")}
          </DialogButton>
        </>
      }
    >
      <form
        onSubmit={(e) => {
          e.preventDefault();
          go();
        }}
      >
        <label for={id} class="mb-1 block text-[0.8125rem] font-semibold">
          {t("move.folder")}
        </label>
        <TextInput
          id={id}
          autofocus
          value={typed.value}
          onInput={(value) => (typed.value = value)}
          describedby={`${id}-hint`}
        />
      </form>
      <p id={`${id}-hint`} class="mt-2 text-[0.8125rem] text-muted">
        {t("move.hint")}
      </p>
    </Dialog>
  );
}
