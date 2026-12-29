import { api } from "../../api/client";
import { usePolled } from "../../api/poll";
import { status } from "../../api/stream";
import type { Records as RecordsAnswer } from "../../api/types";
import { byRole } from "../../state/roles";
import { AllTime } from "./all-time";
import { Engines } from "./engines";
import { Records } from "./records";
import { Storage } from "./storage";
import { Uploading } from "./uploading";

export function Overview() {
  const records = usePolled(() => api<RecordsAnswer>("/api/benchmark/records"), 60_000).value;
  const s = status.value;
  if (!s) return <Loading />;
  const roles = byRole(s.engines);
  return (
    <div class="grid min-h-full gap-3 lg:grid-cols-[minmax(0,1fr)_20.5rem] lg:grid-rows-[minmax(16.5rem,1fr)_auto] wide:grid-cols-[minmax(0,1fr)_22.5rem] wide:gap-3.5 full:grid-cols-[minmax(0,1fr)_27.5rem]">
      <Uploading s={s} roles={roles} />
      <Storage s={s} />
      <Engines roles={roles} />
      <div class="order-4 contents lg:flex lg:flex-col lg:gap-3 wide:gap-3.5">
        <AllTime s={s} records={records.data} />
        <Records records={records.data} failed={records.failed} />
      </div>
    </div>
  );
}

/** Empty cards where the figures will be, so that nothing jumps. */
function Loading() {
  return (
    <div
      aria-busy="true"
      class="grid min-h-full animate-pulse gap-3 lg:grid-cols-[minmax(0,1fr)_20.5rem] wide:grid-cols-[minmax(0,1fr)_22.5rem]"
    >
      {[0, 1, 2, 3].map((i) => (
        <div key={i} class="min-h-60 rounded-xl border border-line bg-surface" />
      ))}
    </div>
  );
}
