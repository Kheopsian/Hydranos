import {
  ArrowDown,
  ArrowUp,
  Circle,
  Hourglass,
  Pause,
  ScanSearch,
  TriangleAlert,
  Unlink,
} from "lucide-preact";
import type { Mark } from "../../state/activity";

const MARKS: Record<Mark, { icon: typeof Circle; tone: string }> = {
  up: { icon: ArrowUp, tone: "text-good" },
  down: { icon: ArrowDown, tone: "text-accent" },
  idle: { icon: Circle, tone: "text-muted" },
  stopped: { icon: Pause, tone: "text-warn" },
  waiting: { icon: Hourglass, tone: "text-muted" },
  checking: { icon: ScanSearch, tone: "text-accent" },
  dead: { icon: Unlink, tone: "text-bad" },
  error: { icon: TriangleAlert, tone: "text-bad" },
};

export const tone = (mark: Mark) => MARKS[mark].tone;

/** Beside words that say the same, so it is hidden from screen readers. */
export function MarkIcon({ mark, size }: { mark: Mark; size: number }) {
  const { icon: Icon, tone } = MARKS[mark];
  // An idle torrent is most of the list: its circle is smaller than the rest.
  return (
    <span class={`flex shrink-0 justify-center ${size > 14 ? "w-4" : "w-3.5"}`} aria-hidden="true">
      <Icon size={mark === "idle" ? size - 4 : size} class={tone} />
    </span>
  );
}
