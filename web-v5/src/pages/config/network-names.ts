import { t } from "../../i18n";

/** The first two engines have a name in each language, and the others the one they were given. */
export const nameOf = (id: string) => (id === "race" ? t("nav.race") : id === "hoard" ? t("nav.hoard") : id);
