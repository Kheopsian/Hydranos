import { useSignal } from "@preact/signals";
import { useEffect, useId } from "preact/hooks";
import { count } from "../../../format";
import { t } from "../../../i18n";
import { hostOf } from "../../../state/detail";
import { countOf, type Picked, type Selection, type TorrentPicks } from "../../../state/selection";
import { run } from "../../../state/tasks";
import { asText, asTiers, isAnnounce, passkeyOf, readTiers, saveTiers, type Tiers } from "../../../state/trackers";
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
  const keys = (tiers ?? []).flat().flatMap((url) => {
    const text = passkeyOf(url);
    return text ? [{ label: t("tracker.passkey", { host: hostOf(url) }), text, secret: true }] : [];
  });
  const words = tiers === undefined ? "" : tiers === null ? t("tracker.unread") : keys.length ? "" : t("tracker.no_passkey");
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
        {words}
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
  const id = useId();
  const before = asText(tiers ?? []);
  const text = typed.value ?? before;
  const next = asTiers(text);
  const wrong = next.flat().find((url) => !isAnnounce(url));
  const save = async () => {
    busy.value = true;
    trouble.value = "";
    try {
      await saveTiers(row, next);
      picks.list.changed();
      onClose();
    } catch (e) {
      trouble.value = e instanceof Error ? e.message : String(e);
      busy.value = false;
    }
  };
  return (
    <Dialog
      title={t("tracker.edit_title", { name: row.name })}
      onClose={onClose}
      footer={
        <>
          <DialogButton tone="plain" onClick={onClose}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton
            tone="main"
            disabled={!tiers || busy.value || !!wrong || asText(next) === before}
            onClick={() => void save()}
          >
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
            {t("tracker.addresses")}
          </label>
          <textarea
            id={id}
            rows={8}
            wrap="off"
            spellcheck={false}
            autocomplete="off"
            disabled={!tiers || busy.value}
            aria-describedby={`${id}-hint`}
            value={text}
            onInput={(e) => (typed.value = e.currentTarget.value)}
            class="block w-full resize-y rounded-md border border-line-strong bg-page p-2.5 text-base md:text-[0.8125rem]"
          />
          <p id={`${id}-hint`} class="mt-2 text-[0.8125rem] text-muted">
            {t("tracker.edit_hint")}
          </p>
        </>
      )}
      <p role="alert" class="mt-2 text-[0.8125rem] wrap-anywhere text-bad empty:hidden">
        {wrong ? t("tracker.wrong", { url: wrong }) : trouble.value}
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
  const ready = isAnnounce(a) && isAnnounce(b) && a !== b;
  const go = () => {
    if (!ready) return;
    onClose();
    // Only the host is shown: the rest can hold a passkey.
    void run("replace-announce", selection, props.picks, { from: a, to: b }, hostOf(b));
  };
  const wrong = (a && !isAnnounce(a)) || (b && !isAnnounce(b));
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
          onInput={(text) => (value.value = text)}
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
      <p id={`${id}-hint`} class={`mt-3 text-[0.8125rem] ${wrong ? "text-bad" : "text-muted"}`}>
        {t(wrong ? "tracker.wrong_either" : "tracker.replace_hint")}
      </p>
    </Dialog>
  );
}
