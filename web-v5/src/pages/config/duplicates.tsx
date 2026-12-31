import { useSignal } from "@preact/signals";
import { useEffect, useId } from "preact/hooks";
import { count } from "../../format";
import { t } from "../../i18n";
import { canReserve, duplicates, type Duplicates as Known, METHODS, readDuplicates, readReserving, reserving, setMethod, setReserving } from "../../state/duplicates";
import { useSaving } from "../../ui/saving";
import { Switch } from "../../ui/switch";
import { PICK } from "../../ui/value-fields";
import { Section, Setting } from "./section";

const AGAIN_MS = 3000;

export function Duplicates() {
  const id = useId();
  const unread = useSignal(false);
  const { busy, failed, reason, run } = useSaving();
  useEffect(() => {
    let again: ReturnType<typeof setTimeout> | undefined;
    let left = false;
    const read = async () => {
      if (!document.hidden && !busy.value)
        try {
          await Promise.all([readDuplicates(), reserving.value === null && readReserving()]);
          unread.value = false;
        } catch {
          unread.value = true;
        }
      // Until the count is over.
      if (!left && (unread.value || !duplicates.value || duplicates.value.counting)) again = setTimeout(read, AGAIN_MS);
    };
    void read();
    return () => {
      left = true;
      clearTimeout(again);
    };
  }, []);
  const now = duplicates.value;
  return (
    <Section id="duplicates" title={t("dup.title")}>
      {unread.value && (
        <p role="alert" class="pb-2 text-bad">
          {t("dup.unread")}
        </p>
      )}
      <p role="status" class="pb-2 text-muted empty:hidden">
        {now ? summary(now) : unread.value ? "" : t("dup.counting")}
      </p>
      {now && (
        <Setting name={t("dup.when")} hint={t(`dup.${now.method}_hint`)} labels={id}>
          <select
            id={id}
            aria-describedby={`${id}-hint`}
            value={now.method}
            onChange={async (e) => {
              const box = e.currentTarget;
              // Not taken, it goes back to what is in use.
              if (!(await run(() => setMethod(box.value as Known["method"])))) box.value = duplicates.value?.method ?? "";
            }}
            class={PICK}
          >
            {METHODS.map((m) => (
              <option key={m} value={m}>
                {t(`dup.${m}`)}
              </option>
            ))}
          </select>
        </Setting>
      )}
      <div class="border-t border-line">
        <Switch
          label={t("dup.reserve")}
          hint={t(canReserve.value ? "dup.reserve_hint" : "dup.reserve_not_here")}
          on={canReserve.value && reserving.value === true}
          disabled={!canReserve.value || reserving.value === null}
          onChange={(on) => void run(() => setReserving(on))}
        />
      </div>
      <p role="alert" class="pt-2 text-bad wrap-anywhere empty:hidden">
        {failed.value ? t("ip.failed", { reason: reason.value }) : ""}
      </p>
    </Section>
  );
}

function summary({ found, counting }: Known): string {
  if (!found) return t("dup.counting");
  if (!found.groups) return t("dup.none");
  return [
    t("dup.found", { count: found.groups, n: count(found.groups), torrents: count(found.torrents) }),
    found.sharing > 0 && t("dup.sharing", { count: found.sharing, n: count(found.sharing) }),
    found.apart > 0 && t("dup.apart", { count: found.apart, n: count(found.apart) }),
    found.unmeasured > 0 && t("dup.unmeasured", { count: found.unmeasured, n: count(found.unmeasured) }),
    counting && t("dup.counting"),
  ]
    .filter(Boolean)
    .join(" ");
}
