import { ApiError, ensureSession } from "../api/client";
import type { Role } from "../api/types";
import { t } from "../i18n";
import { asBody, type Selection } from "./selection";
import { complain } from "./tasks";

/** The .torrent files in an archive, the hashes one per line, or a table. */
export type Format = "zip" | "txt" | "csv";

/** What the daemon is asked. `bare`: without trackers. */
export function exportFields(selection: Selection, view: Role, format: Format, bare = false): Record<string, string> {
  const body = asBody(selection, view);
  // Nothing changes here: one more match by the time it is read does no harm.
  if ("expect" in body) body.expect = Number.MAX_SAFE_INTEGER;
  return { format, selection: JSON.stringify(body), ...(bare && { strip_trackers: "1" }) };
}

/** Why it failed, from what the frame shows: a download shows nothing there. Undefined is out of reach. */
export function refusal(shown: string | undefined): string {
  const text = shown?.trim();
  if (!text) return t("export.failed");
  try {
    const { error } = JSON.parse(text) as { error?: unknown };
    return typeof error === "string" ? error : text;
  } catch {
    return text;
  }
}

/** A form, not a fetch: the browser writes the answer to disk as it comes, and it can be tens of gigabytes. */
export async function download(selection: Selection, view: Role, format: Format, bare?: boolean): Promise<void> {
  try {
    // A form cannot send the key.
    await ensureSession();
  } catch (e) {
    // Out of reach: the browser says it in its own language.
    complain("export", e instanceof ApiError ? e.message : t("export.failed"));
    return;
  }
  // One each, and it stays: a second export would stop one that has not started.
  const frame = document.createElement("iframe");
  frame.name = `export-${crypto.getRandomValues(new Uint32Array(1))[0]}`;
  frame.hidden = true;
  document.body.append(frame);
  frame.addEventListener("load", () => {
    const shown = frame.contentDocument;
    // Some browsers tell of the empty page it starts with.
    if (shown?.URL === "about:blank") return;
    complain("export", refusal(shown?.body?.textContent ?? undefined));
    frame.remove();
  });
  const form = document.createElement("form");
  form.method = "post";
  form.action = "/api/torrents/export";
  form.target = frame.name;
  form.hidden = true;
  for (const [name, value] of Object.entries(exportFields(selection, view, format, bare))) {
    const field = document.createElement("input");
    field.type = "hidden";
    field.name = name;
    field.value = value;
    form.append(field);
  }
  document.body.append(form);
  form.submit();
  form.remove();
}
