import { expect, test } from "vitest";
import { type Exit, exitWords, type Forward, forwardWords } from "../src/state/reach";

const said = (forward: Forward) => forwardWords(forward);

test("who opens the port, and why nobody does", () => {
  expect(said({ by: "upnp", external_port: 6881, udp: true })).toEqual(["reach.router", { port: "6881", method: "UPnP" }]);
  expect(said({ by: "natpmp", external_port: 6881, udp: false })[0]).toBe("reach.router_tcp");
  expect(said({ by: "wireguard", external_port: 5000, error: "" })).toEqual(["reach.vpn", { port: "5000" }]);
  expect(said({ by: "wireguard", external_port: 0, error: "no answer" })).toEqual(["reach.not_opened", { reason: "no answer" }]);
  // The port works, whatever an earlier renewal said.
  expect(said({ by: "wireguard", external_port: 5000, error: "no answer" })).toEqual(["reach.vpn", { port: "5000" }]);
  expect(said({ by: "gluetun", external_port: 0, pending: true })[0]).toBe("reach.vpn_waiting");
  expect(said({ by: "none", refused: "behind a proxy" })).toEqual(["reach.not_opened", { reason: "behind a proxy" }]);
  expect(said({ by: "off" })[0]).toBe("reach.router_off");
  expect(said({ by: "pending" })[0]).toBe("reach.router_waiting");
});

test("the address of an engine, or why it is not known", () => {
  const exit = (part: Partial<Exit>) => exitWords({ engine: "race", local: true, state: "ok", ...part });
  expect(exit({ exit_ip: "192.0.2.1", exit_ip_v6: "2001:db8::1" })).toEqual(["192.0.2.1", "2001:db8::1"]);
  expect(exit({ state: "unknown", exit_probe: "off" })).toBe("reach.exit_off");
  expect(exit({ state: "bad" })).toBe("reach.exit_none");
  expect(exit({ state: "warn" })).toBe("reach.exit_waiting");
});
