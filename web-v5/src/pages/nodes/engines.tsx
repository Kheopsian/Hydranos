import { useSignal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useEffect, useId, useRef } from "preact/hooks";
import { status } from "../../api/stream";
import type { Engine, Role } from "../../api/types";
import { count, NONE, speed } from "../../format";
import { t } from "../../i18n";
import { addEngine, type EngineDraft, type EngineWrong, forgetWaiting, NO_WAY_OUT, readInterfaces, removeEngine, stillWaiting, wrongEngine } from "../../state/nodes";
import { every } from "../../state/drain";
import { mask } from "../../state/private";
import { type Exit, exits, exitWords, forwardWords, type Inbound, inbound, readExits, readReach, reachUnread } from "../../state/reach";
import { BUTTON } from "../../ui/button";
import { Dialog, DialogButton } from "../../ui/dialog";
import { useSaving } from "../../ui/saving";
import { TextInput } from "../../ui/text-input";
import { PICK } from "../../ui/value-fields";
import { RemoveEngine } from "./dialogs";

const MINUTE = 60_000;
const nameOf = (id: string) => (id === "race" || id === "hoard" ? t(`nav.${id}`) : id);

/** What this instance runs. */
export function Engines() {
  const engines = status.value?.engines;
  const asking = useSignal<"add" | { remove: string } | null>(null);
  const asked = asking.value;
  const { added, removed } = stillWaiting(engines ?? []);
  const add = useRef<HTMLButtonElement>(null);
  const look = useSaving();
  useEffect(() => every(readReach, MINUTE / 2), []);
  useEffect(() => every(() => readExits().catch(() => {}), MINUTE), []);
  /** The setting that forbids it is the same for all. */
  const asksOutside = [...exits.value.values()].some((e) => e.exit_probe !== "off");
  const up = status.value?.uptime;
  useEffect(() => void (up !== undefined && forgetWaiting(up)), [up]);
  return (
    <>
      <header class="flex flex-wrap items-center gap-x-3 gap-y-2">
        <h2 class="text-base font-semibold">{t("nodes.this")}</h2>
        <p class="flex-auto text-[0.8125rem] text-muted">{engines && t("nodes.engines", { count: engines.length, n: count(engines.length) })}</p>
        {asksOutside && (
          <button type="button" aria-disabled={look.busy.value} onClick={() => void look.run(() => readExits(true))} class={BUTTON}>
            {t(look.busy.value ? "reach.looking" : "reach.look")}
          </button>
        )}
        {engines && (
          <button type="button" ref={add} onClick={() => (asking.value = "add")} class={BUTTON}>
            {t("nodes.add_engine")}
          </button>
        )}
      </header>
      {(look.failed.value || reachUnread.value) && (
        <p role="status" class="text-[0.8125rem] text-bad wrap-anywhere">
          {look.failed.value ? t("nodes.not_done", { reason: look.reason.value }) : t("reach.unread")}
        </p>
      )}
      {(added.length > 0 || removed.length > 0) && (
        <div role="status" class="flex flex-wrap items-center gap-3 rounded-lg bg-raised px-4 py-2.5 text-[0.8125rem]">
          <div class="min-w-0 flex-1 basis-60">
            {added.map(({ id, port }) => (
              <p key={id} class="wrap-anywhere">
                {t("nodes.waits_add", { name: id, port: String(port) })}{" "}
                <button type="button" aria-label={t("nodes.remove_engine", { name: id })} onClick={() => (asking.value = { remove: id })} class="cursor-pointer py-2.5 font-semibold text-accent hover:underline md:py-0">
                  {t("nodes.remove_do")}
                </button>
              </p>
            ))}
            {removed.length > 0 && <p class="wrap-anywhere">{t("nodes.waits_remove", { names: removed.join(", ") })}</p>}
          </div>
        </div>
      )}
      {engines ? (
        <ul class="grid gap-3 md:grid-cols-[repeat(auto-fit,minmax(21rem,1fr))]">
          {engines.map((engine) => (
            <Card key={engine.id} engine={engine} way={inbound.value.get(engine.id)} exit={exits.value.get(engine.id)} leaving={removed.includes(engine.id)} onRemove={() => (asking.value = { remove: engine.id })} />
          ))}
        </ul>
      ) : (
        <div aria-busy="true" class="h-32 animate-pulse rounded-xl border border-line bg-surface" />
      )}
      {asked === "add" ? (
        <AddEngine engines={engines ?? []} onClose={() => (asking.value = null)} />
      ) : (
        asked && (
          <RemoveEngine
            id={asked.remove}
            onAct={() => removeEngine(asked.remove)}
            onClose={(done) => {
              asking.value = null;
              // Its button is gone.
              if (done) setTimeout(() => add.current?.focus());
            }}
          />
        )
      )}
    </>
  );
}

