import {
  Archive,
  ChartColumn,
  Clock,
  FileText,
  Folder,
  LayoutGrid,
  Radio,
  Rss,
  Server,
  SlidersHorizontal,
  TextAlignStart,
  Workflow,
  Zap,
} from "lucide-preact";
import type { Key } from "../i18n";
import type { Page } from "../state/route";

export interface MenuItem {
  page: Page;
  label: Key;
  icon: typeof Zap;
}

export const GROUPS: readonly { label: Key; items: readonly MenuItem[] }[] = [
  {
    label: "nav.group.library",
    items: [
      { page: "overview", label: "nav.overview", icon: LayoutGrid },
      { page: "race", label: "nav.race", icon: Zap },
      { page: "hoard", label: "nav.hoard", icon: Archive },
    ],
  },
  {
    label: "nav.group.organise",
    items: [
      { page: "categories", label: "nav.categories", icon: Folder },
      { page: "workflows", label: "nav.workflows", icon: Workflow },
      { page: "rss", label: "nav.rss", icon: Rss },
    ],
  },
  {
    label: "nav.group.network",
    items: [
      { page: "trackers", label: "nav.trackers", icon: Radio },
      { page: "nodes", label: "nav.nodes", icon: Server },
    ],
  },
  {
    label: "nav.group.system",
    items: [
      { page: "config", label: "nav.config", icon: SlidersHorizontal },
      { page: "benchmark", label: "nav.benchmark", icon: ChartColumn },
      { page: "jobs", label: "nav.jobs", icon: Clock },
      { page: "logs", label: "nav.logs", icon: TextAlignStart },
      { page: "changelog", label: "nav.changelog", icon: FileText },
    ],
  },
];

/** The phone's tab bar. The rest is under More. */
export const PHONE_TABS: readonly Page[] = ["overview", "race", "hoard", "trackers"];
