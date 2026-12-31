import { Menu } from "lucide-preact";
import { t } from "../i18n";
import { linkTo, page } from "../state/route";
import { HeldDot } from "./held";
import { GROUPS, type MenuItem, PHONE_TABS } from "./pages";

const items = GROUPS.flatMap((g) => g.items);
const tabs: MenuItem[] = [
  ...PHONE_TABS.map((p) => items.find((i) => i.page === p)).filter((i) => i !== undefined),
  { page: "more", label: "nav.more", icon: Menu },
];

export function TabBar() {
  // A page that lives under More lights More.
  const lit = PHONE_TABS.includes(page.value) ? page.value : "more";
  return (
    <nav
      aria-label={t("nav.main")}
      class="flex shrink-0 border-t border-line bg-menu pb-[env(safe-area-inset-bottom)] md:hidden"
    >
      {tabs.map((tab) => (
        <a
          key={tab.page}
          href={linkTo(tab.page)}
          aria-current={lit === tab.page ? "page" : undefined}
          class={`relative flex h-14 min-w-0 flex-1 flex-col items-center justify-center gap-1 text-2xs font-semibold ${
            lit === tab.page ? "text-text" : "text-muted"
          }`}
        >
          <tab.icon size={20} class={lit === tab.page ? "text-accent" : ""} aria-hidden="true" />
          <span class="max-w-full truncate px-0.5">{t(tab.page === "overview" ? "nav.overview_tab" : tab.label)}</span>
          <HeldDot page={tab.page} class="absolute top-2 left-[calc(50%+0.625rem)]" />
        </a>
      ))}
    </nav>
  );
}
