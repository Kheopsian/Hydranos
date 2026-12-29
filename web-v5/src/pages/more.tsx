import { ChevronRight, LogOut } from "lucide-preact";
import { signOut } from "../api/client";
import { t } from "../i18n";
import { Connection } from "../shell/connection";
import { Version } from "../shell/menu";
import { GROUPS, PHONE_TABS } from "../shell/pages";
import { linkTo } from "../state/route";

export function More() {
  return (
    <div class="flex flex-col gap-3">
      {GROUPS.map((group) => {
        const items = group.items.filter((i) => !PHONE_TABS.includes(i.page));
        if (items.length === 0) return null;
        return (
          <section key={group.label}>
            <h2 class="mb-1 text-xs font-medium text-muted">{t(group.label)}</h2>
            <ul class="overflow-hidden rounded-xl border border-line bg-surface">
              {items.map((item) => (
                <li key={item.page} class="border-line not-first:border-t">
                  <a href={linkTo(item.page)} class="flex h-12 items-center gap-3.5 px-3.5 font-semibold">
                    <item.icon size={18} class="text-muted" aria-hidden="true" />
                    <span class="flex-1">{t(item.label)}</span>
                    <ChevronRight size={16} class="text-muted" aria-hidden="true" />
                  </a>
                </li>
              ))}
            </ul>
          </section>
        );
      })}
      <div class="flex items-center justify-between gap-3">
        <Connection />
        <Version />
      </div>
      <button
        type="button"
        onClick={signOut}
        class="flex h-12 cursor-pointer items-center gap-3.5 rounded-xl border border-line bg-surface px-3.5 font-semibold text-accent"
      >
        <LogOut size={18} aria-hidden="true" />
        {t("account.sign_out")}
      </button>
    </div>
  );
}
