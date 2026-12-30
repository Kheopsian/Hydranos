import { useSignal } from "@preact/signals";
import { useEffect } from "preact/hooks";
import { access, api, ApiError, heldKey, open } from "./api/client";
import { follow } from "./api/stream";
import type { Startup } from "./api/types";
import { Config } from "./pages/config";
import { More } from "./pages/more";
import { Overview } from "./pages/overview";
import { SignIn } from "./pages/sign-in";
import { Starting, Unreachable } from "./pages/starting";
import { Todo } from "./pages/todo";
import { Header } from "./shell/header";
import { SideMenu } from "./shell/menu";
import { TabBar } from "./shell/tabbar";
import { page } from "./state/route";

function Page() {
  switch (page.value) {
    case "overview":
      return <Overview />;
    case "config":
      return <Config />;
    case "more":
      return <More />;
    default:
      return <Todo />;
  }
}

function Shell() {
  useEffect(follow, []);
  return (
    <div class="flex h-dvh">
      <SideMenu />
      <div class="flex min-w-0 flex-1 flex-col">
        <Header />
        <main key={page.value} class="min-h-0 flex-1 overflow-y-auto p-4 wide:p-5">
          <Page />
        </main>
        <TabBar />
      </div>
    </div>
  );
}

type Boot = { at: "asking" } | { at: "unreachable" } | { at: "starting"; startup: Startup } | { at: "ready" };

export function App() {
  const boot = useSignal<Boot>({ at: "asking" });
  const setup = useSignal(false);

  const ask = async () => {
    try {
      const startup = await open<Startup>("/api/startup");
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
  useEffect(() => void ask(), []);

  const now = boot.value;
  if (now.at === "asking") return null;
  if (now.at === "unreachable") return <Unreachable retry={ask} />;
  if (now.at === "starting") return <Starting startup={now.startup} />;
  if (access.value === "signed_in") return <Shell />;
  const entered = () => {
    setup.value = false;
    access.value = "signed_in";
  };
  return <SignIn setup={setup.value} onDone={entered} />;
}
