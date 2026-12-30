import { X } from "lucide-preact";
import type { ComponentChildren } from "preact";
import { useEffect, useId, useRef } from "preact/hooks";
import { t } from "../i18n";

/** A question over the page. It is open for as long as it is drawn. */
export function Dialog(props: {
  title: string;
  onClose: () => void;
  children: ComponentChildren;
  footer?: ComponentChildren;
}) {
  const box = useRef<HTMLDialogElement>(null);
  const title = useId();
  useEffect(() => {
    const before = document.activeElement;
    box.current?.showModal();
    // Taken off the page, it does not give the focus back by itself. Something
    // opened since may have it already.
    return () =>
      queueMicrotask(() => {
        if (document.activeElement === document.body && before instanceof HTMLElement) before.focus();
      });
  }, []);
  return (
    <dialog
      ref={box}
      aria-labelledby={title}
      onClose={() => {
        // Escape closes it before anyone is asked, and it may have to stay.
        box.current?.showModal();
        props.onClose();
      }}
      class="m-auto w-130 max-w-[calc(100vw-2rem)] rounded-xl border border-line-strong bg-surface text-text backdrop:bg-black/60"
    >
      <header class="flex items-start gap-2 py-3 pr-2 pl-5">
        <h2 id={title} class="min-w-0 flex-1 py-2 text-lg leading-6 font-semibold wrap-anywhere">
          {props.title}
        </h2>
        <button
          type="button"
          aria-label={t("common.close")}
          onClick={props.onClose}
          class="flex h-10 w-10 shrink-0 cursor-pointer items-center justify-center rounded-lg text-muted hover:text-text"
        >
          <X size={18} aria-hidden="true" />
        </button>
      </header>
      <div class="px-5 pb-5">{props.children}</div>
      {props.footer && (
        <footer class="sticky bottom-0 flex flex-wrap justify-end gap-2 border-t border-line bg-raised px-5 py-3">
          {props.footer}
        </footer>
      )}
    </dialog>
  );
}

const TONE = {
  plain: "border border-line-strong hover:bg-line/50",
  main: "bg-accent text-on-accent hover:brightness-110",
  danger: "bg-bad text-on-accent hover:brightness-110",
};
export function DialogButton(props: {
  tone: keyof typeof TONE;
  onClick: () => void;
  disabled?: boolean;
  /** Does nothing for now, and keeps the focus. */
  busy?: boolean;
  autofocus?: boolean;
  children: ComponentChildren;
}) {
  return (
    <button
      type="button"
      autofocus={props.autofocus}
      disabled={props.disabled}
      aria-disabled={props.busy}
      onClick={() => !props.busy && props.onClick()}
      class={`h-11 cursor-pointer rounded-lg px-3.5 font-semibold disabled:cursor-default disabled:opacity-60 aria-disabled:cursor-default aria-disabled:opacity-60 md:h-9 md:text-[0.8125rem] ${TONE[props.tone]}`}
    >
      {props.children}
    </button>
  );
}
