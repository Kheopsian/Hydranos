import { expect, test } from "vitest";
import { network, networkPart } from "../src/state/network";
import { portBy, type WireGuard, wireguard, wireguardBody, wireguardForm, wireguardPart, wireguardWrong } from "../src/state/wireguard";

const now: WireGuard = {
  configs: [{ name: "a.conf" }, { name: "b.conf" }, { name: "bad.conf", error: "no peer" }],
  engines: {
    race: { assignment: "tunnel", config_file: "a.conf", provider: "proton", manual_port: 0, port_forward: "" },
    hoard: { assignment: "direct", config_file: "", provider: "airvpn", manual_port: 0, port_forward: "off" },
  },
  providers: [
    { ID: "airvpn", Label: "AirVPN", PortForward: "manual" },
    { ID: "proton", Label: "Proton VPN", PortForward: "natpmp" },
  ],
  tunnels: null,
};
const form = wireguardForm(now);

test("each engine is sent with its tunnel, its provider and the port that was typed", () => {
  expect(wireguardBody({ ...form, "way:race": "", "way:hoard": "file:b.conf", "given:hoard": "4000" }, now).engines).toEqual([
    { engine_id: "race", assignment: "none", config_file: "", provider: "proton", manual_port: 0, port_forward: "" },
    // The file says no port is taken from this provider, and it did not change.
    { engine_id: "hoard", assignment: "tunnel", config_file: "b.conf", provider: "airvpn", manual_port: 0, port_forward: "off" },
  ]);
});

test("the provider says how the port is had, and the file can say otherwise until the provider changes", () => {
  const by = (more: Record<string, string>) => portBy({ ...form, ...more }, "hoard", now);
  expect([by({}), by({ "way:hoard": "file:b.conf" }), by({ "way:hoard": "file:b.conf", "provider:hoard": "proton" })]).toEqual([null, "none", "natpmp"]);
  expect(portBy({ ...form, "provider:race": "airvpn" }, "race", now)).toBe("manual");
});

test("a file has one engine, and must be there and readable", () => {
  expect([...wireguardWrong({ ...form, "way:hoard": "file:a.conf" }, now)]).toEqual([["way:hoard", "wg.wrong_twice"]]);
  expect([...wireguardWrong({ ...form, "way:hoard": "file:bad.conf", "way:race": "file:gone.conf" }, now).values()]).toEqual(["wg.wrong_file", "wg.wrong_file"]);
  expect([...wireguardWrong({ ...form, "provider:race": "airvpn", "given:race": "x" }, now).keys()]).toEqual(["given:race"]);
});

test("nothing counts unless WireGuard is chosen", () => {
  wireguard.value = now;
  wireguardPart.set("way:hoard", "file:b.conf");
  expect(wireguardPart.changes.value).toEqual([]);
  networkPart.set("mode", "wireguard");
  expect(wireguardPart.changes.value).toEqual(["way:hoard"]);
  networkPart.draft.value = wireguardPart.draft.value = {};
  wireguard.value = network.value = null;
});
