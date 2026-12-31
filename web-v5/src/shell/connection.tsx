import { Shield } from "lucide-preact";
import { api } from "../api/client";
import { type Polled, usePolled } from "../api/poll";
import { status } from "../api/stream";
import type { NetworkEngines, UpdateCheck } from "../api/types";
import { t } from "../i18n";
import { isPrivate } from "../state/private";
import { startHeld } from "../state/startup";

const MINUTE = 60_000;

/** Whether every engine is on the network, in words and as a colour. */
export function enginesState(): { ok: boolean; text: string } | null {
  const engines = status.value?.engines;
  if (!engines) return null;
  if (engines.length === 0) return { ok: true, text: t("engines.none") };
  const down = engines.filter((e) => !e.listening).length;
  if (down) return { ok: false, text: t("engines.not_listening", { count: down }) };
  const held = startHeld.value.length;
  return held ? { ok: false, text: t("engines.start_held", { count: held }) } : { ok: true, text: t("engines.connected_all") };
}

export function Dot(props: { ok: boolean; class?: string }) {
  return (
    <span
      aria-hidden="true"
      class={`size-2 shrink-0 rounded-full ${props.ok ? "bg-good" : "bg-bad"} ${props.class ?? ""}`}
    />
  );
}

export function useExit() {
  return usePolled(() => api<NetworkEngines>("/api/network/engines"), MINUTE);
}

export function useUpdate() {
  return usePolled(() => api<UpdateCheck>("/api/update-check"), 6 * 60 * MINUTE);
}

/** Engines behind several tunnels have several exits: naming one would mislead. */
export function exitText({ data, failed }: Polled<NetworkEngines>): string | null {
  if (!data) return failed ? t("exit.unknown") : null;
  const [first, ...others] = data.exits;
  if (!first) return t("exit.unknown");
  return others.length
    ? t("exit.count", { count: data.exits.length })
    : t("exit.one", { ip: isPrivate.value ? "•••" : first });
}

export function Connection() {
  const engines = enginesState();
  const exit = exitText(useExit().value);
  return (
    <div class="px-2.5 text-xs text-muted">
      <p class="flex min-h-6 items-center gap-2">
        {engines && <Dot ok={engines.ok} />}
        {engines?.text}
      </p>
      {status.value?.engines.length !== 0 && (
        <p class="flex min-h-6 items-center gap-2">
          {exit && <Shield size={12} class="shrink-0" aria-hidden="true" />}
          <span class="min-w-0 truncate" title={exit ?? undefined}>
            {exit}
          </span>
        </p>
      )}
    </div>
  );
}
