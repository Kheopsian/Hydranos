import { CircleAlert, CircleCheck, TriangleAlert } from "lucide-preact";
import { useSignal } from "@preact/signals";
import type { ComponentProps } from "preact";
import { useEffect, useId } from "preact/hooks";
import { type Key, t } from "../../i18n";
import { every } from "../../state/drain";
import { armedBy, egress, egressPart, readEgress } from "../../state/egress";
import {
  type Checked,
  checkNetwork,
  enginesOf,
  interfaces,
  type Mode,
  MODES,
  network,
  networkPart,
  type Network as Net,
  readNetwork,
  UNREADABLE,
  warnings,
  type Verdict,
} from "../../state/network";
import { mask } from "../../state/private";
import { readWireguard, wireguardPart } from "../../state/wireguard";
import { BUTTON } from "../../ui/button";
import { useSaving } from "../../ui/saving";
import { Switch } from "../../ui/switch";
import { PICK } from "../../ui/value-fields";
import { Block } from "./list";
import { KillSwitch, Requests } from "./kill-switch";
import { reread } from "./parts";
import { nameOf } from "./network-names";
import { PortField } from "./port-field";
import { Section, Setting } from "./section";
import { TextSetting } from "./text-setting";
import { Files, TunnelState, WayOut } from "./wireguard";

const EVERY_MS = 30_000;
const { form, set } = networkPart;

export function Network() {
  const unread = useSignal(false);
  useEffect(
    () =>
      every(async () => {
        try {
          await Promise.all([readNetwork(), readEgress(), readWireguard()]);
          unread.value = false;
        } catch {
          unread.value = true;
        }
      }, EVERY_MS),
    [],
  );
  const now = network.value;
  const trouble = unread.value && (
    <p role="alert" class="pb-2 text-bad">
      {t("net.unread")}
    </p>
  );
  if (!now)
    return (
      <Section id="network" title={t("config.network")}>
        {trouble || <p class="text-muted">{t("ip.reading")}</p>}
      </Section>
    );
  const mode = form.value.mode as Mode;
  return (
    <>
      <Section id="network" title={t("config.network")}>
        {trouble}
        {now.mode_unconfirmed && <Unconfirmed />}
        <Modes now={now} />
        {warnings.value.map((w) => (
          <p key={w} class="flex items-start gap-2 pt-2 text-warn">
            <TriangleAlert size={16} class="mt-0.5 shrink-0" aria-hidden="true" />
            <span class="min-w-0 wrap-anywhere">{mask.text(w)}</span>
          </p>
        ))}
        {(now.env_overrides ?? []).map((e) => (
          <p key={e.name} class="pt-2 text-muted wrap-anywhere">
            {t("net.env", { name: e.name, value: mask.text(e.value) })}
          </p>
        ))}
      </Section>
      {mode === "gluetun" && <Gluetun />}
      {(mode === "socks5" || mode === "proxy_v2") && <Socks />}
      {mode === "proxy_v2" && <Relay />}
      {mode === "wireguard" && <Files />}
      <Engines now={now} mode={mode} />
      <KillSwitch mode={mode} />
      <Requests />
      <Check />
    </>
  );
}

function Unconfirmed() {
  const { busy, failed, reason, run } = useSaving();
  const changed = networkPart.changes.value.length > 0;
  return (
    <div role="alert" class="mb-3 flex flex-wrap items-center gap-x-4 gap-y-2 rounded-lg border border-bad px-3.5 py-3">
      <div class="min-w-0 flex-1 basis-64">
        <p class="font-semibold">{t("net.unconfirmed")}</p>
        <p class="text-muted">{t("net.unconfirmed_about")}</p>
        {failed.value && <p class="pt-1 text-bad wrap-anywhere">{t("ip.failed", { reason: reason.value })}</p>}
      </div>
      {!changed && (
        <button type="button" aria-disabled={busy.value} onClick={() => void run(() => networkPart.save().finally(reread))} class={BUTTON}>
          {t("net.confirm")}
        </button>
      )}
    </div>
  );
}

function Modes({ now }: { now: Net }) {
  const chosen = form.value.mode;
  const refused = !now.wireguard.supported && now.mode !== "wireguard" ? (now.wireguard.reason ?? t("net.wireguard_not_here")) : "";
  return (
    <fieldset>
      <legend class="pb-1 text-muted">{t("net.modes")}</legend>
      {MODES.map((m) => {
        const off = m === "wireguard" && refused !== "";
        return (
          <label key={m} class="flex min-h-11 cursor-pointer items-start gap-3 border-t border-line py-2.5 has-disabled:cursor-default">
            <input type="radio" name="network-mode" value={m} checked={m === chosen} disabled={off} onChange={() => set("mode", m)} class="mt-0.5 size-4 shrink-0 accent-accent" />
            <span class="min-w-0">
              <span class="font-semibold">{t(`net.${m}`)}</span>
              <span class="block text-xs text-muted wrap-anywhere">{off ? mask.text(refused) : t(`net.${m}_about`)}</span>
            </span>
          </label>
        );
      })}
      {now.mode === "wireguard" && chosen !== "wireguard" && (
        <p role="status" class="border-t border-line pt-2 text-warn">
          {t("net.tunnels_down")}
        </p>
      )}
    </fieldset>
  );
}

