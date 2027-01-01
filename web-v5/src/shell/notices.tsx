import { api } from "../api/client";
import { usePolled } from "../api/poll";
import { t } from "../i18n";
import { acknowledge, KNOWN, type Notice, unseen } from "../state/notices";
import { mask } from "../state/private";
import { arrived } from "../state/settings";
import { BUTTON } from "../ui/button";
import { useSaving } from "../ui/saving";

/** On every page until someone has read them. Which ones were is known once the settings are. */
export function Notices() {
  const { data } = usePolled(() => api<Notice[]>("/api/notices"), 10 * 60_000).value;
  const { failed, reason, run } = useSaving();
  if (!data || !arrived.value) return null;
  return (
    <>
      {unseen(data).map((n) => {
        const known = KNOWN[n.id];
        return (
          <div key={n.id} class="flex flex-wrap items-center gap-x-3 gap-y-2 border-b border-line bg-raised px-4 py-2 text-[0.8125rem] wide:px-5">
            <div role="status" class="min-w-0 flex-1 basis-60 wrap-anywhere">
              <p class="font-semibold">{known ? t(known.title) : mask.text(n.title)}</p>
              <p class="text-muted">{known ? t(known.body) : mask.text(n.body)}</p>
              {failed.value && <p class="text-bad">{t("nodes.not_done", { reason: reason.value })}</p>}
            </div>
            <button type="button" onClick={() => void run(() => acknowledge(n.id))} class={BUTTON}>
              {t("notice.got_it")}
            </button>
          </div>
        );
      })}
    </>
  );
}
