"use strict";
// On a phone there is no Ctrl+A: the Race and Hoard filter bars carry a button
// that selects everything the filter shows, and clears the selection once
// something is selected.
const fs = require("fs"), path = require("path"), assert = require("assert");
const src = fs.readFileSync(path.join(__dirname, "../static/app.js"), "utf8");
const tpl = fs.readFileSync(path.join(__dirname, "../templates/index.html"), "utf8");
for (const id of ["race-select-all", "hoard-select-all"]) {
    assert.ok(tpl.includes(`id="${id}"`), `${id} is in the page`);
}
const start = src.indexOf("function toggleSelectAll(");
const end = src.indexOf("// end of the select-all button", start);
assert.ok(start >= 0 && end > start, "toggleSelectAll and _syncSelectAllButtons exist");
const h = new Function(`
 let count = 0, calls = [], highlights = 0, _anchorHash = "x";
 const buttons = { "race-select-all": {textContent:""}, "hoard-select-all": {textContent:""} };
 const document = { getElementById: id => buttons[id] || null };
 const t = (s, p) => p ? s.replace("{n}", p.n) : s, fmtInt = n => String(n);
 const _selCount = () => count;
 const _clearSelection = () => { calls.push("clear"); count = 0; };
 const _updateRowHighlights = () => { highlights++; };
 const _selectAllFiltered = () => { calls.push("hoard"); count = 89000; };
 const _selectAllRace = () => { calls.push("race"); count = 12; };
 ${src.slice(start, end)}
 return { toggleSelectAll, sync: _syncSelectAllButtons, calls, buttons,
          set: n => { count = n; }, anchor: () => _anchorHash };`)();
h.sync();
assert.strictEqual(h.buttons["hoard-select-all"].textContent, "Select all");
h.toggleSelectAll("hoard");
assert.deepStrictEqual(h.calls, ["hoard"], "nothing selected: select the whole filter");
h.toggleSelectAll("race");
assert.deepStrictEqual(h.calls, ["hoard", "clear"], "something selected: clear it");
assert.strictEqual(h.anchor(), null);
h.set(0); h.toggleSelectAll("race");
assert.deepStrictEqual(h.calls, ["hoard", "clear", "race"]);
h.set(5); h.sync();
assert.strictEqual(h.buttons["race-select-all"].textContent, "Clear selection (5)");
console.log("select_all_button: ok");
