import { useSignal } from "@preact/signals";
import { useEffect, useId } from "preact/hooks";
import { api } from "../../api/client";
import { status } from "../../api/stream";
import { bytes, percent } from "../../format";
import { t } from "../../i18n";
import { freeAt, type Volume } from "../../state/add";
import { failureOf, graduateAgain, HardLinks, inFolderOf, type Job, called, nameOf, placeOf, readJobsAnew } from "../../state/jobs";
import { asRead, type Category } from "../../state/labels";
import { libraries } from "../../state/libraries";
import { mask } from "../../state/private";
import { run as runOn } from "../../state/tasks";
import { DialogButton } from "../../ui/dialog";
import { Folder } from "../../ui/folder";
import { useSaving } from "../../ui/saving";
import { Side } from "../../ui/side";

/** Why it failed, in the daemon's words when there are no others. */
export function Reason({ job }: { job: Job }) {
  const { room, reason: of } = failureOf(job);
  if (room) return <>{t("jobs.no_room", { need: bytes(room.need), free: bytes(room.free) })}</>;
  if (!of) return <>{t("jobs.no_reason")}</>;
  // The reason can name what only the job holds: met first, it is masked there too.
  const { node, category } = job.params ?? {};
  mask.name(nameOf(job));
  if (node) mask.node(node);
  if (category) mask.category(category);
  const said = mask.text(of);
  return <span lang="en">{`${said.charAt(0).toUpperCase()}${said.slice(1)}${/[.?!)]$/.test(said) ? "" : "."}`}</span>;
}

/** A move that failed, to the same folder once there is room, or to another one. */
export function Retry({ job, onClose }: { job: Job; onClose: (moves?: boolean) => void }) {
  const id = useId();
  const folder = useSignal(job.params?.target ?? "");
  const links = useSignal(false);
  /** Its category leads to another folder since then. */
  const elsewhere = useSignal(false);
  const volumes = useSignal<readonly Volume[] | null>(null);
  const { busy, failed, reason, run } = useSaving();
  useEffect(() => {
    api<{ volumes: Volume[] }>("/api/storage/volumes").then(
      (got) => (volumes.value = got.volumes),
      // It only helps to choose.
      () => (volumes.value = []),
    );
  }, []);
  // Its own is sent as it is: the name of a folder can end in a space.
  const own = folder.value === job.params?.target;
  const to = own ? folder.value : folder.value.trim();
  const category = job.type === "move_data" ? job.params?.category : undefined;
  /** The category is only put on once the files are in its folder. */
  const withIt = own && !elsewhere.value ? category : undefined;
  const free = to && volumes.value ? freeAt(to, volumes.value) : null;
  const tight = free !== null && job.total_bytes > free;
  const go = async () => {
    const place = placeOf(job, status.value?.engines ?? []);
    if (!to || !place) return;
    const done = await run(async () => {
      if (job.type === "graduate") {
        try {
          await graduateAgain(job, to, links.value);
        } catch (e) {
          links.value = e instanceof HardLinks;
          throw links.value ? new Error(t("jobs.links")) : e;
        }
        return;
      }
      const row = { hash: place.hash, agent: place.agent, name: nameOf(job), size: job.total_bytes, category: job.params?.category ?? "", tags: [], folder: "", stopped: null, done: true };
      // Its progress, its questions and its refusal are told where those of all actions are.
      const picked = { by: "rows", rows: new Map([[job.id, row]]) } as const;
      const { picks } = libraries[place.page];
      if (withIt) {
        const known = (await api<Category[]>("/api/categories")).map(asRead).find((c) => c.name === withIt);
        if (known?.mode !== place.page || !inFolderOf(known.save_path, to, nameOf(job))) {
          elsewhere.value = true;
          throw new Error(t("jobs.category_moved", { category: withIt }));
        }
      }
      if (withIt) void runOn("category", picked, picks, { category: withIt, move_files: true }, withIt);
      else void runOn("location", picked, picks, { location: to }, to);
    });
    if (!done) return;
    void readJobsAnew();
    onClose(true);
  };
  const disks = volumes.value?.filter((v) => v.available && v.total) ?? [];
  return (
    <Side
      form
      title={called(job)}
      about={job.total_bytes ? bytes(job.total_bytes) : undefined}
      onClose={() => onClose()}
      footer={
        <>
          <DialogButton tone="plain" onClick={() => onClose()}>
            {t("jobs.leave")}
          </DialogButton>
          <DialogButton tone="main" busy={busy.value} disabled={!to} onClick={() => void go()}>
            {t(links.value ? "jobs.go_links" : "jobs.go")}
          </DialogButton>
        </>
      }
    >
      <form
        class="flex flex-col gap-4 text-[0.8125rem]"
        onSubmit={(e) => {
          e.preventDefault();
          void go();
        }}
      >
        <p class="rounded-lg bg-raised px-3 py-2.5 wrap-anywhere"><Reason job={job} /></p>
        <div>
          <label for={id} class="mb-1 block font-semibold">
            {t("jobs.folder")}
          </label>
          <Folder
            id={id}
            value={folder.value}
            invalid={false}
            onInput={(value) => {
              folder.value = value;
              links.value = failed.value = false;
            }}
          />
          <p id={`${id}-hint`} class={`pt-1 text-xs ${tight ? "text-warn" : "text-muted"}`}>
            {free === null ? t("jobs.folder_hint") : t(tight ? "jobs.tight" : "add.free", { free: bytes(free) })}
          </p>
        </div>
        {category && !withIt && <p class="text-muted">{t("jobs.no_category", { category: mask.category(category) })}</p>}
        {failed.value && (
          <p role="alert" class="text-bad wrap-anywhere">
            {mask.text(reason.value)}
          </p>
        )}
        {disks.length > 0 && (
          <section class="flex flex-col gap-3 border-t border-line pt-4">
            <h3 class="font-semibold">{t("jobs.disks")}</h3>
            {disks.map(({ paths, free = 0, total = 0 }) => (
              <div key={paths[0]}>
                <p class="flex flex-wrap justify-between gap-x-3">
                  <span class="wrap-anywhere">{paths.map(mask.folder).join(", ")}</span>
                  <span class="text-muted tabular-nums">{t("jobs.free_of", { free: bytes(free), total: bytes(total) })}</span>
                </p>
                <div role="img" aria-label={t("jobs.full", { share: percent(1 - free / total) })} class="mt-1.5 h-1.5 overflow-hidden rounded-full bg-raised">
                  <div class="h-full bg-accent" style={{ width: `${(1 - free / total) * 100}%` }} />
                </div>
              </div>
            ))}
          </section>
        )}
        <button type="submit" hidden />
      </form>
    </Side>
  );
}
