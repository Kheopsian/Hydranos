import { useSignal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { ChevronRight, Link2, MonitorDown } from "lucide-preact";
import { useEffect, useRef } from "preact/hooks";
import { status } from "../../api/stream";
import { count } from "../../format";
import { t } from "../../i18n";
import { every } from "../../state/drain";
import { isOlder, type Node, nodes, openNode, problemOf, readNodes } from "../../state/nodes";
import { nodesUnread } from "../../state/send";
import { useSaving } from "../../ui/saving";
import { useUnsaved } from "../../ui/unsaved";
import { Engines } from "./engines";
import { EnrolDialog, RemoveNode, RotateDialog } from "./dialogs";
import { NodeForm } from "./form";

export const BUTTON =
  "h-11 shrink-0 cursor-pointer rounded-lg border border-line-strong px-3 text-[0.8125rem] font-semibold hover:bg-raised aria-disabled:cursor-default aria-disabled:opacity-60 md:h-8.5";
/** Each node is asked each time, and one that is down takes seconds. */
const LOOK_MS = 30_000;

/** Why a node does not answer, and what to do about it. */
export function problemWords(error: string | undefined): string {
  const known = problemOf(error ?? "");
  return known ? t(`nodes.problem_${known}`) : t("nodes.problem_else", { reason: error || t("nodes.no_reason") });
}

export function Nodes() {
  useEffect(() => every(readNodes, LOOK_MS), []);
  const open = useSignal<Node | "new" | null>(null);
  const asking = useSignal<{ about: "remove" | "rotate"; node: Node } | "enrol" | null>(null);
  const page = useRef<HTMLDivElement>(null);
  const { setChanged, unlessKept, question } = useUnsaved();
  const all = nodes.value;
  const here = open.value === "new" ? "" : open.value?.name;

  const show = (next: Node | "new") => {
    if (open.value && here === (next === "new" ? "" : next.name)) return;
    unlessKept(() => (open.value = next));
  };
  const close = (name = here) => {
    open.value = null;
    setChanged(false);
    setTimeout(() => {
      const rows = [...(page.current?.querySelectorAll<HTMLElement>("[data-node]") ?? [])];
      (rows.find((r) => r.dataset.node === name) ?? page.current?.querySelector<HTMLElement>("[data-new]"))?.focus();
    });
  };
  const asked = asking.value;
  return (
    <div ref={page} class="flex items-start gap-4">
      <div class="flex min-w-0 flex-1 flex-col gap-3">
        <Engines />
        <header class="flex flex-wrap items-baseline gap-x-3 pt-3">
          <h2 class="text-base font-semibold">{t("nodes.others")}</h2>
          <p class="text-[0.8125rem] text-muted">{t("nodes.others_hint")}</p>
        </header>
        {nodesUnread.value && (
          <p role="status" class="text-[0.8125rem] text-bad">
            {t(all ? "nodes.stale" : "nodes.unread")}
          </p>
        )}
        {all ? (
          all.length ? (
            <ul class="overflow-hidden rounded-xl border border-line bg-surface">
              {all.map((node) => (
                <Line key={node.name} node={node} here={here === node.name} onOpen={() => show(node)} />
              ))}
            </ul>
          ) : (
            <p class="rounded-xl border border-line bg-surface px-4 py-8 text-center text-[0.8125rem] text-muted">{t("nodes.none")}</p>
          )
        ) : (
          !nodesUnread.value && <div aria-busy="true" class="h-32 animate-pulse rounded-xl border border-line bg-surface" />
        )}
        <div class={`grid gap-3 ${open.value ? "" : "lg:grid-cols-2"}`}>
          <Way icon={<MonitorDown size={18} aria-hidden="true" />} title={t("nodes.new_machine")} hint={t("nodes.new_machine_hint")}>
            <button type="button" onClick={() => (asking.value = "enrol")} class={BUTTON}>
              {t("nodes.get_command")}
            </button>
          </Way>
          <Way icon={<Link2 size={18} aria-hidden="true" />} title={t("nodes.running")} hint={t("nodes.running_hint")}>
            <button type="button" data-new onClick={() => show("new")} class={BUTTON}>
              {t("nodes.connect")}
            </button>
          </Way>
        </div>
      </div>
      {open.value && (
        <NodeForm
          key={here}
          node={open.value === "new" ? null : (all?.find((n) => n.name === here) ?? open.value)}
          onChanged={setChanged}
          onLeave={() => unlessKept(() => close())}
          onSaved={close}
          onRemove={(node) => (asking.value = { about: "remove", node })}
          onRotate={(node) => (asking.value = { about: "rotate", node })}
        />
      )}
      {asked === "enrol" ? (
        <EnrolDialog onClose={() => (asking.value = null)} />
      ) : (
        asked &&
        (asked.about === "rotate" ? (
          <RotateDialog node={asked.node} onClose={() => (asking.value = null)} />
        ) : (
          <RemoveNode
            node={asked.node}
            onClose={(done) => {
              asking.value = null;
              // The question gives the focus back first.
              if (done) setTimeout(() => close(""));
            }}
          />
        ))
      )}
      {question}
    </div>
  );
}

function Way(props: { icon: ComponentChildren; title: string; hint: string; children: ComponentChildren }) {
  return (
    <section class="flex flex-wrap items-center gap-3 rounded-xl border border-line bg-surface px-4 py-3 text-[0.8125rem]">
      <span class="flex size-9 shrink-0 items-center justify-center rounded-lg bg-raised text-muted">{props.icon}</span>
      <div class="min-w-0 flex-1 basis-52">
        <h3 class="font-semibold">{props.title}</h3>
        <p class="text-xs text-muted">{props.hint}</p>
      </div>
      {props.children}
    </section>
  );
}

function Line({ node, here, onOpen }: { node: Node; here: boolean; onOpen: () => void }) {
  const { name, url, health } = node;
  const { busy, failed, reason, run } = useSaving();
  const old = health.version && isOlder(health.version, status.value?.version ?? "");
  const facts = health.online
    ? [
        health.version && (old ? t("nodes.version_old", { version: health.version }) : t("nodes.version", { version: health.version })),
        health.engines?.join(", "),
        t("nodes.torrents", { count: health.torrents ?? 0, n: count(health.torrents ?? 0) }),
      ].filter(Boolean)
    : [];
  return (
    <li class={`border-t border-line first:border-t-0 ${here ? "bg-accent/20" : ""}`}>
      <div class="flex items-center gap-2 pr-3">
        <button
          type="button"
          data-node={name}
          aria-current={here || undefined}
          onClick={onOpen}
          class="flex min-w-0 flex-1 cursor-pointer items-center gap-3 py-2.5 pl-4 text-left text-xs text-muted -outline-offset-2 hover:text-text"
        >
          <span
            role="img"
            aria-label={t(health.online ? "nodes.online" : "nodes.offline")}
            class={`size-2 shrink-0 rounded-full ${health.online ? "bg-good" : "bg-bad"}`}
          />
          <span class="min-w-0 flex-1">
            <span class="block truncate text-sm font-semibold text-text">{name}</span>
            <span class="block truncate">{url}</span>
            {health.online ? (
              <span class={`block tabular-nums ${old ? "text-warn" : ""}`}>{facts.join(" · ")}</span>
            ) : (
              <span class="block text-bad wrap-anywhere">{problemWords(health.error)}</span>
            )}
          </span>
          <ChevronRight size={16} aria-hidden="true" class="shrink-0" />
        </button>
        {health.online && (
          <button type="button" aria-label={t("nodes.open_named", { name })} aria-disabled={busy.value} onClick={() => void run(() => openNode(name))} class={BUTTON}>
            {t("nodes.open")}
          </button>
        )}
      </div>
      {failed.value && (
        <p role="alert" class="px-4 pb-2.5 text-xs text-bad wrap-anywhere">
          {t("nodes.not_opened", { reason: reason.value })}
        </p>
      )}
    </li>
  );
}
