import { useSignal } from "@preact/signals";
import { count, moment } from "../../format";
import { t } from "../../i18n";
import { isPrivate, mask } from "../../state/private";
import { feedName, splitPath } from "../../state/rss";
import { feedPath, type RssRule, testsIn, turnRule } from "../../state/rss-rules";
import { useSaving } from "../../ui/saving";
import { Toggle } from "../../ui/switch";

/** What takes articles by itself, the first that matches first. */
export function Rules({ rules, here, onOpen }: { rules: readonly RssRule[]; here: string | null; onOpen: (rule: RssRule) => void }) {
  if (!rules.length) return <p class="rounded-xl border border-line bg-surface px-4 py-12 text-center text-muted">{t("rss.no_rule")}</p>;
  return (
    <ul class="overflow-hidden rounded-xl border border-line bg-surface">
      {rules.map((rule) => (
        <Line key={rule.name} rule={rule} here={here === rule.name} onOpen={() => onOpen(rule)} />
      ))}
    </ul>
  );
}

/** "Title: debian · 2 conditions" */
function takes({ mustContain, mustNotContain, episodeFilter, conditions }: RssRule): string {
  const tests = testsIn(conditions);
  return [
    mustContain ? t("rss.takes_title", { text: mask.hidden(mustContain) }) : t("rss.takes_any"),
    mustNotContain && t("rss.takes_not", { text: mask.hidden(mustNotContain) }),
    episodeFilter && t("rss.takes_episodes", { text: mask.hidden(episodeFilter) }),
    tests > 0 && t("rss.takes_tests", { count: tests, n: count(tests) }),
  ]
    .filter(Boolean)
    .join(" · ");
}

function Line({ rule, here, onOpen }: { rule: RssRule; here: boolean; onOpen: () => void }) {
  const { name, enabled, affectedFeeds, assignedCategory, lastMatch } = rule;
  const { failed, reason, run } = useSaving();
  /** Shown at once, and until the list is read again. */
  const asked = useSignal<boolean | null>(null);
  const flip = async (to: boolean) => {
    if (asked.value !== null) return;
    asked.value = to;
    await run(() => turnRule(name, to));
    asked.value = null;
  };
  const from = affectedFeeds.flatMap((url) => feedPath(url) ?? []).map((path) => (isPrivate.value ? feedName(path) : splitPath(path).name));
  const last = lastMatch ? Date.parse(lastMatch) / 1000 : 0;
  return (
    <li class={`border-t border-line first:border-t-0 ${here ? "bg-accent/20" : ""}`}>
      <div class="flex items-center gap-2 pr-3">
        <button
          type="button"
          data-rule={name}
          aria-current={here || undefined}
          onClick={onOpen}
          class="min-w-0 flex-1 cursor-pointer py-2.5 pl-4 text-left text-xs text-muted -outline-offset-2 hover:text-text"
        >
          <span class="block truncate text-sm font-semibold text-text">{mask.title(name)}</span>
          <span class="block truncate">{takes(rule)}</span>
          {from.length ? (
            <span class="block truncate">{assignedCategory ? t("rss.from_to", { feeds: from.join(", "), category: mask.category(assignedCategory) }) : t("rss.from", { feeds: from.join(", ") })}</span>
          ) : (
            <span class="block text-warn">{t("rss.from_none")}</span>
          )}
          <span class="block truncate tabular-nums">{last ? t("rss.last_took", { time: moment(last) }) : t("rss.never_took")}</span>
        </button>
        <Toggle on={asked.value ?? enabled} name={t("rss.switch", { name: mask.title(name) })} onChange={(to) => void flip(to)} />
      </div>
      {failed.value && (
        <p role="alert" class="px-4 pb-2.5 text-xs text-bad wrap-anywhere">
          {t("cat.not_saved", { reason: reason.value || t("rss.rule_gone_now") })}
        </p>
      )}
    </li>
  );
}
