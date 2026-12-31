import { useSignal } from "@preact/signals";
import { t } from "../../i18n";
import { resetFile, restart } from "../../state/config";
import { BUTTON } from "../../ui/button";
import { Card } from "../../ui/card";
import { Dialog, DialogButton } from "../../ui/dialog";
import { useSaving } from "../../ui/saving";
import { discard, reread } from "./parts";
import { Setting } from "./section";
import { mask } from "../../state/private";

/** Every setting back to what a new install has. */
export function Reset() {
  const asking = useSignal(false);
  const backup = useSignal("");
  const { busy, failed, reason, run } = useSaving();
  const leave = () => !busy.value && (asking.value = false);
  const go = async () => {
    const done = await run(async () => {
      // Done once, when only the restart failed.
      if (!backup.value) {
        backup.value = await resetFile();
        // What is typed was about the settings of before.
        discard();
        await reread();
      }
      await restart();
    });
    if (done) asking.value = false;
  };
  return (
    <Card label={t("config.reset")}>
      <Setting first name={t("config.reset")} hint={backup.value ? t("config.reset_done", { path: mask.folder(backup.value) }) : t("config.reset_hint")}>
        <button
          type="button"
          onClick={() => {
            backup.value = "";
            failed.value = false;
            asking.value = true;
          }}
          class={`${BUTTON} text-bad`}
        >
          {t("config.reset_open")}
        </button>
      </Setting>
      {asking.value && (
        <Dialog
          title={t("config.reset_title")}
          onClose={leave}
          footer={
            <>
              <DialogButton tone="plain" autofocus onClick={leave}>
                {t("common.cancel")}
              </DialogButton>
              <DialogButton tone="danger" busy={busy.value} onClick={go}>
                {t("config.reset_go")}
              </DialogButton>
            </>
          }
        >
          <div class="flex flex-col gap-2.5">
            <p>{t("config.reset_all")}</p>
            <p>{t("config.reset_kept")}</p>
            <p class="font-semibold">{t("config.reset_network")}</p>
            {failed.value && (
              <p role="alert" class="text-bad wrap-anywhere">
                {t(backup.value ? "config.not_restarted" : "config.not_reset", { reason: reason.value })}
              </p>
            )}
          </div>
        </Dialog>
      )}
    </Card>
  );
}
