/** Conditions, and groups of them inside one another. */
export interface Group<L> {
  id: number;
  kind: "all" | "any" | "none";
  of: readonly (L | Group<L>)[];
}
interface Leaf {
  id: number;
}
let ids = 0;
/** Of a condition, a group, or anything else a form has several of. */
export const newId = () => ++ids;
export const isGroup = <L extends object>(item: L | Group<L>): item is Group<L> => "of" in item;

/** The tree with one item replaced, or taken out. A group left empty goes too. */
export function put<L extends Leaf>(group: Group<L>, id: number, next: L | Group<L> | null): Group<L> {
  const of = group.of.flatMap((item): (L | Group<L>)[] => {
    if (item.id === id) return next ? [next] : [];
    if (!isGroup(item)) return [item];
    const inside = put(item, id, next);
    return inside.of.length || !item.of.length ? [inside] : [];
  });
  return { ...group, of };
}

const has = <L extends Leaf>(group: Group<L>, id: number): boolean =>
  group.id === id || group.of.some((x) => x.id === id || (isGroup(x) && has(x, id)));
function beside<L extends Leaf>(group: Group<L>, id: number): number {
  const at = group.of.findIndex((x) => x.id === id);
  if (at >= 0) return (group.of[at + 1] ?? group.of[at - 1] ?? group).id;
  const inside = group.of.find((x) => isGroup(x) && has(x, id));
  return inside && isGroup(inside) ? beside(inside, id) : group.id;
}
/** The item to go to once one is taken out: the next one, or else the group it was in. */
export function nextTo<L extends Leaf>(root: Group<L>, id: number): number {
  const left = put(root, id, null);
  let to = beside(root, id);
  // Its group may go with it.
  while (!has(left, to)) to = beside(root, to);
  return to;
}
