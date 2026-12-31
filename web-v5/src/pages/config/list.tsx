import type { ComponentChildren } from "preact";
import { useEffect, useId, useRef } from "preact/hooks";
import { t } from "../../i18n";
import { BUTTON } from "../../ui/button";
import { Dialog, DialogButton } from "../../ui/dialog";
import { TextInput } from "../../ui/text-input";

/** A list with what can be done to it. */
export function Block(props: { title: string; about: string; actions?: ComponentChildren; children: ComponentChildren }) {
  return (
    <section aria-label={props.title} tabIndex={-1} class="rounded-xl outline-none border border-line bg-surface px-3.5 py-3.5 md:px-4.5">
      <div class="flex flex-wrap items-center gap-x-4 gap-y-2 pb-3">
        <div class="min-w-0 flex-1 basis-60">
          <h2 class="text-base font-semibold">{props.title}</h2>
          <p class="text-xs text-muted">{props.about}</p>
        </div>
        {props.actions && <div class="flex gap-2">{props.actions}</div>}
      </div>
      {props.children}
    </section>
  );
}

export function Line(props: { name: string; about: ComponentChildren; busy: boolean; onRemove: () => void; children?: ComponentChildren }) {
  const { name, busy } = props;
  const line = useRef<HTMLDivElement>(null);
  // Removed, its button takes the focus with it.
  useEffect(() => {
    const block = line.current?.closest("section");
    return () => queueMicrotask(() => document.activeElement === document.body && block?.focus());
  }, []);
  return (
    <div ref={line} class={`flex items-center gap-x-4 gap-y-2 border-t border-line py-2.5 ${props.children ? "max-md:flex-wrap" : ""}`}>
      <div class={`min-w-0 flex-1 ${props.children ? "max-md:basis-full" : ""}`}>
        <p class="font-semibold wrap-anywhere">{name}</p>
        <p class="text-xs text-muted wrap-anywhere">{props.about}</p>
      </div>
      {props.children}
      <button type="button" aria-label={t("ip.remove_this", { name })} aria-disabled={busy} onClick={() => !busy && props.onRemove()} class={BUTTON}>
        {t("ip.remove")}
      </button>
    </div>
  );
}

/** One question with fields. Enter sends it. */
export function Ask(props: { title: string; go: string; busy: boolean; wrong: string; onClose: () => void; onGo: () => void; children: ComponentChildren }) {
  const leave = () => !props.busy && props.onClose();
  return (
    <Dialog
      title={props.title}
      onClose={leave}
      footer={
        <>
          <DialogButton tone="plain" onClick={leave}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="main" busy={props.busy} onClick={props.onGo}>
            {props.busy ? t("ip.busy_short") : props.go}
          </DialogButton>
        </>
      }
    >
      <form
        class="flex flex-col gap-3 text-[0.8125rem]"
        onSubmit={(e) => {
          e.preventDefault();
          if (!props.busy) props.onGo();
        }}
      >
        {props.children}
        {/* Two fields and no button of its own: Enter needs one to send. */}
        <button type="submit" hidden />
        <p role="alert" class="text-bad wrap-anywhere empty:hidden">
          {props.wrong}
        </p>
      </form>
    </Dialog>
  );
}

export function Field(props: { label: string; hint?: string; placeholder?: string; value: string; invalid?: boolean; autofocus?: boolean; onInput: (v: string) => void }) {
  const id = useId();
  return (
    <div class="flex flex-col gap-1">
      <label for={id} class="font-semibold">
        {props.label}
      </label>
      <TextInput
        id={id}
        value={props.value}
        placeholder={props.placeholder}
        invalid={props.invalid}
        autofocus={props.autofocus}
        describedby={props.hint && `${id}-hint`}
        onInput={props.onInput}
      />
      {props.hint && (
        <p id={`${id}-hint`} class="text-xs text-muted">
          {props.hint}
        </p>
      )}
    </div>
  );
}
