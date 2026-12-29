import { bytes, count, decimal, speed } from "../../format";
import { type Key, t } from "../../i18n";
import { type ByRole, ROLES, type RoleFigures } from "../../state/roles";
import { Card } from "../../ui/card";

const ENGINE_ROWS: readonly { label: Key; value: (r: RoleFigures) => string; good?: boolean }[] = [
  { label: "overview.row.torrents", value: (r) => count(r.torrents) },
  { label: "overview.row.with_peers", value: (r) => count(r.withPeers) },
  { label: "overview.row.upload", value: (r) => speed(r.upload), good: true },
  { label: "overview.row.download", value: (r) => speed(r.download) },
  { label: "overview.row.peers", value: (r) => count(r.peers) },
  { label: "overview.row.seeding", value: (r) => bytes(r.seedSize) },
  { label: "overview.row.ratio", value: (r) => decimal(r.ratio) },
];

export function Engines({ roles }: { roles: ByRole }) {
  return (
    <Card class="order-3">
      <table class="w-full tabular-nums">
        <thead>
          <tr class="h-8">
            <th scope="col" class="text-left text-base font-semibold">
              {t("overview.engines")}
            </th>
            <th scope="col" class="w-28 text-right font-semibold text-race md:w-32">
              {t("nav.race")}
            </th>
            <th scope="col" class="w-28 text-right font-semibold text-hoard md:w-32">
              {t("nav.hoard")}
            </th>
          </tr>
        </thead>
        <tbody>
          {ENGINE_ROWS.map((row) => (
            <tr key={row.label} class="h-9 border-t border-line">
              <th scope="row" class="text-left font-normal text-muted">
                {t(row.label)}
              </th>
              {ROLES.map((role) => (
                <td key={role} class={`text-right font-semibold ${row.good ? "text-good" : ""}`}>
                  {row.value(roles[role])}
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </Card>
  );
}
