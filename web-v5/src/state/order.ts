/** Several reads of the same thing can be under way: an older one must not land on a newer one. */
export function inOrder() {
  let begun = 0;
  let shown = 0;
  return {
    /** Call as a read begins, then what it returns once it ends: whether to show what was read. */
    begin() {
      const mine = ++begun;
      return () => mine > shown && !!(shown = mine);
    },
    /** Something was written: what is being read may be from before. */
    wrote: () => void (shown = begun),
  };
}
