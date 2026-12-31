import { useSignal } from "@preact/signals";
import { useEffect } from "preact/hooks";
import { ApiError, heldKey, keepKey, open } from "../api/client";
import type { Rescue } from "../api/types";
import { t } from "../i18n";
import { repair, restarted } from "../state/repair";
import { Button } from "../ui/button";
import { Field } from "../ui/field";
import { Door } from "./sign-in";

/** The database does not open, so nothing else runs: what happened, and what can be done. */
export function Repair({ onBack }: { onBack: () => void }) {
  const rescue = useSignal<Rescue | null>(null);
  // Nobody can sign in without the database: the key of the config file is what the daemon takes.
  const asksKey = useSignal(!heldKey());
  const key = useSignal("");
  const doing = useSignal<"repair" | "restart" | null>(null);
  /** Where the copy of the database is, once it is converted. */
  const backup = useSignal<string | null>(null);
  const problem = useSignal("");

  const read = async () => {
    try {
      problem.value = "";
      rescue.value = await open<Rescue>("/api/store/repair");
    } catch {
      problem.value = t("sign_in.unreachable");
    }
  };
  useEffect(() => void read(), []);

  const convert = rescue.value?.needed && backup.value === null;
  const submit = async (event: Event) => {
    event.preventDefault();
    if (doing.value) return;
    if (!rescue.value) return void read();
    if (asksKey.value) keepKey(key.value.trim(), false);
    problem.value = "";
    doing.value = convert ? "repair" : "restart";
    try {
      if (convert) backup.value = await repair();
      else {
        await restarted();
        onBack();
      }
      asksKey.value = false;
    } catch (e) {
      const refused = e instanceof ApiError && e.status === 401;
      problem.value = refused
        ? asksKey.value
          ? t("repair.refused")
          : ""
        : e instanceof TypeError
          ? t("sign_in.unreachable")
          : t("nodes.not_done", { reason: e instanceof Error ? e.message : String(e) });
      if (refused) asksKey.value = true;
    } finally {
      doing.value = null;
    }
  };

  return (
    <Door>
      <form onSubmit={submit} class="flex flex-col gap-4">
        <h2 class="text-base font-semibold">{t("repair.title")}</h2>
        {rescue.value && (
          <div role="status" class="flex flex-col gap-3 text-muted wrap-anywhere">
            {backup.value !== null ? (
              <>
                <p>{t("repair.done")}</p>
                {backup.value && <p>{t("repair.backup", { path: backup.value })}</p>}
              </>
            ) : rescue.value.needed ? (
              <>
                <p>{t("repair.share")}</p>
                <p>{t("repair.safe")}</p>
                {rescue.value.hot_wal && <p class="text-warn">{t("repair.unsaved")}</p>}
                <p>{t("repair.copy_first")}</p>
              </>
            ) : (
              <>
                <p>{t("repair.other")}</p>
                <p>{t("repair.safe")}</p>
              </>
            )}
          </div>
        )}
        {rescue.value && asksKey.value && (
          <div>
            <Field label={t("account.key")} value={key.value} onInput={(v) => (key.value = v)} autocomplete="current-password" secret />
            <p class="mt-1.5 text-[0.8125rem] text-muted">{t("repair.key_hint")}</p>
          </div>
        )}
        <p role="alert" class="text-bad wrap-anywhere empty:hidden">
          {problem.value}
        </p>
        <Button type="submit" disabled={doing.value !== null}>
          {doing.value
            ? t(doing.value === "repair" ? "repair.converting" : "config.restarting")
            : !rescue.value
              ? t("common.retry")
              : convert
                ? t("repair.convert")
                : t("repair.restart")}
        </Button>
        {doing.value === "restart" && <p class="text-center text-[0.8125rem] text-muted">{t("repair.restarting_about")}</p>}
      </form>
    </Door>
  );
}