function Card({ engine, way, exit, leaving, onRemove }: { engine: Engine; way: Inbound | undefined; exit: Exit | undefined; leaving: boolean; onRemove: () => void }) {
  const { id, role, listening, stats, listen_port, bind_interface, enable_ipv6 } = engine;
  const i2p = engine.network === "i2p";
  // Over I2P nothing listens on a port: it is the router that is joined.
  const up = i2p ? !!engine.i2p_connected : listening;
  const lost = bind_interface === NO_WAY_OUT;
  const own = id === "race" || id === "hoard";
  const facts: [string, string][] = [
    [t("header.upload"), speed(stats.upload_rate)],
    [t("nodes.peers"), count(stats.peers)],
    ...(i2p
      ? ([[t("nodes.network"), "I2P"], [t("nodes.sam"), mask.text(engine.i2p_sam ?? "") || NONE]] as [string, string][])
      : ([
          [t("nodes.port"), listen_port ? String(listen_port) : NONE],
          [t("nodes.interface"), lost ? t("nodes.interface_lost") : bind_interface || t("nodes.interface_any")],
          ["IPv6", t(enable_ipv6 ? "nodes.on" : "nodes.off")],
          ...(exit ? [[t("reach.exit"), exitOf(exit)]] : []),
        ] as [string, string][])),
  ];
  return (
    <li class="rounded-xl border border-line bg-surface px-4 py-3 text-[0.8125rem]">
      <div class="flex min-h-8 flex-wrap items-center gap-x-2.5 gap-y-1">
        <span aria-hidden="true" class={`size-2 shrink-0 rounded-full ${up ? "bg-good" : "bg-bad"}`} />
        <h3 class="text-sm font-semibold wrap-anywhere">{nameOf(id)}</h3>
        {!own && <span class="text-muted">{t(role === "race" ? "nav.race" : "nav.hoard")}</span>}
        <span class="text-muted tabular-nums">{t("nodes.torrents", { count: stats.torrents, n: count(stats.torrents) })}</span>
        <span class={`ml-auto ${up ? "text-muted" : "text-bad"}`}>{t(i2p ? (up ? "nodes.i2p_up" : "nodes.i2p_down") : up ? "nodes.listening" : "nodes.not_listening")}</span>
      </div>
      <div class="flex flex-wrap items-end justify-between gap-2">
        <dl class="flex min-w-0 flex-wrap gap-x-4 gap-y-2 pt-2.5 wide:gap-x-3 full:gap-x-5">
          {facts.map(([label, value]) => (
            <div key={label} class="flex flex-col">
              <dt class="text-xs text-muted">{label}</dt>
              <dd class="font-semibold tabular-nums wrap-anywhere">{value}</dd>
            </div>
          ))}
        </dl>
        {!own &&
          (leaving ? (
            <span class="ml-auto text-muted">{t("nodes.leaving")}</span>
          ) : (
            <button type="button" aria-label={t("nodes.remove_engine", { name: id })} onClick={onRemove} class={`ml-auto ${BUTTON}`}>
              {t("nodes.remove_do")}
            </button>
          ))}
      </div>
      {way && !i2p && <Way way={way} />}
    </li>
  );
}

function exitOf(exit: Exit): string {
  const found = exitWords(exit);
  return typeof found === "string" ? t(found) : found.map(mask.address).join(", ");
}

/** Whether peers can come in, and who opens the way. */
function Way({ way: { listening, inbound_peers: n, forward } }: { way: Inbound }) {
  // The card says already that nothing listens.
  if (!listening) return null;
  return (
    <p class="pt-2.5 text-xs text-muted wrap-anywhere">
      <span class={n ? "text-good" : ""}>{n ? t("reach.yes", { count: n, n: count(n) }) : t("reach.unproven")}</span> {t(...forwardWords(forward))}
    </p>
  );
}

