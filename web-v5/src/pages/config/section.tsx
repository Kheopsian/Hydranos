import type { ComponentChildren } from "preact";
import { Card } from "../../ui/card";

/** One card of the page. The menu beside it goes there by its name. */
export function Section({ id, title, note, children }: { id: string; title: string; note?: string; children: ComponentChildren }) {
  return (
    <div id={`config-${id}`} class="scroll-mt-1">
      <Card label={title}>
        <div class="flex flex-wrap items-baseline gap-x-3 pb-2">
          <h2 class="text-base font-semibold">{title}</h2>
          {note && <p class="min-w-0 text-muted">{note}</p>}
        </div>
        {children}
      </Card>
    </div>
  );
}

/** A name, what it does, and its field or its buttons. */
export function Setting(props: {
  name: string;
  hint?: string;
  /** The id of its field. */
  labels?: string;
  /** Its buttons only make sense with its name. */
  group?: boolean;
  /** With no line over it. */
  first?: boolean;
  /** What was changed, or is wrong. */
  note?: ComponentChildren;
  children: ComponentChildren;
}) {
  const { name, hint, labels, group, first, note, children } = props;
  return (
    <div role={group ? "group" : undefined} aria-label={group ? name : undefined} class={`flex flex-wrap items-center gap-x-4 gap-y-2 ${first ? "" : "border-t border-line py-2.5"}`}>
      <div class="min-w-0 flex-1 basis-56">
        {labels ? (
          <label for={labels} class="font-semibold">
            {name}
          </label>
        ) : (
          <p class="font-semibold">{name}</p>
        )}
        {hint && (
          <p id={labels && `${labels}-hint`} class="text-xs text-muted">
            {hint}
          </p>
        )}
        {note}
      </div>
      <div class="flex flex-wrap items-center gap-2 max-md:w-full">{children}</div>
    </div>
  );
}
