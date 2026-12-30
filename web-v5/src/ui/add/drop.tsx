import { signal } from "@preact/signals";
import { Upload } from "lucide-preact";
import { useEffect } from "preact/hooks";
import { t } from "../../i18n";
import { addFiles, adding } from "../../state/add";

/** Files are held over the page. */
export const dragging = signal(false);

/** Takes files dropped anywhere, which the browser would open instead. */
export function DropAnywhere() {
  useEffect(() => {
    /** Each element under the pointer tells when it comes and goes. */
    let depth = 0;
    const holds = (e: DragEvent) => !!e.dataTransfer?.types.includes("Files");
    // Another question is open: it is answered first.
    const taken = () => !adding.value && !!document.querySelector("dialog[open]");
    const clear = () => {
      depth = 0;
      dragging.value = false;
    };
    const stop = new AbortController();
    const on = (type: "dragenter" | "dragover" | "dragleave" | "drop", then: (e: DragEvent) => void) =>
      document.addEventListener(type, (e) => holds(e) && then(e), { signal: stop.signal });
    on("dragenter", (e) => {
      e.preventDefault();
      depth++;
      dragging.value = !taken();
    });
    on("dragover", (e) => {
      e.preventDefault();
      if (e.dataTransfer) e.dataTransfer.dropEffect = taken() ? "none" : "copy";
    });
    on("dragleave", () => {
      if (--depth <= 0) clear();
    });
    on("drop", (e) => {
      e.preventDefault();
      clear();
      if (!taken()) void addFiles(e.dataTransfer?.files);
    });
    addEventListener("blur", clear, { signal: stop.signal });
    return () => {
      stop.abort();
      clear();
    };
  }, []);
  if (!dragging.value || adding.value) return null;
  return (
    <div class="pointer-events-none fixed inset-3 z-50 flex items-center justify-center gap-3 rounded-2xl border-2 border-dashed border-accent bg-page/85 text-lg font-semibold">
      <Upload size={24} aria-hidden="true" />
      {t("add.drop_page")}
    </div>
  );
}
