"use strict";
// On a phone there is no Ctrl+A: the Race and Hoard filter bars carry a button
// that selects everything the filter shows, and clears the selection once
// something is selected.
const fs = require("fs"), path = require("path"), assert = require("assert");
const src = fs.readFileSync(path.join(__dirname, "../static/app.js"), "utf8");
const tpl = fs.readFileSync(path.join(__dirname, "../templates/index.html"), "utf8");
for (const id of ["race-select-all", "hoard-select-all", "race-sel-actions", "hoard-sel-actions"]) {
    assert.ok(tpl.includes(`id="${id}"`), `${id} is in the page`);
}
const start = src.indexOf("function toggleSelectAll(");
const end = src.indexOf("// end of the select-all button", start);
assert.ok(start >= 0 && end > start, "toggleSelectAll and _syncSelectAllButtons exist");
const h = new Function(`
 let count = 0, calls = [], highlights = 0, _anchorHash = "x";
 const buttons = { "race-select-all": {textContent:""}, "hoard-select-all": {textContent:""},
   "race-sel-actions": {style:{display:"none"}, getBoundingClientRect: () => ({left: 10, bottom: 50})},
   "hoard-sel-actions": {style:{display:"none"}} };
 const menus = [];
 const _showCtxMenu = (x, y) => menus.push([x, y]);
 const document = { getElementById: id => buttons[id] || null };
 const t = (s, p) => p ? s.replace("{n}", p.n) : s, fmtInt = n => String(n);
 const _selCount = () => count;
 const _clearSelection = () => { calls.push("clear"); count = 0; };
 const _hideCtxMenu = () => calls.push("hide-menu");
 const _updateRowHighlights = () => { highlights++; };
 const _selectAllFiltered = () => { calls.push("hoard"); count = 89000; };
 const _selectAllRace = () => { calls.push("race"); count = 12; };
 ${src.slice(start, end)}
 return { toggleSelectAll, sync: _syncSelectAllButtons, open: openSelectionActions, menus, calls, buttons,
          set: n => { count = n; }, anchor: () => _anchorHash };`)();
h.sync();
assert.strictEqual(h.buttons["hoard-select-all"].textContent, "Select all");
h.toggleSelectAll("hoard");
assert.deepStrictEqual(h.calls, ["hoard"], "nothing selected: select the whole filter");
h.toggleSelectAll("race");
assert.deepStrictEqual(h.calls, ["hoard", "hide-menu", "clear"], "something selected: close the menu, clear it");
assert.strictEqual(h.anchor(), null);
h.set(0); h.toggleSelectAll("race");
assert.deepStrictEqual(h.calls, ["hoard", "hide-menu", "clear", "race"]);
h.set(5); h.sync();
assert.strictEqual(h.buttons["race-select-all"].textContent, "Clear selection (5)");
// The Actions button: shown only with a selection, opens the row menu under itself.
assert.strictEqual(h.buttons["race-sel-actions"].style.display, "", "shown with a selection");
let stopped = 0;
h.open({ stopPropagation: () => stopped++ }, h.buttons["race-sel-actions"]);
assert.deepStrictEqual(h.menus, [[10, 54]], "menu opened under the button");
assert.strictEqual(stopped, 1, "the click does not reach the document, which would close it");
h.set(0); h.sync();
assert.strictEqual(h.buttons["hoard-sel-actions"].style.display, "none", "hidden without a selection");
h.open({ stopPropagation: () => {} }, h.buttons["race-sel-actions"]);
assert.strictEqual(h.menus.length, 1, "nothing to act on: no menu");
// The click on the button must survive the document's click handler, which
// clears the selection for any click outside the list and its panels: a test
// of toggleSelectAll alone passed while the button undid its own work.
{
    const anchor = src.indexOf('e.target.closest("#bulk-dock")');
    const hStart = src.lastIndexOf('document.addEventListener("click", e => {', anchor);
    const hEnd = src.indexOf("\n});", anchor) + 4;
    assert.ok(hStart >= 0 && anchor > hStart, "the document click handler is found");
    const doc = new Function(`
     let cleared = 0, handler = null;
     const document = { addEventListener: (k, f) => { handler = f; } };
     const _hideCtxMenu = () => {}, _updateRowHighlights = () => {};
     const closeDetail = () => {}, closeHoardDetail = () => {};
     const _clearSelection = () => { cleared++; };
     ${src.slice(hStart, hEnd)}
     return { click: target => handler({ target }), cleared: () => cleared };`)();
    // The two buttons share the class; closest() answers for it only.
    const onButton = { isConnected: true, closest: sel => sel === ".btn-select-all" ? {} : null };
    doc.click(onButton);
    assert.strictEqual(doc.cleared(), 0, "a click on Select all or Actions does not clear the selection");
    const outside = { isConnected: true, closest: () => null };
    doc.click(outside);
    assert.strictEqual(doc.cleared(), 1, "a click in empty space still does");
}
console.log("select_all_button: ok");
