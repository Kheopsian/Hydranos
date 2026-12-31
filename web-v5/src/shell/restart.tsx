import { useSignal } from "@preact/signals";
import { t } from "../i18n";
import { RestartDialog } from "../pages/nodes/dialogs";
import { restarting, waiting } from "../state/config";
import { page } from "../state/route";
import { BUTTON } from "../ui/button";
import { counted } from "../ui/waiting";

/** What was saved and is not in use yet, on every page. Config says it beside what is not saved. */
export function RestartNeeded() {
  const asking = useSignal(false);
  if (page.value === "config" || !(waiting.value.length || restarting.value)) return null;
  return (
    <div class="flex flex-wrap items-center gap-x-3 gap-y-2 border-b border-line bg-raised px-4 py-2 text-[0.8125rem] wide:px-5">
      <p role="status" class="min-w-0 flex-1 basis-60 wrap-anywhere">
        {restarting.value ? `${t("config.restarting")}. ${t("config.restarting_about")}` : counted("config.waiting", waiting.value)}
      </p>
      {!restarting.value && (
        <button type="button" onClick={() => (asking.value = true)} class={BUTTON}>
          {t("config.restart")}
        </button>
      )}
      {asking.value && <RestartDialog onClose={() => (asking.value = false)} />}
    </div>
  );
}