function AddEngine({ engines, onClose }: { engines: readonly Engine[]; onClose: () => void }) {
  const id = useId();
  const draft = useSignal<EngineDraft>({ id: "", role: "hoard", port: "", interface: "", i2p: false, sam: "" });
  const tried = useSignal(false);
  const { busy, failed, reason, run } = useSaving();
  const net = useSignal<{ names: string[]; bindable: boolean } | null>(null);
  const reading = useSaving();
  /** Its button stays while it is pressed. */
  const again = useSignal(false);
  const read = async () => {
    if (await reading.run(async () => (net.value = await readInterfaces()))) {
      // It opens with the answer.
      if (again.value) setTimeout(() => document.getElementById(`${id}-interface`)?.focus());
      again.value = false;
    } else again.value = true;
  };
  useEffect(() => void read(), []);
  const d = draft.value;
  const wrong = tried.value ? wrongEngine(d, engines) : null;
  const put = (part: Partial<EngineDraft>) => (draft.value = { ...draft.value, ...part });
  const save = async () => {
    // Without the interfaces, nobody could choose the way out.
    if (!d.i2p && reading.busy.value) return;
    tried.value = true;
    const first = wrongEngine(draft.value, engines);
    if (first) return document.getElementById(`${id}-${FIELD_OF[first]}`)?.focus();
    if (await run(() => addEngine(draft.value))) onClose();
  };
  const row = (name: string, label: string, hint: string, control: ComponentChildren) => {
    const bad = wrong && FIELD_OF[wrong] === name;
    return (
      <div class="flex min-w-0 flex-col items-start">
        <label for={`${id}-${name}`} class="mb-1 font-semibold">
          {label}
        </label>
        {control}
        <p id={`${id}-${name}-hint`} class={`pt-1 text-xs ${bad ? "text-bad" : "text-muted"}`}>
          {bad ? t(`nodes.wrong_engine_${wrong}`) : hint}
        </p>
      </div>
    );
  };
  const field = (name: string) => ({ id: `${id}-${name}`, invalid: !!wrong && FIELD_OF[wrong] === name, describedby: `${id}-${name}-hint` });
  return (
    <Dialog
      title={t("nodes.add_engine")}
      onClose={onClose}
      footer={
        <>
          <DialogButton tone="plain" onClick={onClose}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="main" busy={busy.value || (!d.i2p && reading.busy.value)} onClick={() => void save()}>
            {t("nodes.add_do")}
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
        <p class="text-muted">{t("nodes.add_engine_body")}</p>
        <div class="grid gap-4 md:grid-cols-2">
          {row("id", t("cat.name"), t("nodes.engine_id_hint"), <TextInput {...field("id")} autofocus value={d.id} onInput={(id) => put({ id })} />)}
          {row(
            "role",
            t("nodes.role"),
            t(d.role === "race" ? "nodes.role_race" : "nodes.role_hoard"),
            <select id={`${id}-role`} aria-describedby={`${id}-role-hint`} value={d.role} onChange={(e) => put({ role: e.currentTarget.value as Role })} class={`${PICK} w-full`}>
              <option value="hoard">{t("nav.hoard")}</option>
              <option value="race">{t("nav.race")}</option>
            </select>,
          )}
          {row(
            "network",
            t("nodes.network"),
            t(d.i2p ? "nodes.network_i2p_hint" : "nodes.network_usual_hint"),
            <select id={`${id}-network`} aria-describedby={`${id}-network-hint`} value={d.i2p ? "i2p" : ""} onChange={(e) => put({ i2p: e.currentTarget.value === "i2p" })} class={`${PICK} w-full`}>
              <option value="">{t("nodes.network_usual")}</option>
              <option value="i2p">I2P</option>
            </select>,
          )}
          {d.i2p
            ? row("sam", t("nodes.sam"), t("nodes.sam_hint"), <TextInput {...field("sam")} value={d.sam} placeholder="127.0.0.1:7656" onInput={(sam) => put({ sam })} />)
            : row(
                "interface",
                t("nodes.interface"),
                t(reading.failed.value ? "nodes.interface_unread" : net.value?.bindable === false ? "nodes.interface_linux" : "nodes.interface_hint"),
                <select
                  id={`${id}-interface`}
                  aria-describedby={`${id}-interface-hint`}
                  disabled={!net.value?.bindable}
                  value={d.interface}
                  onChange={(e) => put({ interface: e.currentTarget.value })}
                  class={`${PICK} w-full disabled:opacity-60`}
                >
                  <option value="">{t("nodes.interface_role", { role: t(d.role === "race" ? "nav.race" : "nav.hoard") })}</option>
                  {net.value?.names.map((name) => (
                    <option key={name} value={name}>
                      {name}
                    </option>
                  ))}
                </select>,
              )}
          {row("port", t("nodes.port"), t("nodes.port_hint"), <TextInput {...field("port")} decimal value={d.port} onInput={(port) => put({ port })} class="w-28 text-right tabular-nums" />)}
        </div>
        {again.value && !d.i2p && (
          <button type="button" aria-disabled={reading.busy.value} onClick={() => void read()} class="cursor-pointer self-start py-1 font-semibold text-accent hover:underline">
            {t("nodes.interface_retry")}
          </button>
        )}
        {failed.value && (
          <p role="alert" class="text-bad wrap-anywhere">
            {t("nodes.not_added", { reason: reason.value })}
          </p>
        )}
        <button type="submit" hidden />
      </form>
    </Dialog>
  );
}
const FIELD_OF: Record<EngineWrong, string> = { id: "id", taken: "id", port: "port", port_taken: "port", sam: "sam" };
