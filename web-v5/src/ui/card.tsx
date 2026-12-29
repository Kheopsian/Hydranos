import type { ComponentChildren } from "preact";

export function Card(props: { children: ComponentChildren; class?: string; label?: string }) {
  return (
    <section
      aria-label={props.label}
      class={`flex min-w-0 flex-col rounded-xl border border-line bg-surface px-3.5 py-3.5 md:px-4.5 ${props.class ?? ""}`}
    >
      {props.children}
    </section>
  );
}

export function CardTitle(props: { children: ComponentChildren }) {
  return <h2 class="flex h-8 items-center text-base font-semibold">{props.children}</h2>;
}

/** A name on the left and its figure on the right. */
export function Row(props: { label: string; note?: string; value: string }) {
  return (
    <div class="flex min-h-9 flex-1 items-center gap-3.5 border-t border-line">
      <dt class="min-w-0 flex-1 text-muted">{props.label}</dt>
      <dd class="flex items-baseline gap-3 font-semibold tabular-nums">
        {props.note && <span class="text-xs font-normal text-muted">{props.note}</span>}
        {props.value}
      </dd>
    </div>
  );
}
