import { useSignal } from "@preact/signals";
import type { VNode } from "preact";
import { useEffect } from "preact/hooks";
import { access, api, ApiError, heldKey, KEY, open } from "./api/client";
import { follow } from "./api/stream";
import type { Startup } from "./api/types";
import { Benchmark } from "./pages/benchmark";
import { Categories } from "./pages/categories";
import { Config } from "./pages/config";
import { More } from "./pages/more";
import { Changelog } from "./pages/changelog";
import { Jobs } from "./pages/jobs";
import { Logs } from "./pages/logs";
import { Nodes } from "./pages/nodes";
import { Overview } from "./pages/overview";
import { SignIn } from "./pages/sign-in";
import { Repair } from "./pages/repair";
import { Starting, Unreachable } from "./pages/starting";
import { Todo } from "./pages/todo";
import { Hoard, Race } from "./pages/torrents";
import { Trackers } from "./pages/trackers";
import { Rss } from "./pages/rss";
import { Workflows } from "./pages/workflows";
import { Header } from "./shell/header";
import { SideMenu } from "./shell/menu";
import { TabBar } from "./shell/tabbar";
import { Tasks } from "./shell/tasks";
import { every, readDrained } from "./state/drain";
import { opened, type Page, page } from "./state/route";
import { phone } from "./state/screen";
import { AddWindow } from "./ui/add";
import { DropAnywhere } from "./ui/add/drop";

const BUILT: Partial<Record<Page, () => VNode | null>> = { overview: Overview, race: Race, hoard: Hoard, categories: Categories, workflows: Workflows, rss: Rss, trackers: Trackers, nodes: Nodes, jobs: Jobs, logs: Logs, benchmark: Benchmark, changelog: Changelog, config: Config, more: More };

function Shell() {
  useEffect(follow, []);
  // The menus tell of a race disk that no drain can clear.
  useEffect(() => every(readDrained, 60_000), []);
  const Shown = BUILT[page.value] ?? Todo;
  const covered = phone.value && opened.value !== null;
  return (
    <div class="flex h-dvh">
      <SideMenu />
      <div class="flex min-w-0 flex-1 flex-col">
        {/* On a phone, an open torrent covers the page. */}
        <div inert={covered} class="contents">
          <Header />
        </div>
        <main key={page.value} class="min-h-0 flex-1 overflow-y-auto p-4 wide:p-5">
          <Shown />
        </main>
        <div inert={covered} class="contents">
          <TabBar />
        </div>
        <Tasks />
        <AddWindow />
        <DropAnywhere />
      </div>
    </div>
  );
}

type Boot = { at: "asking" } | { at: "unreachable" } | { at: "starting"; startup: Startup } | { at: "repair"; startup: Startup } | { at: "ready" };

export function App() {
  const boot = useSignal<Boot>({ at: "asking" });
  const setup = useSignal(false);

  const ask = async () => {
    try {
      const startup = await open<Startup>("/api/startup");
      if (startup.phase === "rescue") {
        boot.value = { at: "repair", startup };
        return;
      }
      if (!startup.ready) {
        boot.value = { at: "starting", startup };
        setTimeout(ask, 1000);
        return;
      }
      setup.value = (await open<{ needs_setup: boolean }>("/api/setup")).needs_setup;
      if (heldKey() && !setup.value) {
        await api("/api/provenance");
        access.value = "signed_in";
      } else {
        access.value = "signed_out";
      }
      boot.value = { at: "ready" };
    } catch (e) {
      // A refused key has already set `access`.
      const refused = e instanceof ApiError && e.status === 401;
      boot.value = { at: refused ? "ready" : "unreachable" };
    }
  };
  useEffect(() => {
    void ask();
    // Another tab signed in, or has a new key: this one can go on with it.
    const taken = (e: StorageEvent) => e.key === KEY && e.newValue && access.value === "signed_out" && void ask();
    addEventListener("storage", taken);
    return () => removeEventListener("storage", taken);
  }, []);

  const now = boot.value;
  if (now.at === "asking") return null;
  if (now.at === "unreachable") return <Unreachable retry={ask} />;
  if (now.at === "starting") return <Starting startup={now.startup} />;
  if (now.at === "repair") return <Repair key={now.startup.uptime} onBack={ask} />;
  if (access.value === "signed_in") return <Shell />;
  const entered = () => {
    setup.value = false;
    access.value = "signed_in";
  };
  return <SignIn setup={setup.value} onDone={entered} />;
}
