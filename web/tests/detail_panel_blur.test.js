// The detail panels scroll, and a backdrop blur inside them left stray
// colours on the row half out of view. They are opaque, so the blur showed
// nothing: neither the panel nor what it holds has one.
const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");

const css = fs.readFileSync(path.join(__dirname, "..", "static", "style.css"), "utf8")
    .replace(/\/\*[\s\S]*?\*\//g, "");
const rules = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
    .map(([, sel, body]) => ({ sel: sel.split(",").map(s => s.trim()), body }));
const blur = body => (body.match(/(?:^|[;\s])backdrop-filter:\s*([^;]+)/) || [])[1];

test("the detail panel has no backdrop blur of its own", () => {
    const own = rules.filter(r => r.sel.includes(".detail-panel"));
    assert.ok(own.length, ".detail-panel has a rule");
    for (const r of own) assert.ok([undefined, "none"].includes(blur(r.body)), blur(r.body));
});

test("whatever is blurred elsewhere and sits in the panel is not blurred there", () => {
    for (const sel of [".card", "table"]) {
        assert.ok(rules.some(r => r.sel.includes(sel) && /^blur/.test(blur(r.body) || "")), `${sel} is blurred elsewhere`);
        assert.ok(rules.some(r => r.sel.includes(`.detail-panel ${sel}`) && blur(r.body) === "none"), `${sel} in the panel`);
    }
});

test("the panel is opaque in every theme", () => {
    const own = rules.find(r => r.sel.includes(".detail-panel"));
    assert.match(own.body, /background:\s*var\(--bg-tertiary\)/);
    const values = [...css.matchAll(/--bg-tertiary:\s*([^;]+);/g)].map(m => m[1].trim());
    assert.ok(values.length >= 5);
    for (const v of values) assert.match(v, /^#[0-9a-f]{6}$/i);
});
