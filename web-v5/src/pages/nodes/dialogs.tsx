import { useSignal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useEffect, useRef } from "preact/hooks";
import { moment } from "../../format";
import { t } from "../../i18n";
import { restart } from "../../state/config";
import { enrol, type Node, removeNode, rotateKey } from "../../state/nodes";
import { isPrivate, mask } from "../../state/private";
import { copy } from "../../ui/copy";
import { Dialog, DialogButton } from "../../ui/dialog";
import { useSaving } from "../../ui/saving";

/** A text to take elsewhere. It can be selected by hand where copying is not let. */
function Taken({ text }: { text: string }) {
  const copied = useSignal<boolean | null>(null);
  const box = useRef<HTMLDivElement>(null);
  // What had the focus asked for it, and is gone.
  useEffect(() => box.current?.querySelector("button")?.focus(), []);
  return (
    <div ref={box} class="pt-3">
      <pre class="max-h-60 overflow-y-auto rounded-lg border border-line bg-page p-3 text-xs whitespace-pre-wrap select-all wrap-anywhere">{isPrivate.value ? "•".repeat(24) : text}</pre>
      <div class="flex items-center gap-3 pt-3">
        <DialogButton tone="main" onClick={async () => (copied.value = await copy(text))}>
          {t("nodes.copy")}
        </DialogButton>
        <p role="status" class={`text-[0.8125rem] ${copied.value === false ? "text-bad" : "text-muted"}`}>
          {copied.value === null ? "" : t(copied.value ? "nodes.copied" : "nodes.not_copied")}
        </p>
      </div>
    </div>
  );
}

const Problem = ({ children }: { children: ComponentChildren }) => (
  <p role="alert" class="pt-3 text-bad wrap-anywhere">
    {children}
  </p>
);

export function EnrolDialog({ onClose }: { onClose: () => void }) {
  const got = useSignal<{ command: string; expires_at: number } | null>(null);
  const { failed, reason, run } = useSaving();
  const ask = () => void run(async () => (got.value = await enrol()));
  useEffect(ask, []);
  return (
    <Dialog title={t("nodes.new_machine")} onClose={onClose}>
      <p>{t("nodes.enrol_body")}</p>
      {got.value ? (
        <>
          <Taken text={got.value.command} />
          <p class="pt-3 text-[0.8125rem] text-muted">{t("nodes.enrol_until", { time: moment(got.value.expires_at) })}</p>
        </>
      ) : failed.value ? (
        <>
          <Problem>{t("nodes.enrol_failed", { reason: reason.value })}</Problem>
          <button type="button" onClick={ask} class="cursor-pointer py-2 font-semibold text-accent hover:underline">
            {t("common.retry")}
          </button>
        </>
      ) : (
        <div aria-busy="true" class="mt-3 h-32 animate-pulse rounded-lg bg-raised" />
      )}
    </Dialog>
  );
}

export function RotateDialog({ node, onClose }: { node: Node; onClose: () => void }) {
  const got = useSignal<{ key: string; problem?: string } | null>(null);
  const { busy, failed, reason, run } = useSaving();
  const { name } = node;
  // The new key is told once: whoever asked has to see it.
  const close = () => !busy.value && onClose();
  if (got.value)
    return (
      <Dialog title={t("nodes.new_key", { name: mask.node(name) })} onClose={onClose}>
        <p>{t("nodes.new_key_body")}</p>
        {got.value.problem && <Problem>{t("nodes.new_key_unkept", { reason: got.value.problem })}</Problem>}
        <Taken text={got.value.key} />
      </Dialog>
    );
  return (
    <Dialog
      title={t("nodes.rotate_title", { name: mask.node(name) })}
      onClose={close}
      footer={
        <>
          <DialogButton tone="plain" autofocus busy={busy.value} onClick={close}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="main" busy={busy.value} onClick={() => void run(async () => (got.value = await rotateKey(name)))}>
            {t("nodes.rotate_do")}
          </DialogButton>
        </>
      }
    >
      <p>{t("nodes.rotate_body")}</p>
      {failed.value && <Problem>{t("nodes.not_rotated", { reason: reason.value })}</Problem>}
    </Dialog>
  );
}

/** Asks first, and stays open with the reason when it is refused. */
function Ask(props: { title: string; body: string; act: string; danger?: boolean; onAct: () => Promise<unknown>; onClose: (done: boolean) => void }) {
  const { busy, failed, reason, run } = useSaving();
  // What it does afterwards is about the page as it was asked from.
  const close = () => !busy.value && props.onClose(false);
  return (
    <Dialog
      title={props.title}
      onClose={close}
      footer={
        <>
          <DialogButton tone="plain" autofocus busy={busy.value} onClick={close}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone={props.danger ? "danger" : "main"} busy={busy.value} onClick={async () => (await run(props.onAct)) && props.onClose(true)}>
            {props.act}
          </DialogButton>
        </>
      }
    >
      <p>{props.body}</p>
      {failed.value && <Problem>{t("nodes.not_done", { reason: reason.value })}</Problem>}
    </Dialog>
  );
}

export const RemoveNode = ({ node, onClose }: { node: Node; onClose: (done: boolean) => void }) => (
  <Ask danger title={t("nodes.remove_title", { name: mask.node(node.name) })} body={t("nodes.remove_body")} act={t("nodes.remove_do")} onAct={() => removeNode(node.name)} onClose={onClose} />
);
export const RemoveEngine = ({ id, onAct, onClose }: { id: string; onAct: () => Promise<unknown>; onClose: (done: boolean) => void }) => (
  <Ask danger title={t("nodes.remove_engine_title", { name: id })} body={t("nodes.remove_engine_body")} act={t("nodes.remove_do")} onAct={onAct} onClose={onClose} />
);
export const RestartDialog = ({ onClose }: { onClose: (done: boolean) => void }) => (
  <Ask title={t("nodes.restart_title")} body={t("nodes.restart_body")} act={t("nodes.restart")} onAct={restart} onClose={onClose} />
);
