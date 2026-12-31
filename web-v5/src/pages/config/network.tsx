import { CircleAlert, CircleCheck, TriangleAlert } from "lucide-preact";
import { useSignal } from "@preact/signals";
import { useEffect, useId } from "preact/hooks";
import { type Key, t } from "../../i18n";
import { every } from "../../state/drain";
import {
  type Checked,
  checkNetwork,
  enginesOf,
  form,
  givenPort,
  interfaces,
  type Mode,
  MODES,
  network,
  networkChanges,
  networkDraft,
  networkWrong,
  type Network as Net,
  readNetwork,
  saveNetwork,
  UNREADABLE,
  type Verdict,
} from "../../state/network";
import { BUTTON } from "../../ui/button";
import { useSaving } from "../../ui/saving";
import { Switch } from "../../ui/switch";
import { PICK } from "../../ui/value-fields";
import { Block } from "./list";
import { Section, Setting } from "./section";

const EVERY_MS = 30_000;
const set = (id: string, value: string | boolean) => void (networkDraft.value = { ...networkDraft.value, [id]: value });
const nameOf = (id: string) => (id === "race" ? t("nav.race") : id === "hoard" ? t("nav.hoard") : id);

export function Network() {
  const unread = useSignal(false);
  useEffect(
    () =>
      every(async () => {
        try {
          await readNetwork();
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
        {(now.warnings ?? []).map((w) => (
          <p key={w} class="flex items-start gap-2 pt-2 text-warn">
            <TriangleAlert size={16} class="mt-0.5 shrink-0" aria-hidden="true" />
            <span class="min-w-0 wrap-anywhere">{w}</span>
          </p>
        ))}
        {(now.env_overrides ?? []).map((e) => (
          <p key={e.name} class="pt-2 text-muted wrap-anywhere">
            {t("net.env", { name: e.name, value: e.value })}
          </p>
        ))}
      </Section>
      {mode === "gluetun" && <Gluetun />}
      {(mode === "socks5" || mode === "proxy_v2") && <Socks />}
      {mode === "proxy_v2" && <Relay />}
      <Engines now={now} mode={mode} />
      <Check />
    </>
  );
}

function Unconfirmed() {
  const { busy, failed, reason, run } = useSaving();
  const changed = networkChanges.value.length > 0;
  return (
    <div role="alert" class="mb-3 flex flex-wrap items-center gap-x-4 gap-y-2 rounded-lg border border-bad px-3.5 py-3">
      <div class="min-w-0 flex-1 basis-64">
        <p class="font-semibold">{t("net.unconfirmed")}</p>
        <p class="text-muted">{t("net.unconfirmed_about")}</p>
        {failed.value && <p class="pt-1 text-bad wrap-anywhere">{t("ip.failed", { reason: reason.value })}</p>}
      </div>
      {!changed && (
        <button type="button" aria-disabled={busy.value} onClick={() => void run(saveNetwork)} class={BUTTON}>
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
              <span class="block text-xs text-muted wrap-anywhere">{off ? refused : t(`net.${m}_about`)}</span>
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

/** A text the daemon keeps, with what is wrong with it. */
function Text(props: { id: string; name: string; hint?: string; secret?: boolean; figures?: boolean; placeholder?: string }) {
  const { id } = props;
  const own = useId();
  const wrong = networkWrong.value.get(id);
  return (
    <Setting
      name={props.name}
      hint={props.hint}
      labels={own}
      note={
        wrong && (
          <p id={`${own}-wrong`} class="text-xs text-bad">
            {t(wrong)}
          </p>
        )
      }
    >
      <input
        id={own}
        type={(props.secret ? "password" : "text") as "text"}
        value={String(form.value[id] ?? "")}
        placeholder={props.placeholder}
        inputMode={props.figures ? "numeric" : undefined}
        autocomplete={props.secret ? "new-password" : "off"}
        autocapitalize="none"
        spellcheck={false}
        aria-invalid={wrong !== undefined}
        aria-describedby={`${props.hint ? `${own}-hint` : ""} ${wrong ? `${own}-wrong` : ""}`.trim() || undefined}
        onInput={(e) => set(id, e.currentTarget.value)}
        class={`h-11 min-w-0 rounded-md border border-line-strong bg-page px-2.5 text-base aria-invalid:border-bad md:h-8.5 md:text-[0.8125rem] ${props.figures ? "w-24 text-right tabular-nums" : "w-full md:w-72"}`}
      />
    </Setting>
  );
}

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
      <Text id="gluetun_url" name={t("net.gluetun_url")} hint={t("net.gluetun_url_hint")} placeholder="http://127.0.0.1:8000" />
      <Text id="gluetun_api_key" name={t("net.gluetun_key")} hint={t("net.gluetun_key_hint")} secret />
    </Block>
  );
}

function Socks() {
  return (
    <Block title={t("net.socks")} about={t("net.socks_card")}>
      <Text id="socks5_host" name={t("net.socks_host")} />
      <Text id="socks5_port" name={t("net.socks_port")} figures placeholder="1080" />
      <Text id="socks5_user" name={t("net.socks_user")} hint={t("net.socks_user_hint")} />
      <Text id="socks5_pass" name={t("sign_in.password")} secret />
      <Text id="announce_proxy" name={t("net.announce_proxy")} hint={t("net.announce_proxy_hint")} />
      <Text id="announce_ip" name={t("net.announce_ip")} hint={t("net.announce_ip_hint")} />
    </Block>
  );
}

function Relay() {
  return (
    <Block title={t("net.relay")} about={t("net.relay_card")}>
      <Text id="race_proxy_v2_port" name={t("net.relay_race")} hint={t("net.relay_empty")} figures />
      <Text id="hoard_proxy_v2_port" name={t("net.relay_hoard")} hint={t("net.relay_empty")} figures />
      <Text id="proxy_v2_listen_addr" name={t("net.relay_address")} hint={t("net.relay_address_hint")} />
      <Text id="proxy_v2_trusted_sources" name={t("net.relay_sources")} hint={t("net.relay_sources_hint")} />
      <Text id="trusted_proxies" name={t("net.relay_only")} hint={t("net.relay_only_hint")} />
    </Block>
  );
}

function Engines({ now, mode }: { now: Net; mode: Mode }) {
  const verdicts = new Map(now.kill_switch.engines.map((v) => [v.engine, v]));
  // Those of WireGuard are made and named by the daemon.
  const pick = mode !== "wireguard" && now.bind_interface.supported;
  return (
    <Block title={t("config.engines")} about={t(mode === "wireguard" ? "net.engines_wireguard" : mode === "socks5" || mode === "proxy_v2" ? "net.engines_proxy" : "net.engines_about")}>
      {!now.bind_interface.supported && mode !== "wireguard" && now.bind_interface.reason && <p class="border-t border-line py-2.5 text-muted">{now.bind_interface.reason}</p>}
      {enginesOf(now).map((id) => (
        <Engine key={id} id={id} verdict={verdicts.get(id)} pick={pick} given={mode === now.mode ? givenPort(now, id) : null} />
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
  uncovered: { text: "net.uncovered", tone: "text-muted" },
  blocked: { text: "net.blocked", tone: "text-bad" },
};

function Engine({ id, verdict, pick, given }: { id: string; verdict?: Verdict; pick: boolean; given: number | null }) {
  const own = useId();
  const name = nameOf(id);
  const at = String(form.value[`interface:${id}`] ?? "");
  const wrong = networkWrong.value.get(`port:${id}`);
  const state = verdict && STATE[verdict.state];
  const known = [...new Set([at, ...interfaces.value])].filter(Boolean);
  return (
    <Setting
      group
      name={name}
      note={
        <>
          {state && <p class={`text-xs ${state.tone}`}>{t(state.text)}</p>}
          {verdict && verdict.blocked_now !== null && verdict.blocked_now !== verdict.blocked && <p class="text-xs text-warn">{t(verdict.blocked_now ? "net.blocked_now" : "net.blocked_later")}</p>}
          {at === UNREADABLE && <p class="text-xs text-bad">{t("net.unreadable")}</p>}
          {wrong && (
            <p id={`${own}-wrong`} class="text-xs text-bad">
              {t(wrong)}
            </p>
          )}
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
      {given ? (
        <p class="text-muted">{t("net.given_port", { port: given })}</p>
      ) : (
        <label class="flex items-center gap-2">
          <span class="text-muted">{t("net.port")}</span>
          <input
            value={String(form.value[`port:${id}`] ?? "")}
            inputMode="numeric"
            autocomplete="off"
            aria-invalid={wrong !== undefined}
            aria-describedby={wrong && `${own}-wrong`}
            onInput={(e) => set(`port:${id}`, e.currentTarget.value.trim())}
            class="h-11 w-20 rounded-md border border-line-strong bg-page px-2.5 text-right text-base tabular-nums aria-invalid:border-bad md:h-8.5 md:text-[0.8125rem]"
          />
        </label>
      )}
    </Setting>
  );
}

const CHECKED = { ok: { icon: CircleCheck, tone: "text-good" }, warn: { icon: TriangleAlert, tone: "text-warn" }, fail: { icon: CircleAlert, tone: "text-bad" } };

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
        {busy.value ? t("net.check_wait") : found.value ? t(found.value.some((r) => r.status === "fail") ? "net.check_bad" : "net.check_done") : ""}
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
                  <p class="font-semibold wrap-anywhere">{r.label}</p>
                  <p class="text-xs text-muted wrap-anywhere">{r.detail}</p>
                </div>
              </li>
            );
          })}
        </ul>
      )}
    </Block>
  );
}
