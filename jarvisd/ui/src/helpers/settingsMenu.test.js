import assert from "node:assert/strict";
import test from "node:test";
import { arrangeMenu, menuPayload, moveItem, stepGroup, stepItem } from "./settingsMenu.js";

const entries = [["A", "a1", "/a1"], ["A", "a2", "/a2"], ["A", "a3", "/a3"], ["B", "b1", "/b1"], ["B", "b2", "/b2"], ["C", "c1", "/c1"]];
const show = (groups) => groups.map((g) => `${g.title}:${g.items.map((i) => (i.hidden ? "-" : "") + i.entry[1]).join(",")}`).join(" ");
const usual = "A:a1,a2,a3 B:b1,b2 C:c1";

test("without a saved menu the usual order is kept and nothing is stored", () => {
  assert.equal(show(arrangeMenu(entries, null)), usual);
  assert.equal(show(arrangeMenu(entries, { groups: [], hidden: [] })), usual);
  assert.deepEqual(menuPayload(arrangeMenu(entries, null), entries), { groups: [], hidden: [] });
});

test("a saved menu survives a round trip", () => {
  let groups = arrangeMenu(entries, null);
  groups = moveItem(groups, "/a3", { group: 1, index: 1 });
  groups = stepGroup(groups, "C", -1);
  groups = groups.map((g) => ({ ...g, title: g.key === "A" ? "Моё" : g.title, items: g.items.map((i) => ({ ...i, hidden: i.entry[2] === "/b2" })) }));
  assert.equal(show(groups), "Моё:a1,a2 C:c1 B:b1,a3,-b2");
  assert.equal(show(arrangeMenu(entries, menuPayload(groups, entries))), "Моё:a1,a2 C:c1 B:b1,a3,-b2");
});

test("new items join their group and removed ones disappear", () => {
  const saved = { groups: [{ key: "B", title: "B", items: ["/b2", "/gone", "/a1"] }, { key: "A", title: "A", items: ["/a3", "/a2"] }], hidden: ["/gone", "/a2"] };
  assert.equal(show(arrangeMenu(entries, saved)), "B:b1,b2,a1 C:c1 A:a3,-a2");
  const grown = [...entries.slice(0, 5), ["B", "b3", "/b3"], ["N", "n1", "/n1"], ...entries.slice(5)];
  assert.equal(show(arrangeMenu(grown, saved)), "B:b1,b2,b3,a1 N:n1 C:c1 A:a3,-a2");
});

test("steps cross group borders and stop at the ends", () => {
  const groups = arrangeMenu(entries, null);
  assert.equal(show(stepItem(groups, "/a3", 1)), "A:a1,a2 B:a3,b1,b2 C:c1");
  assert.equal(show(stepItem(groups, "/b1", -1)), "A:a1,a2,a3,b1 B:b2 C:c1");
  assert.equal(show(stepItem(groups, "/a1", 1)), "A:a2,a1,a3 B:b1,b2 C:c1");
  assert.equal(stepItem(groups, "/a1", -1), groups);
  assert.equal(stepItem(groups, "/c1", 1), groups);
  assert.equal(stepGroup(groups, "A", -1), groups);
});
