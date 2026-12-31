import { ChevronLeft, ChevronRight } from "lucide-preact";
import { useSignal } from "@preact/signals";
import type { VNode } from "preact";
import { useEffect, useRef } from "preact/hooks";
import { type Key, t } from "../../i18n";
import { type ConfigPage, drafts, readFile } from "../../state/config";
import { linkIn, part } from "../../state/route";
import { networkChanges, networkDraft } from "../../state/network";
import { phone } from "../../state/screen";
import { TextInput } from "../../ui/text-input";
import { useUnsaved } from "../../ui/unsaved";
import { Account } from "./account";
import { Duplicates } from "./duplicates";
import { Interface } from "./interface";
import { IpFilterSection } from "./ip-filter";
import { Network } from "./network";
import { Reset } from "./reset";
import { SaveBar } from "./save-bar";
import { Found, Settings } from "./settings";
import { Watch } from "./watch";

interface Shown {
  id: string;
  label: Key;
  page: () => VNode | null;
}
const settings = (page: ConfigPage) => () => <Settings page={page} />;
const GROUPS: readonly { label: Key; sections: readonly Shown[]; together?: boolean; /** Its cards sit side by side. */ columns?: boolean }[] = [
  {
    label: "config.everyday",
    together: true,
    sections: [
      { id: "account", label: "account.title", page: Account },
      { id: "ipfilter", label: "ip.title", page: IpFilterSection },
      { id: "watch", label: "watch.title", page: Watch },
      { id: "duplicates", label: "dup.title", page: Duplicates },
      { id: "interface", label: "config.interface", page: Interface },
    ],
  },
  {
    label: "config.engines",
    columns: true,
    sections: [
      { id: "network", label: "config.network", page: Network },
      { id: "race", label: "nav.race", page: settings("race") },
      { id: "hoard", label: "nav.hoard", page: settings("hoard") },
    ],
  },
  {
    label: "config.server",
    columns: true,
    sections: [
      { id: "general", label: "config.general", page: General },
      { id: "speedtest", label: "config.speedtest", page: settings("speedtest") },
    ],
  },
];

/** Goes to a section, and stays on it while those above it are read and grow, until something is done here. */
let held: (() => void) | undefined;
function show(id = "") {
  held?.();
  const section = document.getElementById(`config-${id}`);
  if (!section?.parentElement) return;
  const grown = new ResizeObserver(() => section.scrollIntoView());
  for (const one of section.parentElement.children) grown.observe(one);
  const over = setTimeout(() => held?.(), 5000);
  const by = ["wheel", "touchstart", "keydown", "pointerdown"];
  held = () => {
    grown.disconnect();
    clearTimeout(over);
    for (const one of by) removeEventListener(one, held as () => void);
    held = undefined;
  };
  for (const one of by) addEventListener(one, held, { passive: true });
}

function General() {
  return (
    <>
      <Settings page="general" />
      <Reset />
    </>
  );
}

export function Config() {
  const looked = useSignal("");
  const { setChanged, question } = useUnsaved();
  const unsaved = Object.keys(drafts.value).length > 0 || networkChanges.value.length > 0;
  useEffect(() => setChanged(unsaved), [unsaved]);
  useEffect(() => {
    void readFile();
    return () => void (drafts.value = networkDraft.value = {});
  }, []);
  const id = part.value;
  const at = GROUPS.find((g) => g.sections.some((s) => s.id === id));
  const group = at ?? GROUPS[0];
  const chosen = group?.sections.find((s) => s.id === id);
  /** The section that was on screen before. */
  const before = useRef<string | null>(null);
  // To the one asked for, among those of its group. On a phone the link that was used is gone, and the focus with it.
  useEffect(() => {
    if (!phone.value) show(chosen?.id);
    else if (before.current !== null) document.querySelector<HTMLElement>(chosen ? "[data-back]" : `[data-section="${before.current}"]`)?.focus();
    before.current = chosen?.id ?? "";
    return () => held?.();
  }, [chosen?.id]);
  const text = looked.value.trim();
  // Coming to a section ends the search.
  useEffect(() => void (looked.value = ""), [id]);
  const shown = group?.together ? group.sections : group?.sections.filter((s) => s === chosen);
  const search = <TextInput type="search" name={t("config.search")} placeholder={t("config.search")} value={looked.value} onInput={(v) => (looked.value = v)} />;
  const end = (
    <>
      <SaveBar />
      {question}
    </>
  );
  if (phone.value)
    return (
      <div class="flex flex-col gap-3 text-[0.8125rem]">
        {!chosen && search}
        {chosen ? <One of={chosen} /> : text ? <Found text={text} /> : <Menu current="" />}
        {end}
      </div>
    );
  return (
    <div class="flex items-start gap-6 text-[0.8125rem]">
      <div class="sticky top-0 flex w-44 shrink-0 flex-col gap-3">
        {search}
        <Menu current={text ? "" : (chosen?.id ?? group?.sections[0]?.id ?? "")} onPick={() => (looked.value = "")} />
      </div>
      <div class={`flex min-w-0 flex-1 flex-col gap-4 ${text || group?.columns ? "max-w-5xl full:max-w-none" : "max-w-5xl"}`}>
        {text ? <Found text={text} /> : shown?.map((s) => <s.page key={s.id} />)}
        {end}
      </div>
    </div>
  );
}

/** On a phone, each has the screen for itself. */
function One({ of }: { of: Shown }) {
  return (
    <>
      <a data-back href={linkIn("config")} class="flex h-11 items-center gap-1 self-start font-semibold text-accent">
        <ChevronLeft size={18} aria-hidden="true" />
        {t("config.all")}
      </a>
      <of.page />
    </>
  );
}

function Menu({ current, onPick }: { current: string; onPick?: () => void }) {
  return (
    <nav aria-label={t("config.sections")} class="flex flex-col gap-3">
      {GROUPS.map((g) => (
        <section key={g.label}>
          <h2 class="px-2.5 pb-1 text-xs text-muted">{t(g.label)}</h2>
          <ul class="max-md:overflow-hidden max-md:rounded-xl max-md:border max-md:border-line max-md:bg-surface">
            {g.sections.map((s) => (
              <li key={s.id} class="max-md:border-line max-md:not-first:border-t">
                <a
                  href={linkIn("config", s.id)}
                  data-section={s.id}
                  // Its address may be the one already.
                  onClick={() => {
                    onPick?.();
                    show(s.id);
                  }}
                  aria-current={s.id === current ? "true" : undefined}
                  class="flex items-center rounded-lg px-2.5 font-medium text-muted hover:text-text aria-[current]:bg-raised aria-[current]:font-semibold aria-[current]:text-text max-md:h-12 max-md:px-3.5 max-md:text-sm max-md:text-text md:h-8.5"
                >
                  <span class="flex-1">{t(s.label)}</span>
                  <ChevronRight size={16} class="text-muted md:hidden" aria-hidden="true" />
                </a>
              </li>
            ))}
          </ul>
        </section>
      ))}
      <p class="px-2.5 text-xs text-muted">
        {t("config.rest")}{" "}
        <a href="../#config" class="font-semibold text-accent hover:underline">
          {t("config.rest_open")}
        </a>
      </p>
    </nav>
  );
}
