import { useSignal } from "@preact/signals";
import { t } from "../../i18n";
import { deleteCategory } from "../../state/categories";
import { categories } from "../../state/labels";
import { mask } from "../../state/private";
import { Dialog, DialogButton } from "../../ui/dialog";

/** Delete a category, or a label that has none any more. */
export function DeleteDialog({ name, onClose }: { name: string; onClose: (done: boolean) => void }) {
  const busy = useSignal(false);
  const failed = useSignal("");
  const known = categories.value ?? [];
  const real = known.some((c) => c.name === name);
  const senders = known.filter((c) => c.graduate_to === name && c.name !== name).map((c) => c.name);
  const go = async () => {
    busy.value = true;
    failed.value = "";
    try {
      await deleteCategory(name);
      onClose(true);
    } catch (e) {
      failed.value = e instanceof Error ? e.message : String(e);
      busy.value = false;
    }
  };
  return (
    <Dialog
      title={t(real ? "cat.delete_title" : "cat.delete_label_title", { name: mask.category(name) })}
      onClose={() => onClose(false)}
      footer={
        <>
          <DialogButton tone="plain" autofocus onClick={() => onClose(false)}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="danger" busy={busy.value} onClick={() => void go()}>
            {t(real ? "cat.delete" : "cat.delete_label")}
          </DialogButton>
        </>
      }
    >
      <div class="flex flex-col gap-2 text-[0.8125rem]">
        <p>{t("cat.delete_body")}</p>
        {senders.length > 0 && (
          <p class="text-warn">{t("cat.delete_senders", { count: senders.length, names: senders.map(mask.category).join(", ") })}</p>
        )}
        {real && <p class="text-muted">{t("cat.delete_rules")}</p>}
        {failed.value && (
          <p role="alert" class="text-bad wrap-anywhere">
            {t("cat.not_deleted", { reason: failed.value })}
          </p>
        )}
      </div>
    </Dialog>
  );
}
