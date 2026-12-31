import { useSignal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useId, useRef } from "preact/hooks";
import { count } from "../../format";
import { t } from "../../i18n";
import { isSecure, type Node, type NodeDraft, nodeDraft, NodeTaken, type NodeWrong, problemOf, saveNode, testNode, wrongNode } from "../../state/nodes";
import { phone } from "../../state/screen";
import { DialogButton } from "../../ui/dialog";
import { useSaving } from "../../ui/saving";
import { Side } from "../../ui/side";
import { TextInput } from "../../ui/text-input";
import { BUTTON, problemWords } from "./index";

/** Declares a node, or changes how it is reached. */
export function NodeForm(props: {
  node: Node | null;
  onChanged: (is: boolean) => void;
  onLeave: () => void;
  onSaved: (name: string) => void;
  onRemove: (node: Node) => void;
  onRotate: (node: Node) => void;
}) {
  const { node } = props;
  const id = useId();
  const start = useRef<NodeDraft>(null);
  start.current ??= nodeDraft(node);
  const draft = useSignal(start.current);
  /** The one the form was opened for: `node` moves with each read. */
  const was = useRef(node).current;
  const tried = useSignal(false);
  const saving = useSaving();
  const testing = useSaving();
  const tested = useSignal<{ of: string; found: Node["health"] } | null>(null);
  const d = draft.value;
  const now = JSON.stringify([d.url, d.key, d.fingerprint]);
  const wrong = tried.value ? wrongNode(d, was) : null;
  const put = (part: Partial<NodeDraft>) => {
    draft.value = { ...draft.value, ...part };
    saving.failed.value = testing.failed.value = false;
    props.onChanged(JSON.stringify(draft.value) !== JSON.stringify(start.current));
  };
  const sound = (first = wrongNode(d, was)) => {
    if (!first) return true;
    tried.value = true;
    document.getElementById(`${id}-${first === "loopback" ? "url" : first}`)?.focus();
    return false;
  };
  const test = async () => {
    // Its name says nothing to it.
    if (sound(wrongNode({ ...d, name: "-" }, was))) await testing.run(async () => (tested.value = { of: now, found: await testNode(draft.value) }));
  };
  const save = async () => {
    if (!sound()) return;
    let name = "";
    const done = await saving.run(async () => {
      try {
        name = await saveNode(draft.value, was);
      } catch (e) {
        if (e instanceof NodeTaken) throw new Error(t("nodes.taken"));
        throw e instanceof Error && problemOf(e.message) ? new Error(problemWords(e.message)) : e;
      }
    });
    if (done) props.onSaved(name);
  };
  const field = (name: NodeWrong, hint: string) => (
    <p id={`${id}-${name}-hint`} class={`pt-1 text-xs ${wrong === name || (name === "url" && wrong === "loopback") ? "text-bad" : "text-muted"}`}>
      {wrong === name ? t(`nodes.wrong_${name}`) : name === "url" && wrong === "loopback" ? t("nodes.wrong_loopback") : hint}
    </p>
  );
  const input = (name: "name" | "url" | "key" | "fingerprint", label: string, hint: string, placeholder?: string) => (
    <div>
      <label for={`${id}-${name}`} class="mb-1 block font-semibold">
        {label}
      </label>
      <TextInput
        id={`${id}-${name}`}
        value={d[name]}
        placeholder={placeholder}
        invalid={wrong === name || (name === "url" && wrong === "loopback")}
        describedby={`${id}-${name}-hint`}
        onInput={(value) => put({ [name]: value })}
      />
      {field(name, hint)}
    </div>
  );
  const found = tested.value?.of === now ? tested.value.found : null;
  const online = node?.health.online;
  return (
    <Side
      form={!node}
      title={was?.name ?? t("nodes.connect_title")}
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
        {isSecure(d.url) && input("fingerprint", t("nodes.fingerprint"), t(was?.fingerprint ? "nodes.fingerprint_hint_kept" : "nodes.fingerprint_hint"))}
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
                  ? testing.reason.value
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
