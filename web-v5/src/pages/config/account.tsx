import { useSignal } from "@preact/signals";
import { useEffect, useId } from "preact/hooks";
import { heldKey, renewKey, send } from "../../api/client";
import { t } from "../../i18n";
import { BUTTON } from "../../ui/button";
import { copy } from "../../ui/copy";
import { Dialog, DialogButton } from "../../ui/dialog";
import { useSaving } from "../../ui/saving";
import { Section, Setting } from "./section";
import { isPrivate } from "../../state/private";

export function Account() {
  return (
    <Section id="account" title={t("account.title")}>
      <Password />
      <Key />
    </Section>
  );
}

const FIELD = "h-11 w-full min-w-0 md:w-44 rounded-md border border-line-strong bg-page px-2.5 text-base aria-invalid:border-bad md:h-8.5 md:text-[0.8125rem]";
const SHORTEST = 8;

function Password() {
  const id = useId();
  const typed = useSignal("");
  const again = useSignal("");
  const wrong = useSignal<"setup.too_short" | "setup.mismatch" | null>(null);
  const done = useSignal(false);
  const { busy, failed, reason, run } = useSaving();
  const change = async () => {
    if (busy.value) return;
    done.value = failed.value = false;
    wrong.value = [...typed.value].length < SHORTEST ? "setup.too_short" : typed.value !== again.value ? "setup.mismatch" : null;
    if (wrong.value || !(await run(() => send("POST", "/api/auth/password", { password: typed.value })))) return;
    typed.value = again.value = "";
    done.value = true;
  };
  const field = (of: typeof typed, name: string, own?: string) => (
    <input
      id={own}
      type="password"
      autocomplete="new-password"
      aria-label={own ? undefined : name}
      placeholder={name}
      aria-invalid={wrong.value !== null}
      aria-describedby={`${id}-hint ${id}-said`}
      value={of.value}
      onInput={(e) => {
        of.value = e.currentTarget.value;
        wrong.value = null;
        done.value = false;
      }}
      class={FIELD}
    />
  );
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        void change();
      }}
    >
      <Setting name={t("sign_in.password")} hint={t("account.password_hint")} labels={id}>
        {field(typed, t("account.new_password"), id)}
        {field(again, t("account.again"))}
        <button type="submit" aria-disabled={busy.value || !typed.value} class={BUTTON}>
          {t("account.change")}
        </button>
      </Setting>
      <p id={`${id}-said`} role="status" class={`pb-2.5 empty:hidden ${done.value ? "text-good" : "text-bad"}`}>
        {wrong.value ? t(wrong.value) : failed.value ? t("account.not_changed", { reason: reason.value }) : done.value ? t("account.changed") : ""}
      </p>
    </form>
  );
}

const SAID_MS = 5000;
function Key() {
  const shown = useSignal(false);
  const asking = useSignal(false);
  const said = useSignal<"copied" | "not_copied" | "renewed" | null>(null);
  useEffect(() => {
    if (!said.value) return;
    const gone = setTimeout(() => (said.value = null), SAID_MS);
    return () => clearTimeout(gone);
  }, [said.value]);
  // Not left on a screen nobody looks at.
  useEffect(() => {
    const hide = () => document.hidden && (shown.value = false);
    document.addEventListener("visibilitychange", hide);
    return () => document.removeEventListener("visibilitychange", hide);
  }, []);
  return (
    <>
      <Setting group name={t("account.key")} hint={t("account.key_hint")}>
        {/* The dots say nothing of its length. */}
        <code class="max-w-full rounded-md border border-line bg-page px-2.5 py-1.5 text-xs wrap-anywhere">{shown.value && !isPrivate.value ? heldKey() : "•".repeat(12)}</code>
        <button type="button" hidden={isPrivate.value} onClick={() => (shown.value = !shown.value)} class={BUTTON}>
          {t(shown.value ? "account.hide" : "account.show")}
        </button>
        <button
          type="button"
          onClick={async () => {
            said.value = null;
            said.value = (await copy(heldKey())) ? "copied" : "not_copied";
          }}
          class={BUTTON}
        >
          {t("account.copy")}
        </button>
        <button type="button" onClick={() => (asking.value = true)} class={BUTTON}>
          {t("account.renew")}
        </button>
      </Setting>
      <p role="status" class={`pb-1 empty:hidden ${said.value === "not_copied" ? "text-bad" : "text-good"}`}>
        {said.value && t(`account.${said.value}`)}
      </p>
      {asking.value && (
        <Renew
          onClose={(done) => {
            asking.value = false;
            if (done) said.value = "renewed";
          }}
        />
      )}
    </>
  );
}

function Renew({ onClose }: { onClose: (done?: boolean) => void }) {
  const { busy, failed, reason, run } = useSaving();
  const leave = () => !busy.value && onClose();
  return (
    <Dialog
      title={t("account.renew_title")}
      onClose={leave}
      footer={
        <>
          <DialogButton tone="plain" autofocus onClick={leave}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="danger" busy={busy.value} onClick={async () => (await run(() => renewKey())) && onClose(true)}>
            {t("account.renew_go")}
          </DialogButton>
        </>
      }
    >
      <p>{t("account.renew_body")}</p>
      {failed.value && (
        <p role="alert" class="pt-3 text-bad wrap-anywhere">
          {t("account.not_renewed", { reason: reason.value })}
        </p>
      )}
    </Dialog>
  );
}
