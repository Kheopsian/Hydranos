import { expect, test } from "vitest";
import { newest, type Form } from "../src/state/config-part";
import { bodyOf, formOf, network, networkPart, type Network, wrongIn } from "../src/state/network";

const net = (over: Partial<Network> = {}, fields: Network["fields"] = {}): Network => ({
  mode: "direct",
  fields: {
    ...{ race_listen_port: 16171, hoard_listen_port: 16172, enable_ipv6: false, race_bind_interface: "eth0", hoard_bind_interface: "" },
    ...{ socks5_host: "", socks5_port: 0, socks5_user: "", socks5_pass: "", announce_proxy: "", announce_ip: "" },
    ...{ race_proxy_v2_port: 0, hoard_proxy_v2_port: 0, proxy_v2_listen_addr: "", proxy_v2_trusted_sources: [], trusted_proxies: [] },
    ...{ gluetun_port_forward: false, gluetun_url: "", gluetun_api_key: "********", gluetun_port_engine: "hoard" },
    ...fields,
  },
  env_overrides: null,
  mode_unconfirmed: false,
  warnings: null,
  extra_engines: [{ id: "vpn1", role: "hoard", bind_interface: "unreadable/key", listen_port: 16173 }],
  wireguard: { supported: true, reason: null },
  bind_interface: { supported: true, reason: null },
  kill_switch: { armed: false, engines: [] },
  ...over,
});

test("only what the mode has of its own is sent", () => {
  const was = net();
  expect(bodyOf({ ...formOf(was), socks5_host: "typed before", "port:race": "7000" }, was)).toEqual({
    mode: "direct",
    fields: { race_listen_port: 7000, hoard_listen_port: 16172, enable_ipv6: false, race_bind_interface: "eth0", hoard_bind_interface: "" },
    // What cannot be read is nobody's choice.
    extra_engines: [{ id: "vpn1", role: "hoard", listen_port: 16173 }],
  });
  const relay = bodyOf({ ...formOf(was), mode: "proxy_v2", race_proxy_v2_port: "9000", proxy_v2_trusted_sources: "192.0.2.1, 192.0.2.2" }, was).fields as Record<string, unknown>;
  expect([relay.race_proxy_v2_port, relay.hoard_proxy_v2_port, relay.proxy_v2_trusted_sources]).toEqual([9000, 0, ["192.0.2.1", "192.0.2.2"]]);
  // An empty list there means nobody, and is not what an empty field means.
  expect("trusted_proxies" in relay || "gluetun_url" in relay).toBe(false);
});

test("an interface that cannot be used here holds its engine, until it is taken out", () => {
  const was = net({ bind_interface: { supported: false, reason: "Linux only" } });
  const sent = (form: Form) => (bodyOf(form, was) as { fields: Record<string, unknown> }).fields;
  expect("race_bind_interface" in sent(formOf(was)) || "hoard_bind_interface" in sent(formOf(was))).toBe(false);
  expect(sent({ ...formOf(was), "interface:race": "" }).race_bind_interface).toBe("");
});

test("ports are numbers, and each has one engine", () => {
  const base = formOf(net());
  const engines = ["race", "hoard", "vpn1"];
  expect(wrongIn(base, engines).size).toBe(0);
  expect([...wrongIn({ ...base, "port:race": "0", "port:hoard": "16173" }, engines)]).toEqual([
    ["port:race", "net.wrong_port"],
    ["port:vpn1", "net.wrong_twice"],
  ]);
  expect([...wrongIn({ ...base, mode: "socks5", socks5_port: "x" }, engines).keys()]).toEqual(["socks5_port", "socks5_host"]);
  expect([...wrongIn({ ...base, mode: "proxy_v2" }, engines).keys()]).toEqual(["race_proxy_v2_port"]);
  expect([...wrongIn({ ...base, mode: "proxy_v2", hoard_proxy_v2_port: "16171" }, engines).values()]).toEqual(["net.wrong_twice"]);
});

test("what is typed for another mode is no change, and a port alone needs no restart", () => {
  const { draft, changes, later, form } = networkPart;
  network.value = net();
  draft.value = { mode: "socks5", socks5_host: "proxy" };
  expect([changes.value, later.value]).toEqual([["mode", "socks5_host"], true]);
  draft.value = { ...draft.value, mode: "direct", "port:race": "7000" };
  expect([changes.value, later.value, form.value.socks5_host]).toEqual([["port:race"], false, "proxy"]);
  network.value = null;
  draft.value = {};
});

test("an answer that comes after a newer one is dropped", async () => {
  const last = newest();
  const got: number[] = [];
  let late = (_: number) => {};
  const first = last(new Promise<number>((done) => (late = done)), (n) => got.push(n));
  await last(Promise.resolve(2), (n) => got.push(n));
  late(1);
  await first;
  expect(got).toEqual([2]);
});
