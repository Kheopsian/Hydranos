import { useSignal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useId, useRef } from "preact/hooks";
import { lap } from "../../format";
import { type Key, t } from "../../i18n";
import { networkPart } from "../../state/network";
import { mask } from "../../state/private";
import { addFile, FILE, portBy, removeFile, type Tunnel, usersOf, wireguard, wireguardPart } from "../../state/wireguard";
import { BUTTON } from "../../ui/button";
import { Dialog, DialogButton } from "../../ui/dialog";
import { useSaving } from "../../ui/saving";
import { PICK } from "../../ui/value-fields";
import { Block, Line } from "./list";
import { nameOf } from "./network-names";
import { PortField } from "./port-field";

const { form, set, wrong } = wireguardPart;

/** The files of the VPN provider. */
export function Files() {
  const input = useRef<HTMLInputElement>(null);
  /** Asked before a private key is lost. */
  const ask = useSignal<{ name: string; by?: File } | null>(null);
  const { busy, failed, reason, run } = useSaving();
  const now = wireguard.value;
  if (!now) return null;
  const add = (file: File) => void run(() => addFile(file));
  const used = ask.value ? usersOf(ask.value.name).map(nameOf) : [];
  return (
    <Block
      title={t("wg.files")}
      about={t("wg.files_about")}
      actions={
        <button type="button" aria-disabled={busy.value} onClick={() => !busy.value && input.current?.click()} class={BUTTON}>
          {t("wg.add")}
        </button>
      }
    >
      <input
        ref={input}
        type="file"
        hidden
        // Phones know no type for .conf, and would grey every file out.
        accept={matchMedia("(pointer: coarse)").matches ? undefined : ".conf"}
        onChange={(e) => {
          const file = e.currentTarget.files?.[0];
          // The same one can be chosen again.
          e.currentTarget.value = "";
          if (!file) return;
          if (now.configs.some((c) => c.name === file.name)) ask.value = { name: file.name, by: file };
          else add(file);
        }}
      />
      <p role="alert" class="pb-2 text-bad wrap-anywhere empty:hidden">
        {failed.value ? t("ip.failed", { reason: reason.value }) : ""}
      </p>
      {now.configs.map((c) => (
        <Line
          key={c.name}
          name={mask.file(c.name)}
          about={c.error ? <span class="text-bad">{mask.text(c.error)}</span> : [c.endpoint && t("wg.server", { at: mask.text(c.endpoint) }), mask.text(c.address ?? ""), ...usersOf(c.name).map(nameOf)].filter(Boolean).join(" · ")}
          busy={busy.value}
          onRemove={() => (ask.value = { name: c.name })}
        />
      ))}
      {!now.configs.length && <p class="border-t border-line py-3 text-muted">{t("wg.no_file")}</p>}
      {ask.value && (
        <Dialog
          title={t(ask.value.by ? "wg.replace_title" : "wg.remove_title", { name: mask.file(ask.value.name) })}
          onClose={() => (ask.value = null)}
          footer={
            <>
              <DialogButton tone="plain" autofocus onClick={() => (ask.value = null)}>
                {t("common.cancel")}
              </DialogButton>
              <DialogButton
                tone="danger"
                onClick={() => {
                  const { name, by } = ask.value!;
                  ask.value = null;
                  if (by) add(by);
                  else void run(() => removeFile(name));
                }}
              >
                {t(ask.value.by ? "wg.replace" : "ip.remove")}
              </DialogButton>
            </>
          }
        >
          <p class="text-[0.8125rem]">
            {t("wg.lost_key")}
            {used.length > 0 && ` ${t(ask.value.by ? "wg.replace_used" : "wg.remove_used", { engines: used.join(", ") })}`}
          </p>
        </Dialog>
      )}
    </Block>
  );
}

