import { beforeAll, expect, test } from "vitest";
import { status } from "../src/api/stream";
import type { Status } from "../src/api/types";
import { waiting } from "../src/state/config";
import { counted } from "../src/ui/waiting";
import i18next from "i18next";
import en from "../src/locales/en.json";

beforeAll(() => i18next.init({ lng: "en", keySeparator: false, resources: { en: { translation: en } } }));

test("what waits is what the daemon says, by its name", () => {
  const says = (...restart_waiting: string[]) => {
    status.value = { uptime: 1, restart_waiting } as unknown as Status;
    return counted("config.waiting", waiting.value);
  };
  expect(says("network")).toBe("1 setting starts after a restart: Network");
  expect(says("engine.vpn1", "daemon.preallocate")).toBe("2 settings start after a restart: Engine vpn1, Reserve the space before downloading");
  // Too many to name.
  expect(says("a", "b", "c", "d")).toBe("4 settings start after a restart");
});
