import { useSignal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useEffect, useId, useRef } from "preact/hooks";
import { t } from "../../i18n";
import { setFamily, setMinSeed, setPasskey, type Tracker } from "../../state/announce";
import { useSaving } from "../../ui/saving";
import { TextInput } from "../../ui/text-input";

const BUTTON =
  "h-11 cursor-pointer rounded-lg border border-line-strong px-3 font-semibold hover:bg-raised disabled:cursor-default disabled:opacity-50 aria-disabled:opacity-60 md:h-8";

/** What can be set for a tracker, each saved on its own. */
export function Settings({ tracker }: { tracker: Tracker }) {
  return (
    <div class="border-t border-line">
      <MinSeed host={tracker.host} declared={tracker.min_seed_hours} />
      <Passkey tracker={tracker} />
      <Family host={tracker.host} mode={tracker.ip_mode} />
    </div>
  );
}

function Row(props: { id: string; label: string; hint?: string; bad?: boolean; failed: boolean; children: ComponentChildren }) {
  return (
    <div class="border-b border-line py-2.5">
      <div class="flex flex-wrap items-center gap-x-3 gap-y-2">
        <div class="min-w-0 flex-1 basis-40">
          <p id={props.id} class="font-semibold">
            {props.label}
          </p>
          {props.hint && (
            <p id={`${props.id}-hint`} class={`text-xs ${props.bad ? "text-bad" : "text-muted"}`}>
              {props.hint}
            </p>
          )}
        </div>
        {props.children}
      </div>
      {props.failed && (
        <p role="alert" class="pt-1.5 text-bad">
          {t("trackers.not_saved")}
        </p>
      )}
    </div>
  );
}

/** Nothing declared protects its torrents, 0 releases them. */
const minSeedHint = (declared: number | null) =>
  declared === null ? "trackers.min_seed_none" : declared ? "trackers.min_seed_hint" : "trackers.min_seed_zero";

function MinSeed({ host, declared }: { host: string; declared: number }) {
  const id = useId();
  const { busy, failed, run } = useSaving();
  const now = declared < 0 ? "" : String(declared);
  /** Null until it is touched: another client can change it. */
  const typed = useSignal<string | null>(null);
  const text = (typed.value ?? now).trim();
  const wrong = !/^\d{0,6}$/.test(text);
  const hours = text === "" ? null : Number(text);
  const save = async () => {
    if (!wrong && text !== now && (await run(() => setMinSeed(host, hours)))) typed.value = null;
  };
  return (
    <Row
      id={id}
      label={t("trackers.min_seed_long")}
      hint={t(wrong ? "trackers.min_seed_wrong" : minSeedHint(hours))}
      bad={wrong}
      failed={failed.value}
    >
      <form
        class="flex items-center gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        <TextInput
          name={t("trackers.min_seed_field")}
          describedby={`${id}-hint`}
          value={typed.value ?? now}
          onInput={(value) => (typed.value = value)}
          invalid={wrong}
          placeholder={t("trackers.not_set")}
          decimal
          class="w-22 text-right tabular-nums"
        />
        <span class="text-muted">h</span>
        <button type="submit" aria-disabled={busy.value || wrong || text === now} class={BUTTON}>
          {t("cat.save")}
        </button>
      </form>
    </Row>
  );
}