const Text = (props: Omit<ComponentProps<typeof TextSetting>, "of">) => <TextSetting of={networkPart} {...props} />;

function Gluetun() {
  const on = form.value.gluetun_port_forward === true;
  const id = useId();
  return (
    <Block title={t("net.gluetun")} about={t("net.gluetun_card")}>
      <div class="border-t border-line">
        <Switch label={t("net.gluetun_port")} hint={t("net.gluetun_port_hint")} on={on} onChange={(v) => set("gluetun_port_forward", v)} />
      </div>
      <Setting name={t("net.gluetun_engine")} hint={t("net.gluetun_engine_hint")} labels={id}>
        <select id={id} aria-describedby={`${id}-hint`} value={String(form.value.gluetun_port_engine)} onChange={(e) => set("gluetun_port_engine", e.currentTarget.value)} class={PICK}>
          <option value="hoard">{t("nav.hoard")}</option>
          <option value="race">{t("nav.race")}</option>
        </select>
      </Setting>
      <Text field="gluetun_url" name={t("net.gluetun_url")} hint={t("net.gluetun_url_hint")} placeholder="http://127.0.0.1:8000" />
      <Text field="gluetun_api_key" name={t("net.gluetun_key")} hint={t("net.gluetun_key_hint")} secret />
    </Block>
  );
}

function Socks() {
  return (
    <Block title={t("net.socks")} about={t("net.socks_card")}>
      <Text field="socks5_host" name={t("net.socks_host")} />
      <Text field="socks5_port" name={t("net.socks_port")} figures placeholder="1080" />
      <Text field="socks5_user" name={t("net.socks_user")} hint={t("net.socks_user_hint")} />
      <Text field="socks5_pass" name={t("sign_in.password")} secret />
      <Text field="announce_proxy" name={t("net.announce_proxy")} hint={t("net.announce_proxy_hint")} />
      <Text field="announce_ip" name={t("net.announce_ip")} hint={t("net.announce_ip_hint")} />
    </Block>
  );
}

function Relay() {
  return (
    <Block title={t("net.relay")} about={t("net.relay_card")}>
      <Text field="race_proxy_v2_port" name={t("net.relay_race")} hint={t("net.relay_empty")} figures />
      <Text field="hoard_proxy_v2_port" name={t("net.relay_hoard")} hint={t("net.relay_empty")} figures />
      <Text field="proxy_v2_listen_addr" name={t("net.relay_address")} hint={t("net.relay_address_hint")} />
      <Text field="proxy_v2_trusted_sources" name={t("net.relay_sources")} hint={t("net.relay_sources_hint")} />
      <Text field="trusted_proxies" name={t("net.relay_only")} hint={t("net.relay_only_hint")} />
    </Block>
  );
}

function Engines({ now, mode }: { now: Net; mode: Mode }) {
  const verdicts = new Map(now.kill_switch.engines.map((v) => [v.engine, v]));
  // What it said was of the choices in use.
  const typed = (id: string) =>
    networkPart.changes.value.some((f) => f === "mode" || f === `interface:${id}`) || wireguardPart.changes.value.includes(`way:${id}`) || egressPart.changes.value.some((f) => f === "kill" || f === `direct:${id}`);
  return (
    <Block title={t("config.engines")} about={t(mode === "wireguard" ? "net.engines_wireguard" : mode === "socks5" || mode === "proxy_v2" ? "net.engines_proxy" : "net.engines_about")}>
      {!now.bind_interface.supported && mode !== "wireguard" && now.bind_interface.reason && <p class="border-t border-line py-2.5 text-muted">{mask.text(now.bind_interface.reason)}</p>}
      {enginesOf(now).map((id) => (
        <Engine key={id} id={id} verdict={typed(id) ? undefined : verdicts.get(id)} mode={mode} supported={now.bind_interface.supported} saved={mode === now.mode} />
      ))}
      <div class="border-t border-line">
        <Switch label={t("net.ipv6")} hint={t("net.ipv6_hint")} on={form.value.enable_ipv6 === true} onChange={(v) => set("enable_ipv6", v)} />
      </div>
    </Block>
  );
}

const STATE: Readonly<Record<Verdict["state"], { text: Key; tone: string }>> = {
  covered: { text: "net.covered", tone: "text-muted" },
  direct: { text: "net.on_purpose", tone: "text-muted" },
  uncovered: { text: "net.uncovered", tone: "text-bad" },
  blocked: { text: "net.blocked", tone: "text-bad" },
};

