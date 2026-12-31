import { useSignal } from "@preact/signals";
import { useEffect } from "preact/hooks";
import { status } from "../../../api/stream";
import { count } from "../../../format";
import { type Key, t } from "../../../i18n";
import { mask } from "../../../state/private";
import { countOf, type Selection, type TorrentPicks } from "../../../state/selection";
import { type Kind, type Node, nodes, nodesUnread, readNodes, type Target, targets } from "../../../state/send";
import { run } from "../../../state/tasks";
import { Dialog, DialogButton } from "../../dialog";
import { MENU_ITEM } from "../../menu";

/** The nodes come last: they are read after the menu opened, and must not push a line under the pointer. */
const GROUPS: readonly (readonly [Kind, Key])[] = [
  ["move", "send.move"],
  ["copy", "send.copy"],
  ["leave", "send.leave"],
  ["send", "send.send"],
  ["bring", "send.bring"],
];

/** A target as it is drawn. The task is told the real one: its texts are masked when they are drawn. */
const labelled = ({ label, params: { node, engine } }: Target) => (node ? `${mask.node(node)}: ${engine}` : label);

/** The engines what is selected can move to, or be seeded from as well. */
export function SendChoice(props: { picks: TorrentPicks; close: () => void; ask: (target: Target) => void }) {
  const { picks, close } = props;
  // Those known when it opened stay as they are, for the same reason.
  const all = useSignal<readonly Node[] | null>(nodes.peek());
  useEffect(() => void readNodes().then(() => (all.value ??= nodes.value)), []);
  const some = targets(picks.now.value, status.value?.engines ?? [], all.value ?? [], picks.view);
  const press = (target: Target) => {
    if (target.kind === "leave") return props.ask(target);
    close();
    void run(target.action, picks.now.value, picks, target.params, target.label);
  };
  const down = (all.value ?? []).filter((n) => n.enabled && !n.health.online).map((n) => n.name);
  const words = !all.value
    ? [t(nodesUnread.value ? "send.unread" : "send.reading")]
    : [
        !some.length && t("send.nowhere"),
        down.length > 0 && t("send.down", { count: down.length, names: down.map(mask.node).join(", ") }),
      ];
  return (
    <>
      {GROUPS.map(([kind, title]) => {
        const mine = some.filter((target) => target.kind === kind);
        return (
          mine.length > 0 && (
            <div key={kind}>
              <p class="px-2 pb-1 text-xs font-semibold text-muted">{t(title)}</p>
              <ul aria-label={t(title)}>
                {mine.map((target) => (
                  <li key={target.label}>
                    <button type="button" onClick={() => press(target)} class={MENU_ITEM}>
                      <span class="min-w-0 flex-1 truncate">{labelled(target)}</span>
                    </button>
                  </li>
                ))}
              </ul>
            </div>
          )
        );
      })}
      <p role="status" class="px-2 text-xs text-muted empty:-mt-2">
        {words.filter(Boolean).join(" ")}
      </p>
    </>
  );
}

/** Asked before a move that ends with the files here deleted. */
export function LeaveDialog(props: { picks: TorrentPicks; selection: Selection; target: Target; onClose: () => void }) {
  const { selection, target, onClose } = props;
  const n = countOf(selection);
  const stopped = selection.by === "rows" && [...selection.rows.values()].some((r) => r.stopped);
  const go = () => {
    onClose();
    void run(target.action, selection, props.picks, target.params, target.label);
  };
  return (
    <Dialog
      title={t("send.leave_title", { count: n, n: count(n), to: labelled(target) })}
      onClose={onClose}
      footer={
        <>
          <DialogButton tone="plain" autofocus onClick={onClose}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="danger" onClick={go}>
            {t("send.leave_go")}
          </DialogButton>
        </>
      }
    >
      <div class="flex flex-col gap-2">
        <p>{t("send.leave_hint", { node: mask.node(target.params.node ?? "") })}</p>
        {stopped && <p class="font-semibold">{t("send.leave_stopped")}</p>}
        {selection.by === "filters" && <p>{t("send.leave_here")}</p>}
        <p class="text-muted">{t("send.leave_late")}</p>
      </div>
    </Dialog>
  );
}
