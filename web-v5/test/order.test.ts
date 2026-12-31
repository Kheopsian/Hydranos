import { expect, test } from "vitest";
import { inOrder } from "../src/state/order";

test("a read that ends late does not land on a newer one, nor on what was written since", () => {
  const order = inOrder();
  const [first, second] = [order.begin(), order.begin()];
  expect([second(), first()]).toEqual([true, false]);
  const before = order.begin();
  order.wrote();
  expect([before(), order.begin()()]).toEqual([false, true]);
});

test("slow reads that overlap are still shown", () => {
  const order = inOrder();
  const [first, second] = [order.begin(), order.begin()];
  expect([first(), second()]).toEqual([true, true]);
});
