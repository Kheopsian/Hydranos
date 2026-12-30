import { expect, test } from "vitest";
import { ApiError } from "../src/api/client";
import { loadLanguage } from "../src/i18n";
import { explain } from "../src/pages/sign-in";

test("setup shows the daemon's reason, or a plain sentence without one", async () => {
  // Node has no page to set the language of.
  Object.assign(globalThis, { document: { documentElement: {} } });
  await loadLanguage("en");
  const plain = "Sign-in failed, try again.";
  expect(explain(new ApiError(403, "wrong or missing setup code"), true)).toBe("wrong or missing setup code");
  expect(explain(new ApiError(404), true)).toBe(plain);
  expect(explain(new ApiError(401), true)).toBe(plain);
  expect(explain(new ApiError(500, "cannot hash the password"), true)).toBe(plain);
  expect(explain(new ApiError(503, "busy"), false)).toBe(plain);
  expect(explain(new ApiError(401), false)).toBe("Wrong username or password.");
});
