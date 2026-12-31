import { useSignal } from "@preact/signals";
import { useEffect, useRef } from "preact/hooks";
import { t } from "../i18n";
import { holdPage } from "../state/route";
import { Dialog, DialogButton } from "./dialog";

/** Asks before something typed is lost, by what is done here or by leaving the page. */
export function useUnsaved() {
  /** What was asked for while something was not saved. */
  const next = useSignal<{ go: () => void } | null>(null);
  const changed = useRef(false);
  /** At once, or once the user lets go of what is typed. */
  const unlessKept = (go: () => void) => {
    if (changed.current) next.value = { go };
    else go();
  };
  const setChanged = (is: boolean) => {
    changed.current = is;
    holdPage(is ? unlessKept : null);
  };
  useEffect(() => () => holdPage(null), []);
  const question = next.value && (
    <Dialog
      title={t("cat.discard_title")}
      onClose={() => (next.value = null)}
      footer={
        <>
          <DialogButton tone="plain" autofocus onClick={() => (next.value = null)}>
            {t("cat.keep_editing")}
          </DialogButton>
          <DialogButton
            tone="danger"
            onClick={() => {
              const go = next.value?.go;
              setChanged(false);
              next.value = null;
              go?.();
            }}
          >
            {t("cat.discard")}
          </DialogButton>
        </>
      }
    >
      <p>{t("cat.discard_body")}</p>
    </Dialog>
  );
  return { setChanged, unlessKept, question };
}
