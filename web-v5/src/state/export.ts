import { ensureSession } from "../api/client";
import { t } from "../i18n";
import { asBody, type Selection } from "./selection";
import { complain } from "./tasks";

/** The .torrent files in an archive, the hashes one per line, or a table. */
export type Format = "zip" | "txt" | "csv";

/** What the daemon is asked. `bare`: without trackers. */
export function exportFields(selection: Selection, view: string, format: Format, bare = false): Record<string, string> {
  const body = asBody(selection, view);
  // Nothing changes here: one more match by the time it is read does no harm.
  if ("expect" in body) body.expect = Number.MAX_SAFE_INTEGER;
  return { format, selection: JSON.stringify(body), ...(bare && { strip_trackers: "1" }) };
}

/** A refusal is shown in the frame, a download is not. */
function refusal(frame: HTMLIFrameElement): string | null {
  const text = frame.contentDocument?.body?.textContent?.trim();
  // Out of reach: the browser's own error page.
  if (text === undefined) return t("export.failed");
  try {
    const { error } = JSON.parse(text) as { error?: unknown };
    return typeof error === "string" ? error : text;
  } catch {
    return text || null;
  }
}

/** A form, not a fetch: the browser writes the answer to disk as it comes, and it can be tens of gigabytes. */
export async function download(selection: Selection, view: string, format: Format, bare?: boolean): Promise<void> {
  try {
    // A form cannot send the key.
    await ensureSession();
  } catch (e) {
    complain("export", e instanceof Error ? e.message : String(e));
    return;
  }
  // One each, and it stays: a second export would stop one that has not started.
  const frame = document.createElement("iframe");
  frame.name = `export-${crypto.getRandomValues(new Uint32Array(1))[0]}`;
  frame.hidden = true;
  document.body.append(frame);
  frame.addEventListener("load", () => {
    const trouble = refusal(frame);
    if (!trouble) return;
    complain("export", trouble);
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
