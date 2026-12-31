import { t } from "../../i18n";
import { problemOf } from "../../state/nodes";

/** Why a node does not answer, and what to do about it. */
export function problemWords(error: string | undefined): string {
  const known = problemOf(error ?? "");
  return known ? t(`nodes.problem_${known}`) : t("nodes.problem_else", { reason: error || t("nodes.no_reason") });
}
