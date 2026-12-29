import type { Startup } from "../api/types";
import { count } from "../format";
import { type Key, t } from "../i18n";
import { Button } from "../ui/button";
import { Door } from "./sign-in";

const PHASES: Record<string, Key> = {
  loading: "startup.loading",
  connecting: "startup.connecting",
  opening_store: "startup.opening_store",
  starting_workers: "startup.starting_workers",
};

export function Starting({ startup }: { startup: Startup }) {
  const { total, restored } = startup;
  return (
    <Door>
      <div role="status">
        <h2 class="text-base font-semibold">{t("startup.title")}</h2>
        <p class="mt-1 text-muted">
          {t(PHASES[startup.phase ?? ""] ?? "startup.starting_workers")}
        </p>
      </div>
      {total > 0 && (
        <>
          <progress
            max={total}
            value={restored}
            aria-label={t("startup.title")}
            class="mt-4 h-2.5 w-full accent-accent"
          />
          <p class="mt-1 text-[0.8125rem] text-muted tabular-nums">
            {t("startup.progress", { done: count(restored), total: count(total) })}
          </p>
        </>
      )}
    </Door>
  );
}

export function Unreachable({ retry }: { retry: () => void }) {
  return (
    <Door>
      <p role="alert" class="mb-4">
        {t("sign_in.unreachable")}
      </p>
      <Button onClick={retry}>{t("common.retry")}</Button>
    </Door>
  );
}