function Passkey({ tracker }: { tracker: Tracker }) {
  const { host, passkey_set: set } = tracker;
  const id = useId();
  const { busy, failed, run } = useSaving();
  const open = useSignal(false);
  const typed = useSignal("");
  const opener = useRef<HTMLButtonElement>(null);
  const close = () => {
    open.value = false;
    typed.value = "";
    failed.value = false;
    setTimeout(() => opener.current?.focus());
  };
  const send = async (passkey: string) => {
    if (await run(() => setPasskey(host, passkey))) close();
  };
  const hint = open.value
    ? "trackers.passkey_typing"
    : tracker.passkey_unplaced
      ? "trackers.passkey_unplaced"
      : set
        ? "trackers.passkey_set"
        : "trackers.passkey_own";
  return (
    <Row id={id} label={t("trackers.passkey")} hint={t(hint)} failed={failed.value}>
      {open.value ? (
        <form
          class="flex w-full flex-wrap items-center gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            if (typed.value.trim()) void send(typed.value.trim());
          }}
          onKeyDown={(e) => {
            if (e.key !== "Escape") return;
            e.stopPropagation();
            // Over the list, the dialog would close too.
            e.preventDefault();
            close();
          }}
        >
          <SecretInput labelledby={id} describedby={`${id}-hint`} value={typed.value} onInput={(value) => (typed.value = value)} />
          <button type="button" onClick={close} class={BUTTON}>
            {t("common.cancel")}
          </button>
          <button type="submit" aria-disabled={busy.value || !typed.value.trim()} class={BUTTON}>
            {t("cat.save")}
          </button>
        </form>
      ) : (
        <span class="flex gap-2">
          {set && (
            <button type="button" aria-disabled={busy.value} onClick={() => void send("")} class={BUTTON}>
              {t("trackers.passkey_remove")}
            </button>
          )}
          <button ref={opener} type="button" onClick={() => (open.value = true)} class={BUTTON}>
            {t(set ? "trackers.passkey_replace" : "trackers.passkey_add")}
          </button>
        </span>
      )}
    </Row>
  );
}

/** Typed without being shown, and not offered to a password manager. */
export function SecretInput(props: {
  value: string;
  onInput: (value: string) => void;
  id?: string;
  labelledby?: string;
  describedby?: string;
  invalid?: boolean;
}) {
  const box = useRef<HTMLInputElement>(null);
  useEffect(() => void (props.labelledby && box.current?.focus()), []);
  return (
    <input
      ref={box}
      id={props.id}
      type="password"
      autocomplete="new-password"
      aria-labelledby={props.labelledby}
      aria-describedby={props.describedby}
      aria-invalid={props.invalid}
      value={props.value}
      onInput={(e) => props.onInput(e.currentTarget.value)}
      class="h-11 w-full min-w-0 flex-1 rounded-md border border-line-strong bg-page px-2.5 text-base aria-invalid:border-bad md:h-8 md:text-[0.8125rem]"
    />
  );
}

const FAMILIES = ["auto", "v4", "v6"] as const;
function Family({ host, mode }: { host: string; mode: string }) {
  const id = useId();
  const { busy, failed, run } = useSaving();
  /** Shown at once, and until the list is read again. */
  const asked = useSignal<string | null>(null);
  const now = asked.value ?? mode;
  const choose = async (next: string) => {
    asked.value = next;
    // The arrow keys can ask for another one meanwhile: the last one counts.
    if (busy.value) return;
    let sent = next;
    while ((await run(() => setFamily(host, sent))) && asked.value !== sent) sent = asked.value ?? sent;
    asked.value = null;
  };
  return (
    <Row id={id} label={t("trackers.families")} hint={now === "auto" ? t("trackers.families_auto") : undefined} failed={failed.value}>
      <div role="radiogroup" aria-labelledby={id} class="flex rounded-lg border border-line-strong bg-page p-0.75">
        {FAMILIES.map((family) => (
          <label
            key={family}
            class="flex h-9.5 cursor-pointer items-center rounded-md px-3 text-muted has-checked:bg-raised has-checked:font-semibold has-checked:text-text has-focus-visible:outline-2 has-focus-visible:outline-accent md:h-6.5"
          >
            <input
              type="radio"
              name={id}
              checked={now === family}
              onChange={() => void choose(family)}
              class="sr-only"
            />
            {family === "auto" ? t("trackers.family_auto") : family === "v4" ? "IPv4" : "IPv6"}
          </label>
        ))}
      </div>
    </Row>
  );
}
