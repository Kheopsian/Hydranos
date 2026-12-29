import { t } from "../i18n";
import { GROUPS } from "../shell/pages";
import { page } from "../state/route";

/** A page that is still to be built: v4 has it, one click away. */
export function Todo() {
  const item = GROUPS.flatMap((g) => g.items).find((i) => i.page === page.value);
  if (!item) return null;
  return (
    <div class="mx-auto flex max-w-md flex-col items-center gap-2 py-20 text-center">
      <item.icon size={28} class="text-muted" aria-hidden="true" />
      <h2 class="mt-2 text-base font-semibold">{t("todo.title", { page: t(item.label) })}</h2>
      <p class="text-muted">{t("todo.body")}</p>
      <a href={`../#${item.page}`} class="mt-2 font-semibold text-accent hover:underline">
        {t("todo.open")}
      </a>
    </div>
  );
}
