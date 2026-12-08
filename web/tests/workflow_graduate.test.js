// The workflow editor's "graduate" action: what a row sends, what it shows,
// and what the list says under a workflow that cannot run as written.
// Run with: node web/tests/workflow_graduate.test.js (from the repository
// root). Pulls the functions out of app.js, so the test reads the shipped
// code, not a copy of it.
"use strict";
const fs = require("fs");
const path = require("path");
const assert = require("assert");

const src = fs.readFileSync(path.join(__dirname, "..", "static", "app.js"), "utf8");

function fn(name) {
    const start = src.search(new RegExp("function " + name + "\\("));
    assert.ok(start >= 0, name + " not found in app.js");
    // The function ends at the first line that is a lone closing brace.
    return src.slice(start, src.indexOf("\n}\n", start) + 2);
}
function actionsList() {
    const start = src.indexOf("const WF_ACTIONS = [");
    assert.ok(start >= 0, "WF_ACTIONS not found in app.js");
    return src.slice(start, src.indexOf("\n];\n", start) + 3);
}

const t = (s, vars) => s;
const esc = (s) => String(s).replace(/[&<>"']/g, c => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
const load = (body, ret, ctx) => new Function("t", "esc", "_wfChoices", body + "\nreturn " + ret + ";")(t, esc, ctx);

const choices = { categories: ["films", "rapide"] };
const lib = load(
    [actionsList(), fn("_wfCategorySelect"), fn("_wfArgControl"), fn("_wfActionNote"),
        fn("_wfActionPayload"), fn("_wfProblemHtml"), fn("_wfTabAction")].join("\n"),
    "{ WF_ACTIONS, _wfArgControl, _wfActionNote, _wfActionPayload, _wfProblemHtml, _wfTabAction }",
    choices,
);

// It is offered, under a name that says it moves the data to the other engine.
const entry = lib.WF_ACTIONS.find(a => a.type === "graduate");
assert.ok(entry, "the editor offers graduate");
assert.ok(/graduate/.test(entry.label) && /other engine/.test(entry.label), entry.label);
// And apart from "set category", which only writes the label.
assert.ok(lib.WF_ACTIONS.some(a => a.type === "set_category"));

// What a row sends: the category, and the hardlink box.
assert.deepStrictEqual(
    lib._wfActionPayload("graduate", "films", { allow: true }),
    { type: "graduate", to: "films", allow_breaking_hardlinks: true },
);
assert.deepStrictEqual(
    lib._wfActionPayload("graduate", "films", { allow: false }),
    { type: "graduate", to: "films", allow_breaking_hardlinks: false },
);
assert.deepStrictEqual(
    lib._wfActionPayload("graduate", "films"),
    { type: "graduate", to: "films", allow_breaking_hardlinks: false },
    "no box, no breaking",
);
// The other actions are sent as they always were.
assert.deepStrictEqual(lib._wfActionPayload("set_category", "rapide", { allow: true }), { type: "set_category", to: "rapide" });
assert.deepStrictEqual(lib._wfActionPayload("set_location", "/data/x", { allow: true }), { type: "set_location", to: "/data/x", allow_breaking_hardlinks: true });
assert.deepStrictEqual(lib._wfActionPayload("delete_with_files", ""), { type: "delete", with_files: true });
assert.deepStrictEqual(lib._wfActionPayload("add_tags", "a, b,,c"), { type: "add_tags", tags: ["a", "b", "c"] });
assert.deepStrictEqual(lib._wfActionPayload("pause", ""), { type: "pause" });

// The row: a list of the node's categories with the saved one picked, and the
// hardlink box ticked as saved.
const row = lib._wfArgControl("graduate", "films", { type: "graduate", to: "films", allow_breaking_hardlinks: true });
assert.ok(/<select class="wf-a-arg">/.test(row), row);
assert.ok(/<option value="films" selected>/.test(row), row);
assert.ok(/<option value="rapide" >/.test(row), row);
assert.ok(/class="wf-a-allow" checked/.test(row), row);
const fresh = lib._wfArgControl("graduate", "", undefined);
assert.ok(!/checked/.test(fresh), "a new row breaks nothing");

// A saved category that was since deleted is still shown, not silently swapped.
assert.ok(/<option value="gone" selected>/.test(lib._wfArgControl("graduate", "gone", { to: "gone" })));

// It explains itself, and says it is not the label.
const note = lib._wfActionNote("graduate");
assert.ok(/other mode/.test(note) && /20 graduations are queued/.test(note) && /refused/.test(note) && /takes no place/.test(note), note);

// The tab of a torrent names the target.
assert.strictEqual(lib._wfTabAction({ type: "graduate", to: "films" }), entry.label + ": films");

// A workflow that cannot run says so in the list; a sound one says nothing.
assert.strictEqual(lib._wfProblemHtml(null), "");
assert.strictEqual(lib._wfProblemHtml(undefined), "");
const bad = lib._wfProblemHtml('category "films" <b>x</b>');
assert.ok(/Cannot run as written:/.test(bad) && /&lt;b&gt;x&lt;\/b&gt;/.test(bad), bad);
assert.ok(!/<b>/.test(bad), "the reason is escaped");

console.log("workflow graduate: OK");
