import type { ComponentProps } from "preact";
import { useId } from "preact/hooks";
import { type Key, t } from "../../i18n";
import { armedBy, asksDirect, egress, egressPart, type Egress } from "../../state/egress";
import { interfaces, type Mode, networkPart } from "../../state/network";
import { Switch } from "../../ui/switch";
import { PICK } from "../../ui/value-fields";
import { Block } from "./list";
import { nameOf } from "./network-names";
import { Setting } from "./section";
import { TextSetting } from "./text-setting";

const { form, set } = egressPart;
const Text = (props: Omit<ComponentProps<typeof TextSetting>, "of">) => <TextSetting of={egressPart} {...props} />;

function Choice(props: { field: string; name: string; hint: string; options: readonly (readonly [value: string, label: string])[] }) {
  const id = useId();
  const at = String(form.value[props.field] ?? "");
  // One that is gone stays shown: saving must not change it unseen.
  const options = props.options.some(([value]) => value === at) ? props.options : [...props.options, [at, at] as const];
  return (
    <Setting name={props.name} hint={props.hint} labels={id}>
      <select id={id} aria-describedby={`${id}-hint`} value={at} onChange={(e) => set(props.field, e.currentTarget.value)} class={`${PICK} max-w-full`}>
        {options.map(([value, label]) => (
          <option key={value} value={value}>
            {label}
          </option>
        ))}
      </select>
    </Setting>
  );
}

/** What keeps an engine from leaving by the default route when it was meant to leave by something else. */
export function KillSwitch({ mode }: { mode: Mode }) {
  const now = egress.value;
  if (!now) return null;
  const armed = armedBy(form.value, mode);
  const each = asksDirect(mode) ? now.engines.filter((e) => armed || e.allow_direct || form.value[`direct:${e.engine}`]) : [];
  return (
    <Block title={t("kill.title")} about={t("kill.about")}>
      <Choice
        field="kill"
        name={t("kill.when")}
        hint={t(mode === "gluetun" ? (armed ? "kill.gluetun_armed" : "kill.gluetun_disarmed") : armed ? "kill.armed" : "kill.disarmed")}
        options={[
          ["auto", t(mode === "direct" ? "kill.auto_off" : "kill.auto_on")],
          ["on", t("kill.on")],
          ["off", t("kill.off")],
        ]}
      />
      {each.map(({ engine }) => (
        <div key={engine} class="border-t border-line">
          <Switch
            label={t("kill.allow", { engine: nameOf(engine) })}
            hint={t("kill.allow_hint")}
            on={form.value[`direct:${engine}`] === true}
            onChange={(on) => set(`direct:${engine}`, on)}
          />
        </div>
      ))}
      {now.not_covered.length > 0 && (
        <details class="border-t border-line pt-2.5">
          <summary class="cursor-pointer text-muted">{t("kill.not_covered")}</summary>
          <ul lang="en" class="list-disc pt-1.5 pl-5 text-xs text-muted">
            {now.not_covered.map((line) => (
              <li key={line}>{line}</li>
            ))}
          </ul>
        </details>
      )}
    </Block>
  );
}

const VIA: Readonly<Record<string, Key>> = {
  direct: "req.via_direct",
  proxy: "req.via_proxy",
  engine_tunnel: "req.via_tunnel",
  engine_proxy: "req.via_engine_proxy",
  engine_interface: "req.via_interface",
  engine_direct: "req.via_engine_direct",
  gluetun: "req.via_gluetun",
};
const viaOf = ({ via_kind, via_engine, bind_interface }: Egress["daemon"]) =>
  bind_interface && (via_kind === "direct" || via_kind === "gluetun") ? t("req.via_own", { name: bind_interface }) : t(VIA[via_kind] ?? "req.via_nothing", { engine: nameOf(via_engine ?? "") });

/** Where Hydranos itself goes out: tracker and block lists, updates, webhooks, .torrent links. */
export function Requests() {
  const now = egress.value;
  if (!now) return null;
  const at = String(form.value.egress);
  // Followed too by those that go as the engines do, where these leave by the default route.
  const { mode } = networkPart.form.value;
  const own = at === "direct" || at === "proxy" || (at === "auto" && (mode === "direct" || mode === "gluetun" || form.value.bind_interface !== "" || now.daemon.bind_interface !== ""));
  return (
    <Block title={t("req.title")} about={t("req.about")}>
      {/* Said of the mode in use. */}
      {!networkPart.changes.value.includes("mode") && <p class="border-t border-line py-2.5">{viaOf(now.daemon)}</p>}
      {now.daemon.error && (
        <p role="alert" class="pb-2.5 text-bad wrap-anywhere">
          {t("req.refused", { reason: now.daemon.error })}
        </p>
      )}
      <Choice
        field="egress"
        name={t("req.by")}
        hint={t("req.by_hint")}
        options={[
          ["auto", t("req.auto")],
          ["direct", t("net.default_route")],
          ["proxy", t("req.proxy")],
          ...now.engines.map(({ engine }) => [`engine:${engine}`, t("req.as_engine", { engine: nameOf(engine) })] as const),
        ]}
      />
      {at === "proxy" && (
        <>
          <Text field="socks5_host" name={t("net.socks_host")} />
          <Text field="socks5_port" name={t("net.socks_port")} figures />
          <Text field="socks5_user" name={t("net.socks_user")} hint={t("net.socks_user_hint")} />
          <Text field="socks5_pass" name={t("sign_in.password")} secret />
        </>
      )}
      {own && (
        <Choice
          field="bind_interface"
          name={t("net.interface")}
          hint={t(at === "proxy" ? "req.interface_proxy" : "req.interface_direct")}
          options={[["", t("net.default_route")], ...interfaces.value.map((i) => [i, i] as const)]}
        />
      )}
      <Text field="bypass" name={t("req.bypass")} hint={t("req.bypass_hint")} placeholder="192.168.1.0/24, prowlarr" />
    </Block>
  );
}
