import { useEffect } from "preact/hooks";
import { status } from "../../../api/stream";
import { count } from "../../../format";
import { type Key, t } from "../../../i18n";
import { countOf, type Selection, type TorrentPicks } from "../../../state/selection";
import { nodes, nodesUnread, readNodes, type Target, targets } from "../../../state/send";
import { run } from "../../../state/tasks";
import { Dialog, DialogButton } from "../../dialog";
import { MENU_ITEM } from "../../menu";

/** The engines what is selected can move to, or be seeded from as well. */
export function SendChoice(props: { picks: TorrentPicks; close: () => void; ask: (target: Target) => void }) {
  const { picks, close } = props;
  useEffect(() => void readNodes(), []);
  const now = picks.now.value;
  const all = nodes.value;
  const { move, copy } = targets(now, status.value?.engines ?? [], all ?? [], picks.view);
  const press = (target: Target) => {
    if (target.leaves) return props.ask(target);
    close();
    void run(target.action, picks.now.value, picks, target.params, target.label);
  };
  const group = (title: Key, some: readonly Target[]) =>
    some.length > 0 && (
      <div>
        <p class="px-2 pb-1 text-xs font-semibold text-muted">{t(title)}</p>
        <ul aria-label={t(title)}>
          {some.map((target) => (
            <li key={target.label}>
              <button type="button" onClick={() => press(target)} class={MENU_ITEM}>
                <span class="min-w-0 flex-1 truncate">{target.label}</span>
                <span class="shrink-0 text-xs font-normal text-muted">{t(target.sent ? "send.sent" : "send.same")}</span>
              </button>
            </li>
          ))}
        </ul>
      </div>
    );
  const down = (all ?? []).filter((n) => !n.health.online).map((n) => n.name);
  const words = nodesUnread.value
    ? t("send.unread")
    : !all
      ? t("send.reading")
      : down.length
        ? t("send.down", { count: down.length, names: down.join(", ") })
        : !move.length && !copy.length
          ? t("send.nowhere")
          : "";
  return (
    <>
      {group("send.move", move)}
      {group("send.copy", copy)}
      <p role="status" class="px-2 text-xs text-muted empty:-mt-2">
        {words}
      </p>
    </>
  );
}

/** Asked before a move that ends with the files here deleted. */
export function LeaveDialog(props: { picks: TorrentPicks; selection: Selection; target: Target; onClose: () => void }) {
  const { selection, target, onClose } = props;
  const n = countOf(selection);
  const go = () => {
    onClose();
    void run(target.action, selection, props.picks, target.params, target.label);
  };
  return (
    <Dialog
      title={t("send.leave", { count: n, n: count(n), to: target.label })}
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
      <p>{t("send.leave_hint", { node: target.leaves ?? "" })}</p>
      <p class="mt-2 text-muted">{t("send.leave_late")}</p>
    </Dialog>
  );
}
