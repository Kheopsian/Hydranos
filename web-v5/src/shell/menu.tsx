import { CircleUser, LogOut } from "lucide-preact";
import { signOut } from "../api/client";
import { status } from "../api/stream";
import { shortCount } from "../format";
import { t } from "../i18n";
import { byRole } from "../state/roles";
import { linkTo, type Page, page } from "../state/route";
import logo from "../ui/logo.svg";
import { HeldDot } from "./held";
import { Connection, Dot, enginesState, useUpdate } from "./connection";
import { GROUPS, type MenuItem } from "./pages";

function NavLink({ item, count }: { item: MenuItem; count?: number }) {
  const here = page.value === item.page;
  const label = t(item.label);
  return (
    <a
      href={linkTo(item.page)}
      aria-current={here ? "page" : undefined}
      title={label}
      class={`relative flex h-8 items-center justify-center gap-2.5 rounded-lg wide:justify-start wide:px-2.5 ${
        here ? "bg-raised font-semibold text-text" : "font-medium text-muted hover:text-text"
      }`}
    >
      <item.icon size={16} class={here ? "text-accent" : ""} aria-hidden="true" />
      <span class="min-w-0 truncate max-wide:sr-only wide:flex-1">{label}</span>
      <HeldDot page={item.page} class="max-wide:absolute max-wide:top-1 max-wide:right-1" />
      {count !== undefined && (
        <span class="hidden text-xs text-muted tabular-nums wide:inline">{shortCount(count)}</span>
      )}
    </a>
  );
}

export function Version() {
  const update = useUpdate().value.data;
  const version = status.value?.version;
  if (!version) return null;
  return (
    <a
      href={linkTo("changelog")}
      title={
        update?.update_available
          ? t("account.update", { version: update.latest ?? "" })
          : t("account.version", { version })
      }
      class="flex min-h-6 flex-wrap items-center justify-center gap-x-1.5 text-2xs text-muted hover:text-text wide:justify-start wide:text-xs"
    >
      v{version}
      {update?.update_available && (
        <span class="rounded-full bg-accent px-1.5 text-2xs font-semibold text-on-accent">
          <span class="wide:hidden" aria-label={t("account.update_short")}>
            ↑
          </span>
          <span class="hidden wide:inline">{t("account.update_short")}</span>
        </span>
      )}
    </a>
  );
}

export function SideMenu() {
  const roles = status.value && byRole(status.value.engines);
  const counts: Partial<Record<Page, number>> = roles
    ? { race: roles.race.torrents, hoard: roles.hoard.torrents }
    : {};
  const engines = enginesState();
  return (
    <div class="hidden w-16 shrink-0 flex-col overflow-x-hidden overflow-y-auto border-r border-line bg-menu px-3 [scrollbar-width:none] py-3 md:flex wide:w-56 wide:py-3.5">
      <div class="mb-1.5 flex flex-col items-center gap-1 wide:h-10 wide:flex-row wide:gap-2.5 wide:px-1.5">
        <img src={logo} alt="" class="size-9 object-contain" />
        <div class="flex flex-col items-center wide:items-start">
          <span class="hidden text-lg leading-6 font-bold wide:block">{t("app.name")}</span>
          <Version />
        </div>
      </div>

      <nav aria-label={t("nav.main")} class="flex flex-col">
        {GROUPS.map((group, i) => (
          <div
            key={group.label}
            class={`flex flex-col gap-0.5 py-1 wide:gap-0 wide:border-0 wide:py-0 wide:pt-1.5 ${i ? "border-t border-line" : ""}`}
          >
            <h2 class="hidden h-6 items-center px-2.5 text-xs font-medium text-muted wide:flex">
              {t(group.label)}
            </h2>
            {group.items.map((item) => (
              <NavLink key={item.page} item={item} count={counts[item.page]} />
            ))}
          </div>
        ))}
      </nav>

      <div class="mt-auto pt-3">
        <div class="hidden border-t border-line pt-2 wide:block">
          <Connection />
        </div>
        <button
          type="button"
          onClick={signOut}
          aria-label={t("account.sign_out")}
          title={[t("account.sign_out"), engines?.text].filter(Boolean).join(" · ")}
          class="relative flex h-8 w-full cursor-pointer items-center justify-center gap-2 rounded-lg text-muted hover:text-text wide:justify-start wide:px-2.5"
        >
          <CircleUser size={18} class="wide:hidden" aria-hidden="true" />
          {engines && <Dot ok={engines.ok} class="absolute right-1.5 bottom-1 wide:hidden" />}
          <LogOut size={16} class="hidden wide:block" aria-hidden="true" />
          <span class="hidden text-xs font-semibold text-accent wide:inline">
            {t("account.sign_out")}
          </span>
        </button>
      </div>
    </div>
  );
}
