import { useSignal } from "@preact/signals";
import { useEffect, useId, useRef } from "preact/hooks";
import { count } from "../../../format";
import { t } from "../../../i18n";
import { hostOf } from "../../../state/detail";
import { mask } from "../../../state/private";
import { countOf, engineOf, type Picked, type Selection, type TorrentPicks } from "../../../state/selection";
import { complain, run } from "../../../state/tasks";
import { asText, asTiers, isAnnounce, passkeysOf, readTiers, saveTiers, type Tiers } from "../../../state/trackers";
import { Dialog, DialogButton } from "../../dialog";
import { MENU_ITEM } from "../../menu";
import { TextInput } from "../../text-input";
import { CopyLines } from "./copy";

/** The addresses of one torrent. Undefined until they are read, null when they cannot be. */
function useTiers(row: Picked) {
  const read = useSignal<Tiers | null | undefined>(undefined);
  useEffect(() => {
    let gone = false;
    readTiers(row).then(
      (tiers) => !gone && (read.value = tiers),
      () => !gone && (read.value = null),
    );
    return () => void (gone = true);
  }, []);
  return read.value;
}

/** What can be done with the trackers of one torrent. */
export function TrackerChoice({ row, close, edit }: { row: Picked; close: () => void; edit: () => void }) {
  const tiers = useTiers(row);
  const keys = passkeysOf(tiers ?? []).map(({ host, key }) => ({
    label: t("tracker.passkey", { host: mask.tracker(host) }),
    text: key,
    secret: true,
  }));
  return (
    <>
      <ul>
        <li>
          <button type="button" onClick={edit} class={MENU_ITEM}>
            {t("tracker.edit")}
          </button>
        </li>
      </ul>
      {keys.length > 0 && <CopyLines lines={keys} close={close} />}
      <p role="status" class="px-2 text-xs text-muted empty:-mt-2">
        {tiers === undefined && t("tracker.reading")}
        {tiers === null && t("tracker.unread")}
        {tiers && !keys.length && t("tracker.no_passkey")}
      </p>
    </>
  );
}

/** The trackers of one torrent, as text. */
export function TrackersDialog({ row, picks, onClose }: { row: Picked; picks: TorrentPicks; onClose: () => void }) {
  const tiers = useTiers(row);
  /** Null until it is typed in. */
  const typed = useSignal<string | null>(null);
  const busy = useSignal(false);
  const trouble = useSignal("");
  const box = useRef<HTMLTextAreaElement>(null);
  const here = useRef(true);
  const id = useId();
  const before = asText(tiers ?? []);
  const text = typed.value ?? before;
  const next = asTiers(text);
  useEffect(() => () => void (here.current = false), []);
  // It could not take the focus while they were read.
  useEffect(() => {
    if (tiers) box.current?.focus();
  }, [tiers]);
  const save = async () => {
    if (!tiers) return;
    // By its line: the address can hold a passkey.
    const wrong = text.split("\n").findIndex((line) => line.trim() && !isAnnounce(line.trim()));
    if (wrong >= 0) {
      trouble.value = t("tracker.wrong", { line: count(wrong + 1) });
      box.current?.focus();
      return;
    }
    busy.value = true;
    trouble.value = "";
    try {
      await saveTiers(row, tiers, next);
      picks.list.changed();
      // Closed meanwhile: another dialog can be open by now.
      if (here.current) onClose();
    } catch (e) {
      const why = e instanceof Error ? e.message : String(e);
      if (!here.current) return complain("trackers", why, row.name);
      trouble.value = why;
      busy.value = false;
    }
  };
  return (
    <Dialog
      title={t("tracker.edit_title", { name: mask.name(row.name) })}
      onClose={onClose}
      footer={
        <>
          <DialogButton tone="plain" onClick={onClose}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="main" disabled={!tiers || busy.value || asText(next) === before} onClick={() => void save()}>
            {t(tiers?.length && !next.length ? "tracker.remove_all" : "tracker.save")}
          </DialogButton>
        </>
      }
    >
      {tiers === null ? (
        <p class="text-bad">{t("tracker.unread")}</p>
      ) : (
        <>
          <label for={id} class="mb-1 block text-[0.8125rem] font-semibold">
            {t("tracker.addresses", { engine: engineOf(row) ?? mask.node(row.agent) })}
          </label>
          <textarea
            ref={box}
            id={id}
            rows={8}
            wrap="off"
            spellcheck={false}
            autocomplete="off"
            autocapitalize="none"
            disabled={!tiers || busy.value}
            aria-busy={!tiers}
            aria-describedby={`${id}-hint`}
            placeholder={tiers ? "https://" : t("tracker.reading")}
            value={text}
            onInput={(e) => {
              typed.value = e.currentTarget.value;
              trouble.value = "";
            }}
            class="block w-full resize-y rounded-md border border-line-strong bg-page p-2.5 text-base disabled:opacity-60 md:text-[0.8125rem]"
          />
          <p id={`${id}-hint`} class="mt-2 text-[0.8125rem] text-muted">
            {t("tracker.edit_hint")}
          </p>
        </>
      )}
      <p role="alert" class="mt-2 text-[0.8125rem] wrap-anywhere text-bad empty:hidden">
        {mask.text(trouble.value)}
      </p>
    </Dialog>
  );
}

/** Change one address wherever several torrents have it. */
export function AnnounceDialog(props: { picks: TorrentPicks; selection: Selection; onClose: () => void }) {
  const { selection, onClose } = props;
  const n = countOf(selection);
  const from = useSignal("");
  const to = useSignal("");
  const id = useId();
  const [a, b] = [from.value.trim(), to.value.trim()];
  const ready = !!a && !!b && a !== b;
  /** Pressed with an address that is none. */
  const wrong = useSignal(false);
  const go = () => {
    if (!ready) return;
    wrong.value = !isAnnounce(a) || !isAnnounce(b);
    if (wrong.value) return;
    onClose();
    // Only the host is shown: the rest can hold a passkey.
    void run("replace-announce", selection, props.picks, { from: a, to: b }, hostOf(b));
  };
  const field = (name: "from" | "to") => {
    const value = name === "from" ? from : to;
    return (
      <div>
        <label for={`${id}-${name}`} class="mb-1 block text-[0.8125rem] font-semibold">
          {t(name === "from" ? "tracker.from" : "tracker.to")}
        </label>
        <TextInput
          id={`${id}-${name}`}
          autofocus={name === "from"}
          value={value.value}
          invalid={wrong.value && !isAnnounce(value.value.trim())}
          onInput={(text) => {
            value.value = text;
            wrong.value = false;
          }}
          placeholder="https://"
          describedby={`${id}-hint`}
        />
      </div>
    );
  };
  return (
    <Dialog
      title={t("tracker.replace_title", { count: n, n: count(n) })}
      onClose={onClose}
      footer={
        <>
          <DialogButton tone="plain" onClick={onClose}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="main" disabled={!ready} onClick={go}>
            {t("tracker.replace_go")}
          </DialogButton>
        </>
      }
    >
      <form
        class="flex flex-col gap-3"
        onSubmit={(e) => {
          e.preventDefault();
          go();
        }}
      >
        {field("from")}
        {field("to")}
        {/* Two fields: Enter only sends a form that has a button. */}
        <button type="submit" hidden />
      </form>
      <p id={`${id}-hint`} class="mt-3 text-[0.8125rem] text-muted">
        {t("tracker.replace_hint")}
      </p>
      <p role="alert" class="mt-2 text-[0.8125rem] text-bad empty:hidden">
        {wrong.value && t("tracker.wrong_either")}
      </p>
    </Dialog>
  );
}