function Engine({ id, verdict, mode, supported, saved }: { id: string; verdict?: Verdict; mode: Mode; supported: boolean; /** The mode shown is the one in use. */ saved: boolean }) {
  const tunnels = mode === "wireguard";
  const name = nameOf(id);
  const at = String(form.value[`interface:${id}`] ?? "");
  const was = String(networkPart.saved.value[`interface:${id}`] ?? "");
  // The daemon counts one it cannot read as held.
  const state = verdict && at !== UNREADABLE ? STATE[verdict.state] : undefined;
  // It has one, and it is not the one it needs.
  const beside = verdict?.state === "blocked" && !tunnels && at !== "";
  const known = [...new Set([was, at, ...(supported ? interfaces.value : [])])].filter(Boolean);
  // Those of WireGuard are made and named by the daemon. One that cannot be used here can still be taken out.
  const pick = !tunnels && (supported || known.length > 0);
  return (
    <Setting
      group
      name={name}
      note={
        <>
          {state && <p class={`text-xs ${state.tone}`}>{t(beside ? "net.blocked_beside" : state.text)}</p>}
          {/* The state of a tunnel says its own. */}
          {!tunnels &&
            verdict?.gaps.map((gap) => (
              <p key={gap} lang="en" class="text-xs text-warn wrap-anywhere">
                {mask.text(gap)}
              </p>
            ))}
          {verdict && verdict.blocked_now !== null && verdict.blocked_now !== verdict.blocked && <p class="text-xs text-warn">{t(verdict.blocked_now ? "net.blocked_now" : "net.blocked_later")}</p>}
          {at === UNREADABLE && <p class="text-xs text-bad">{t("net.unreadable")}</p>}
          {tunnels && <TunnelState id={id} saved={saved} held={egress.value ? armedBy(egressPart.form.value, mode) : null} />}
        </>
      }
    >
      {pick && (
        <label class="flex items-center gap-2">
          <span class="text-muted">{t("net.interface")}</span>
          <select value={at} onChange={(e) => set(`interface:${id}`, e.currentTarget.value)} class={`${PICK} max-w-48`}>
            <option value="">{t("net.default_route")}</option>
            {known.map((i) => (
              <option key={i} value={i}>
                {i === UNREADABLE ? t("net.unreadable_short") : i}
              </option>
            ))}
          </select>
        </label>
      )}
      {tunnels ? (
        <WayOut id={id} listens={<PortField of={networkPart} field={`port:${id}`} />} />
      ) : (
        <PortField of={networkPart} field={`port:${id}`} />
      )}
    </Setting>
  );
}

const CHECKED = { ok: { icon: CircleCheck, tone: "text-good" }, warn: { icon: TriangleAlert, tone: "text-warn" }, fail: { icon: CircleAlert, tone: "text-bad" } };

/** Whether peers come in says nothing of a leak. */
const outcomeOf = (found: readonly Checked[]): Key =>
  found.some((r) => r.status === "fail") ? "net.check_bad" : found.some((r) => r.status === "warn" && !r.id.startsWith("inbound_")) ? "net.check_unsure" : "net.check_done";

function Check() {
  const found = useSignal<readonly Checked[] | null>(null);
  const { busy, failed, reason, run } = useSaving();
  const go = () =>
    void run(async () => {
      found.value = null;
      found.value = await checkNetwork();
    });
  return (
    <Block
      title={t("net.check")}
      about={t("net.check_about")}
      actions={
        <button type="button" aria-disabled={busy.value} onClick={go} class={BUTTON}>
          {t(busy.value ? "net.checking" : "net.check_go")}
        </button>
      }
    >
      <p role="status" class="border-t border-line pt-2.5 text-muted empty:hidden">
        {busy.value ? t("net.check_wait") : found.value ? t(outcomeOf(found.value)) : ""}
      </p>
      {failed.value && (
        <p role="alert" class="border-t border-line pt-2.5 text-bad wrap-anywhere">
          {t("ip.failed", { reason: reason.value })}
        </p>
      )}
      {found.value && (
        <ul class="pt-1">
          {found.value.map((r) => {
            const { icon: Icon, tone } = CHECKED[r.status] ?? CHECKED.warn;
            return (
              <li key={r.id} class="flex items-start gap-2.5 border-t border-line py-2.5 first:border-t-0">
                <Icon size={16} class={`mt-0.5 shrink-0 ${tone}`} aria-label={t(`net.check_${r.status}`)} />
                <div class="min-w-0">
                  <p class="font-semibold wrap-anywhere">{mask.text(r.label)}</p>
                  <p class="text-xs text-muted wrap-anywhere">{mask.text(r.detail)}</p>
                </div>
              </li>
            );
          })}
        </ul>
      )}
    </Block>
  );
}
