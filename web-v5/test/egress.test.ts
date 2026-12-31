import { expect, test } from "vitest";
import { inOrder, PARTS } from "../src/pages/config/parts";
import { networkPart } from "../src/state/network";
import { type Egress, egress, egressBody, egressForm, egressPart, egressWrong } from "../src/state/egress";

const now: Egress = {
  mode: "socks5",
  armed: true,
  kill_switch: null,
  egress: "auto",
  daemon: { via_kind: "proxy", via_engine: null, socks5_host: "proxy", socks5_port: 1080, socks5_user: "", socks5_pass: "********", bind_interface: "", bypass: ["10.0.0.0/8"], error: "" },
  engines: [{ engine: "race", allow_direct: false }],
  not_covered: [],
};

test("only what was changed is sent, and the proxy whole", () => {
  const form = { ...egressForm(now), kill: "auto", bypass: "10.0.0.5, prowlarr", "direct:race": true, socks5_host: "other" };
  expect(egressBody(form, ["bypass"])).toEqual({ bypass: ["10.0.0.5", "prowlarr"] });
  expect(egressBody(form, ["kill", "direct:race"])).toEqual({ kill_switch: null, allow_direct: { race: true } });
  expect(egressBody({ ...form, kill: "off" }, ["kill"])).toEqual({ kill_switch: false });
  expect(egressBody(form, ["socks5_host"])).toEqual({ socks5_host: "other", socks5_port: 1080, socks5_user: "", socks5_pass: "********" });
});

test("the proxy is needed, and counted, only where it is used", () => {
  expect(egressWrong({ ...egressForm(now), socks5_host: "" }).size).toBe(0);
  expect([...egressWrong({ ...egressForm(now), egress: "proxy", socks5_host: "", socks5_port: "" }).keys()]).toEqual(["socks5_host", "socks5_port"]);
  egress.value = now;
  egressPart.set("socks5_host", "other");
  expect(egressPart.changes.value).toEqual([]);
  egressPart.set("egress", "proxy");
  expect([egressPart.changes.value, egressPart.later.value]).toEqual([["socks5_host", "egress"], false]);
  egressPart.set("kill", "on");
  expect(egressPart.later.value).toBe(true);
  egressPart.draft.value = {};
  egress.value = null;
});

test("a choice made for another mode lets no engine out", () => {
  egress.value = now;
  networkPart.set("mode", "socks5");
  egressPart.set("direct:race", true);
  expect(egressPart.changes.value).toEqual(["direct:race"]);
  networkPart.set("mode", "wireguard");
  expect(egressPart.changes.value).toEqual([]);
  egressPart.draft.value = networkPart.draft.value = {};
  egress.value = null;
});

test("a kill switch that only gets stricter is saved first", () => {
  egress.value = now;
  egressPart.set("kill", "on");
  expect(inOrder(PARTS)[0]).toBe(egressPart);
  egressPart.set("direct:race", true);
  networkPart.set("mode", "socks5");
  expect(inOrder(PARTS)[0]).toBe(networkPart);
  egressPart.draft.value = networkPart.draft.value = {};
  egress.value = null;
});
