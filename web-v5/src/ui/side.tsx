import { X } from "lucide-preact";
import type { ComponentChildren } from "preact";
import { useEffect, useId, useRef } from "preact/hooks";
import { t } from "../i18n";
import { narrow } from "../state/screen";
import { Dialog } from "./dialog";

/** One thing of a list, beside it, or over it where there is no room. */
export function Side(props: {
  title: string;
  about?: string;
  onClose: () => void;
  /** It is there to be filled in: its first field takes the focus. */
  form?: boolean;
  /** It takes the room there is, and the list has a width of its own. */
  roomy?: boolean;
  footer?: ComponentChildren;
  children: ComponentChildren;
}) {
  const { about, onClose } = props;
  const box = useRef<HTMLElement>(null);
  const title = useId();
  // Beside the list nothing else moves the focus.
  // Again when the window grows, as the dialog that had it is gone.
  const over = narrow.value;
  useEffect(() => ((props.form && box.current?.querySelector("input")) || box.current)?.focus({ preventScroll: true }), [over]);
  if (over)
    return (
      <Dialog title={props.title} onClose={onClose} footer={props.footer}>
        {about && <p class="-mt-2 pb-4 text-[0.8125rem] text-muted tabular-nums">{about}</p>}
        {props.children}
      </Dialog>
    );
  return (
    <aside
      ref={box}
      tabIndex={-1}
      aria-labelledby={title}
      onKeyDown={(e) => {
        // A dialog opened from here closes alone.
        if (e.key === "Escape" && !(e.target as Element).closest("dialog")) onClose();
      }}
      class={`sticky top-0 flex max-h-[calc(100dvh-7rem)] flex-col overflow-hidden ${props.roomy ? "min-w-0 flex-1" : "w-111 shrink-0"} rounded-xl border border-line-strong bg-surface outline-none`}
    >
      <header class="flex items-start gap-2 pt-4 pr-2 pb-3 pl-5">
        <div class="min-w-0 flex-1">
          <h2 id={title} class="text-lg leading-6 font-semibold wrap-anywhere">
            {props.title}
          </h2>
          {about && <p class="text-[0.8125rem] text-muted tabular-nums">{about}</p>}
        </div>
        <button
          type="button"
          aria-label={t("common.close")}
          onClick={onClose}
          class="flex size-10 shrink-0 cursor-pointer items-center justify-center rounded-lg text-muted hover:text-text"
        >
          <X size={18} aria-hidden="true" />
        </button>
      </header>
      <div class="min-h-0 flex-1 overflow-y-auto px-5 pb-5">{props.children}</div>
      {props.footer && (
        <footer class="flex flex-wrap items-center justify-end gap-2 border-t border-line bg-raised px-5 py-3">
          {props.footer}
        </footer>
      )}
    </aside>
  );
}