/** The tunnel of an engine, and the port its provider gives. `listens` is for those that get none. */
export function WayOut({ id, listens }: { id: string; listens: ComponentChildren }) {
  const own = useId();
  const now = wireguard.value;
  if (!now) return null;
  const way = String(form.value[`way:${id}`] ?? "");
  const at = String(form.value[`provider:${id}`] ?? "");
  const by = portBy(form.value, id, now);
  const files = [...new Set([...now.configs.map((c) => c.name), ...(way.startsWith(FILE) ? [way.slice(FILE.length)] : [])])];
  const bad = wrong.value.get(`way:${id}`);
  return (
    <>
      <label class="flex min-w-0 items-center gap-2">
        <span class="text-muted">{t("wg.way")}</span>
        <select value={way} aria-invalid={bad !== undefined} aria-describedby={bad && `${own}-wrong`} onChange={(e) => set(`way:${id}`, e.currentTarget.value)} class={`${PICK} max-w-52`}>
          <option value="">{t("wg.nothing")}</option>
          <option value="direct">{t("net.default_route")}</option>
          {files.map((f) => (
            <option key={f} value={FILE + f}>
              {mask.file(f)}
            </option>
          ))}
        </select>
      </label>
      {by !== null && (
        <label class="flex min-w-0 items-center gap-2">
          <span class="text-muted">{t("wg.provider")}</span>
          <select value={at} onChange={(e) => set(`provider:${id}`, e.currentTarget.value)} class={`${PICK} max-w-44`}>
            {!now.providers.some((p) => p.ID === at) && <option value={at}>{mask.title(at)}</option>}
            {now.providers.map((p) => (
              <option key={p.ID} value={p.ID}>
                {mask.title(p.Label)}
              </option>
            ))}
          </select>
        </label>
      )}
      {by === "manual" ? <PortField of={wireguardPart} field={`given:${id}`} /> : by === "natpmp" ? null : listens}
      {/* Not used here, but a wrong one keeps all from being saved. */}
      {(by === "manual" || by === "natpmp") && networkPart.wrong.value.has(`port:${id}`) && listens}
      {bad && (
        <p id={`${own}-wrong`} class="w-full text-xs text-bad md:text-right">
          {t(bad)}
        </p>
      )}
    </>
  );
}

const PORT: Readonly<Record<"natpmp" | "manual" | "none", Key>> = { natpmp: "wg.port_asked", manual: "wg.port_typed", none: "wg.port_none" };

/** What to know of the choice made, or how the tunnel does. */
export function TunnelState({ id, saved, held }: { id: string; saved: boolean; /** By the kill switch, when it has no tunnel. Null while that is not known. */ held: boolean | null }) {
  const now = wireguard.value;
  if (!now) return null;
  const changed = wireguardPart.changes.value.some((f) => f.endsWith(`:${id}`));
  const by = portBy(form.value, id, now);
  const tunnel = saved && !changed ? now.tunnels?.find((x) => x.engine === id && x.config_file === now.engines[id]?.config_file) : undefined;
  if (tunnel) return <Live of={tunnel} />;
  if (by === null) return form.value[`way:${id}`] === "" && held !== null ? <p class={`text-xs ${held ? "text-warn" : "text-bad"}`}>{t(held ? "wg.nothing_about" : "wg.nothing_out")}</p> : null;
  return <p class={`text-xs ${by === "none" ? "text-warn" : "text-muted"}`}>{t(PORT[by])}</p>;
}

function Live({ of }: { of: Tunnel }) {
  const down = !of.created || !of.present;
  const facts = [
    of.endpoint && t("wg.server", { at: mask.text(of.endpoint) }),
    of.handshake_age_seconds !== null && t("wg.answered", { ago: lap(of.handshake_age_seconds) }),
    of.forwarded_port ? t("net.given_port", { port: of.forwarded_port }) : t("wg.no_port"),
  ].filter(Boolean);
  return (
    <div class="text-xs">
      <p class={of.up ? "text-good" : "text-bad"}>{t(of.up ? "wg.up" : down ? "wg.down" : "wg.silent")}</p>
      {!down && <p class="text-muted wrap-anywhere">{facts.join(" · ")}</p>}
      {!of.up && of.last_error && (
        <p lang="en" class="text-bad wrap-anywhere">
          {mask.text(of.last_error)}
        </p>
      )}
      {of.dns_leak && <p class="text-warn">{t("wg.dns")}</p>}
      {of.degraded && (
        <p lang="en" class="text-muted wrap-anywhere">
          {mask.text(of.degraded)}
        </p>
      )}
    </div>
  );
}
