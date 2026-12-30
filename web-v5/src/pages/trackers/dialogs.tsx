import { useSignal } from "@preact/signals";
import { useId } from "preact/hooks";
import { count } from "../../format";
import { t } from "../../i18n";
import { bareHost, hide, hostTyped, setPasskey, smallOnes, type Tracker } from "../../state/announce";
import { Dialog, DialogButton } from "../../ui/dialog";
import { useSaving } from "../../ui/saving";
import { TextInput } from "../../ui/text-input";
import { SecretInput } from "./settings";

const NAMED = 6;
/** Take the trackers that hold next to nothing out of the list. */
export function HideDialog({ trackers, onClose }: { trackers: readonly Tracker[]; onClose: () => void }) {
  const id = useId();
  const below = useSignal("2");
  const { busy, failed, run } = useSaving();
  const wrong = !/^\s*[1-9]\d{0,6}\s*$/.test(below.value);
  const hosts = wrong ? [] : smallOnes(trackers, Number(below.value));
  const go = async () => {
    if (hosts.length && (await run(() => hide(hosts, true)))) onClose();
  };
  return (
    <Dialog
      title={t("trackers.hide_small")}
      onClose={onClose}
      footer={
        <>
          <DialogButton tone="plain" onClick={onClose}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="main" busy={busy.value || !hosts.length} onClick={() => void go()}>
            {hosts.length ? t("trackers.hide_n", { count: hosts.length, n: count(hosts.length) }) : t("trackers.hide")}
          </DialogButton>
        </>
      }
    >
      <form
        class="flex flex-col gap-3 text-[0.8125rem]"
        onSubmit={(e) => {
          e.preventDefault();
          void go();
        }}
      >
        <div class="flex items-center gap-3">
          <label for={id} class="flex-1">
            {t("trackers.hide_below")}
          </label>
          <TextInput
            id={id}
            value={below.value}
            onInput={(value) => (below.value = value)}
            invalid={wrong}
            describedby={`${id}-which`}
            decimal
            autofocus
            class="w-22 text-right tabular-nums"
          />
        </div>
        <p id={`${id}-which`} role="status" class={wrong ? "text-bad" : "wrap-anywhere"}>
          {wrong
            ? t("trackers.hide_wrong")
            : hosts.length
              ? hosts.slice(0, NAMED).map(bareHost).join(", ") +
                (hosts.length > NAMED ? ` ${t("trackers.hide_more", { n: count(hosts.length - NAMED) })}` : "")
              : t("trackers.hide_nothing")}
        </p>
        <p class="text-muted">{t("trackers.hide_about")}</p>
        {failed.value && (
          <p role="alert" class="text-bad">
            {t("trackers.mute_failed")}
          </p>
        )}
      </form>
    </Dialog>
  );
}

/** Give a passkey to a tracker no torrent names yet. */
export function AddDialog({ onClose }: { onClose: (host?: string) => void }) {
  const id = useId();
  const typed = useSignal("");
  const passkey = useSignal("");
  const tried = useSignal(false);
  const { busy, failed, run } = useSaving();
  const host = hostTyped(typed.value);
  const go = async () => {
    tried.value = true;
    if (host && passkey.value.trim() && (await run(() => setPasskey(host, passkey.value.trim())))) onClose(host);
  };
  const noHost = tried.value && !host;
  const noKey = tried.value && !passkey.value.trim();
  return (
    <Dialog
      title={t("trackers.add")}
      onClose={() => onClose()}
      footer={
        <>
          <DialogButton tone="plain" onClick={() => onClose()}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="main" busy={busy.value} onClick={() => void go()}>
            {t("cat.save")}
          </DialogButton>
        </>
      }
    >
      <form
        class="flex flex-col gap-4 text-[0.8125rem]"
        onSubmit={(e) => {
          e.preventDefault();
          void go();
        }}
      >
        <p class="text-muted">{t("trackers.add_about")}</p>
        <div>
          <label for={id} class="mb-1 block font-semibold">
            {t("trackers.host")}
          </label>
          <TextInput
            id={id}
            value={typed.value}
            onInput={(value) => (typed.value = value)}
            placeholder="tracker.example.org"
            invalid={noHost}
            describedby={`${id}-hint`}
            autofocus
          />
          <p id={`${id}-hint`} class={`pt-1 text-xs ${noHost ? "text-bad" : "text-muted"}`}>
            {noHost ? t("trackers.host_wrong") : host && host !== typed.value.trim() ? t("trackers.host_read", { host }) : ""}
          </p>
        </div>
        <div class="flex flex-col">
          <label for={`${id}-key`} class="mb-1 font-semibold">
            {t("trackers.passkey")}
          </label>
          <SecretInput
            id={`${id}-key`}
            value={passkey.value}
            onInput={(value) => (passkey.value = value)}
            invalid={noKey}
            describedby={`${id}-key-hint`}
          />
          <p id={`${id}-key-hint`} class={`pt-1 text-xs ${noKey ? "text-bad" : "text-muted"}`}>
            {t(noKey ? "cat.needed" : "trackers.passkey_typing")}
          </p>
        </div>
        <button type="submit" hidden />
        {failed.value && (
          <p role="alert" class="text-bad">
            {t("trackers.mute_failed")}
          </p>
        )}
      </form>
    </Dialog>
  );
}
