import { useSignal } from "@preact/signals";
import { useId } from "preact/hooks";
import { count } from "../../../format";
import { t } from "../../../i18n";
import { countOf, type Selection, type TorrentPicks } from "../../../state/selection";
import { run } from "../../../state/tasks";
import { Dialog, DialogButton } from "../../dialog";

/** Move the files of a selection, taken when the question opened. */
export function MoveDialog(props: { picks: TorrentPicks; selection: Selection; onClose: () => void }) {
  const { selection, onClose } = props;
  const n = countOf(selection);
  const folders = selection.by === "rows" ? new Set([...selection.rows.values()].map((r) => r.folder)) : null;
  const now = folders?.size === 1 ? ([...folders][0] ?? "") : "";
  const typed = useSignal(now);
  const id = useId();
  const target = typed.value.trim();
  const ready = target !== "" && target !== now;
  const go = () => {
    if (!ready) return;
    onClose();
    const params = { location: target, allow_breaking_hardlinks: false };
    void run("location", selection, props.picks, params, target);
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
          <DialogButton tone="main" disabled={!ready} onClick={go}>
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
        <input
          id={id}
          type="text"
          autofocus
          spellcheck={false}
          autocomplete="off"
          value={typed.value}
          onInput={(e) => (typed.value = e.currentTarget.value)}
          aria-describedby={`${id}-hint`}
          class="h-11 w-full rounded-lg border border-line-strong bg-page px-3 text-base md:h-9 md:text-sm"
        />
      </form>
      <p id={`${id}-hint`} class="mt-2 text-[0.8125rem] text-muted">
        {t("move.hint")}
      </p>
    </Dialog>
  );
}
