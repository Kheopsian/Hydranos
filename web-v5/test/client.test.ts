import { beforeEach, expect, test, vi } from "vitest";
import { access, api, ApiError, ensureSession, heldKey, keepKey, renewKey, signOut } from "../src/api/client";

function storage() {
  const held = new Map<string, string>();
  return {
    getItem: (k: string) => held.get(k) ?? null,
    setItem: (k: string, v: string) => void held.set(k, v),
    removeItem: (k: string) => void held.delete(k),
  };
}
const answer = (status: number, body: unknown) =>
  new Response(typeof body === "string" ? body : JSON.stringify(body), { status });

const fetcher = vi.fn<typeof fetch>();

beforeEach(() => {
  vi.stubGlobal("localStorage", storage());
  vi.stubGlobal("sessionStorage", storage());
  vi.stubGlobal("fetch", fetcher);
  fetcher.mockReset();
  access.value = "signed_in";
});

test("a key is kept for good or for this session only", () => {
  keepKey("a", true);
  expect(localStorage.getItem("hydra_api_key")).toBe("a");
  keepKey("b", false);
  expect(localStorage.getItem("hydra_api_key")).toBeNull();
  expect(heldKey()).toBe("b");
});

test("a refused key signs out, and the daemon's words are kept", async () => {
  keepKey("old", true);
  fetcher.mockResolvedValueOnce(answer(409, { error: "port 16372 is already taken" }));
  await expect(api("/api/x")).rejects.toThrow("port 16372 is already taken");
  expect(access.value).toBe("signed_in");
  fetcher.mockResolvedValueOnce(answer(401, "<html>"));
  await expect(api("/api/x")).rejects.toBeInstanceOf(ApiError);
  expect(access.value).toBe("signed_out");
});

test("a late refusal of an old key leaves the new one signed in", async () => {
  keepKey("old", true);
  fetcher.mockImplementationOnce(async () => {
    keepKey("new", true);
    return answer(401, {});
  });
  await expect(api("/api/x")).rejects.toBeInstanceOf(ApiError);
  expect(access.value).toBe("signed_in");
});

test("a bad key is never tried as a login, which would count against us", async () => {
  keepKey("bad", true);
  fetcher.mockImplementation(async () => answer(401, {}));
  await expect(ensureSession()).rejects.toBeInstanceOf(ApiError);
  expect(fetcher.mock.calls.map((c) => c[0])).toEqual(["/api/provenance", "/api/provenance"]);
});

test("the key opens a session in a body, never in an address", async () => {
  keepKey("s3cret", true);
  fetcher
    .mockResolvedValueOnce(answer(401, {}))
    .mockResolvedValueOnce(answer(200, {}))
    .mockResolvedValueOnce(answer(200, "Ok."));
  await ensureSession();
  for (const [address] of fetcher.mock.calls) expect(String(address)).not.toContain("s3cret");
  expect(String(fetcher.mock.calls[2]?.[1]?.body)).toContain("password=s3cret");
});

test("signing out forgets the key even when the daemon is gone", async () => {
  keepKey("k", true);
  fetcher.mockRejectedValueOnce(new TypeError("network"));
  await signOut();
  expect(heldKey()).toBe("");
  expect(access.value).toBe("signed_out");
});

test("a new key takes the place of the old one, and is kept as long", async () => {
  keepKey("old", false);
  fetcher.mockResolvedValueOnce(answer(200, { pending_key: "new" })).mockResolvedValueOnce(answer(200, { status: "ok" }));
  await renewKey();
  expect(heldKey()).toBe("new");
  expect(localStorage.getItem("hydra_api_key")).toBeNull();
  expect(new Headers(fetcher.mock.calls[1]?.[1]?.headers).get("X-Api-Key")).toBe("new");
});

test("a new key that was refused leaves the old one", async () => {
  keepKey("old", true);
  fetcher.mockResolvedValueOnce(answer(200, { pending_key: "new" })).mockResolvedValueOnce(answer(500, { error: "cannot write the config" })).mockResolvedValueOnce(answer(401, {}));
  await expect(renewKey()).rejects.toThrow("cannot write the config");
  expect(heldKey()).toBe("old");
});

test("a new key whose answer was lost is kept when it works, and only then", async () => {
  keepKey("old", true);
  fetcher.mockResolvedValueOnce(answer(200, { pending_key: "new" })).mockRejectedValueOnce(new TypeError("lost")).mockResolvedValueOnce(answer(200, {}));
  await renewKey();
  expect(heldKey()).toBe("new");
  expect(new Headers(fetcher.mock.lastCall?.[1]?.headers).get("X-Api-Key")).toBe("new");

  fetcher.mockResolvedValueOnce(answer(200, { pending_key: "newer" })).mockRejectedValueOnce(new TypeError("lost")).mockResolvedValueOnce(answer(401, {}));
  await expect(renewKey()).rejects.toThrow("lost");
  expect(heldKey()).toBe("new");
});
