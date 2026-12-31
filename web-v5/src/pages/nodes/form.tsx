import { useSignal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useEffect, useId, useRef } from "preact/hooks";
import { count } from "../../format";
import { t } from "../../i18n";
import { isSecure, type Node, type NodeDraft, nodeDraft, nodes, NodeTaken, type NodeWrong, problemOf, saveNode, testNode, wrongNode } from "../../state/nodes";
import { mask } from "../../state/private";
import { phone } from "../../state/screen";
import { BUTTON } from "../../ui/button";
import { DialogButton } from "../../ui/dialog";
import { useSaving } from "../../ui/saving";
import { Side } from "../../ui/side";
import { TextInput } from "../../ui/text-input";
import { problemWords } from "./words";

const FIELD_OF: Record<NodeWrong, keyof NodeDraft> = { name: "name", url: "url", loopback: "url", pinned_url: "url", key: "key", fingerprint: "fingerprint", pinned: "fingerprint" };

/** Declares a node, or changes how it is reached. */
export function NodeForm(props: {
  node: Node | null;
  onChanged: (is: boolean) => void;
  onLeave: () => void;
  onSaved: (name: string) => void;
  /** It is saved, but the form stays open with more to save. */
  onKept: (node: Node) => void;
  onRemove: (node: Node) => void;
  onRotate: (node: Node) => void;
}) {
  const { node } = props;
  const id = useId();
  const start = useRef<NodeDraft>(null);
  start.current ??= nodeDraft(node);
  const draft = useSignal(start.current);
  /** The one the form was opened for: `node` moves with each read. */
  const was = useRef(node);
  const closed = useRef(false);
  useEffect(() => () => void (closed.current = true), []);
  const tried = useSignal(false);
  const saving = useSaving();
  const testing = useSaving();
  const tested = useSignal<{ of: string; found: Node["health"] } | null>(null);
  const d = draft.value;
  const now = JSON.stringify([d.url, d.key, d.fingerprint]);
  const wrong = tried.value ? wrongNode(d, was.current) : null;
  const badField = wrong && FIELD_OF[wrong];
  const put = (part: Partial<NodeDraft>) => {
    draft.value = { ...draft.value, ...part };
    saving.failed.value = testing.failed.value = false;
    props.onChanged(JSON.stringify(draft.value) !== JSON.stringify(start.current));
  };
  const sound = (first = wrongNode(d, was.current)) => {
    if (!first) return true;
    tried.value = true;
    document.getElementById(`${id}-${FIELD_OF[first]}`)?.focus();
    return false;
  };
  const test = async () => {
    // Its name says nothing to it.
    if (sound(wrongNode({ ...d, name: "-" }, was.current))) await testing.run(async () => (tested.value = { of: now, found: await testNode(draft.value) }));
  };
  const save = async () => {
    if (!sound()) return;
    let name = "";
    const sent = draft.value;
    const done = await saving.run(async () => {
      try {
        name = await saveNode(sent, was.current);
      } catch (e) {
        if (e instanceof NodeTaken) throw new Error(t("nodes.taken"));
        throw e instanceof Error && problemOf(e.message) ? new Error(problemWords(e.message)) : e;
      }
    });
    if (!done || closed.current) return;
    if (draft.value === sent) return props.onSaved(name);
    // Something was typed meanwhile: that is still to be saved.
    start.current = { ...sent, name, key: "" };
    was.current = nodes.value?.find((n) => n.name === name) ?? null;
    if (was.current) props.onKept(was.current);
    put({ key: draft.value.key === sent.key ? "" : draft.value.key });
  };
  const input = (name: keyof NodeDraft, label: string, hint: string, placeholder?: string) => (
    <div>
      <label for={`${id}-${name}`} class="mb-1 block font-semibold">
        {label}
      </label>
      <TextInput
        id={`${id}-${name}`}
        value={d[name]}
        placeholder={placeholder}
        invalid={badField === name}
        describedby={`${id}-${name}-hint`}
        onInput={(value) => put({ [name]: value })}
      />
      <p id={`${id}-${name}-hint`} class={`pt-1 text-xs ${badField === name ? "text-bad" : "text-muted"}`}>
        {wrong && badField === name ? t(`nodes.wrong_${wrong}`) : hint}
      </p>
    </div>
  );
  const found = tested.value?.of === now ? tested.value.found : null;
  const online = node?.health.online;
  return (
    <Side
      form={!node}
      title={(was.current && mask.node(was.current.name)) ?? t("nodes.connect_title")}
      onClose={props.onLeave}
      footer={
        <>
          {saving.failed.value && (
            <p role="alert" class="w-full text-[0.8125rem] text-bad wrap-anywhere">
              {t("cat.not_saved", { reason: saving.reason.value })}
            </p>
          )}
          {node && (
            <span class="mr-auto">
              <DialogButton tone="plain" onClick={() => props.onRemove(node)}>
                {t("nodes.remove")}
              </DialogButton>
            </span>
          )}
          {/* The cross does the same, and a phone has little room. */}
          {!phone.value && (
            <DialogButton tone="plain" onClick={props.onLeave}>
              {t("common.cancel")}
            </DialogButton>
          )}
          <DialogButton tone="main" busy={saving.busy.value} onClick={() => void save()}>
            {t(node ? "cat.save" : "nodes.connect")}
          </DialogButton>
        </>
      }
    >
      <form
        class="flex flex-col gap-4 text-[0.8125rem]"
        onSubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        {node && !online && <p class="rounded-lg bg-raised px-3 py-2.5 text-bad wrap-anywhere">{problemWords(node.health.error)}</p>}
        {input("name", t("cat.name"), t("nodes.name_hint"))}
        {input("url", t("nodes.url"), t("nodes.url_hint"), "https://10.0.0.2:8199")}
        {input("key", t("nodes.key"), t(node ? "nodes.key_hint_kept" : "nodes.key_hint"), node ? t("nodes.key_kept") : undefined)}
        {isSecure(d.url) && input("fingerprint", t("nodes.fingerprint"), t(was.current?.fingerprint ? "nodes.fingerprint_hint_kept" : "nodes.fingerprint_hint"))}
        {/* The key it has is not known here: without one there is nothing to test with, and saving tests too. */}
        {d.key.trim() && (
          <div class="flex flex-wrap items-center gap-3">
            <button type="button" aria-disabled={testing.busy.value} onClick={() => !testing.busy.value && void test()} class={BUTTON}>
              {t("nodes.test")}
            </button>
            <p role="status" class={`min-w-0 flex-1 basis-40 wrap-anywhere ${testing.failed.value || (found && !found.online) ? "text-bad" : found ? "text-good" : "text-muted"}`}>
              {testing.busy.value
                ? t("nodes.testing")
                : testing.failed.value
                  ? mask.text(testing.reason.value)
                  : found
                    ? found.online
                      ? t("nodes.answers", { version: found.version ?? "", engines: (found.engines ?? []).join(", "), count: found.torrents ?? 0, n: count(found.torrents ?? 0) })
                      : problemWords(found.error)
                    : t("nodes.not_tested")}
            </p>
          </div>
        )}
        {node && online && (
          <Aside>
            <div class="min-w-0 flex-1 basis-52">
              <h3 class="font-semibold">{t("nodes.rotate")}</h3>
              <p class="text-xs text-muted">{t("nodes.rotate_hint")}</p>
            </div>
            <button type="button" onClick={() => props.onRotate(node)} class={BUTTON}>
              {t("nodes.rotate_do")}
            </button>
          </Aside>
        )}
        <button type="submit" hidden />
      </form>
    </Side>
  );
}

const Aside = ({ children }: { children: ComponentChildren }) => <div class="flex flex-wrap items-center gap-3 border-t border-line pt-4">{children}</div>;
