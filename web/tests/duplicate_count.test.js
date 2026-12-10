// The duplicate-data figures of the Config tab: counted in the background, so
// the page asks again while a count runs, and stops once it is over.
// Run with: node web/tests/duplicate_count.test.js (from the repository root).
"use strict";
const fs = require("fs"), path = require("path"), assert = require("assert");
const src = fs.readFileSync(path.join(__dirname, "..", "static", "app.js"), "utf8");
const start = src.indexOf("let _dedupRetry = 0;");
assert.ok(start >= 0, "loadDedup not found in app.js");
const body = src.slice(start, src.indexOf("\n}\n", start) + 2);

async function load(answer, visible = true) {
    const box = { innerHTML: "", offsetParent: visible ? {} : null }, timers = [];
    let asked = 0;
    const run = new Function("document", "api", "t", "pickDedupMethod", "setTimeout", "clearTimeout", body + "\nreturn loadDedup;")(
        { getElementById: () => box }, async () => { asked++; return answer; }, s => s, () => {}, f => timers.push(f), () => {});
    await run();
    const again = timers.length;
    if (timers[0]) timers[0]();
    return { html: box.innerHTML, again, asked };
}
(async () => {
    const figures = { enabled: true, groups: 18870, torrents: 41181, groups_separate_location: 3 };
    let r = await load({ enabled: true, pending: true, counting: true });
    assert.ok(r.html.includes("Counting") && r.again === 1 && r.asked === 2, "the first count: asked again");
    r = await load({ ...figures, counting: true });
    assert.ok(r.html.includes("18870") && r.html.includes("Counting") && r.asked === 2, "old figures shown, new ones asked for");
    r = await load({ ...figures, counting: false });
    assert.ok(r.html.includes("18870") && !r.html.includes("Counting") && r.again === 0, "over: not asked again");
    r = await load({ enabled: true, pending: true, counting: true }, false);
    assert.strictEqual(r.asked, 1, "nobody looks at it: not asked again");
    r = await load({ error: "no" });
    assert.ok(r.html.includes("Could not read"), "an error is said");

    // The method buttons, with the page's own function: a choice made while
    // the count runs is not saved yet, and the next answer leaves it alone.
    const pick = src.slice(src.indexOf("function pickDedupMethod("), src.indexOf("\n}\n", src.indexOf("function pickDedupMethod(")) + 2);
    const page = answers => {
        const buttons = ["off", "hardlink", "reflink"].map(m => ({ dataset: { m }, on: false, setAttribute() {}, classList: { toggle(_, v) { this.b.on = v; } } }));
        buttons.forEach(b => { b.classList.b = b; });
        const box = { innerHTML: "", offsetParent: {} }, timers = [];
        const f = new Function("document", "api", "t", "setTimeout", "clearTimeout", pick + "\n" + body + "\nreturn { loadDedup, pickDedupMethod };")(
            { getElementById: () => box, querySelectorAll: () => buttons }, async () => answers.shift(), x => x, g => timers.push(g), () => {});
        return { ...f, timers, chosen: () => buttons.filter(b => b.on).map(b => b.dataset.m).join() };
    };
    const counting = { enabled: true, method: "hardlink", pending: true, counting: true };
    const p = page([counting, { ...figures, method: "hardlink", counting: false }]);
    await p.loadDedup();
    assert.strictEqual(p.chosen(), "hardlink", "the saved method, when the tab opens");
    p.pickDedupMethod("off");
    p.timers[0]();
    await new Promise(setImmediate);
    assert.strictEqual(p.chosen(), "off", "the choice made meanwhile is kept");
    const e = page([{ error: "no" }]);
    await e.loadDedup();
    assert.strictEqual(e.chosen(), "", "an error chooses nothing");
    console.log("duplicate count: OK");
})().catch(e => { console.error(e); process.exit(1); });
