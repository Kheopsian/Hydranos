"use strict";
// The line under the hoard engine tabs ("N Torrents · Upload · Download")
// earns its place only where the stats strip does not already say it: another
// engine picked (the strip is hidden), or "All" over several engines that hold
// torrents (the strip shows the "hoard" engine alone). With a single engine
// that holds anything, it repeated the strip word for word.
const fs = require("fs"), path = require("path"), assert = require("assert");
const src = fs.readFileSync(path.join(__dirname, "../static/app.js"), "utf8");
const start = src.indexOf("function _renderEngineTabs(");
const end = src.indexOf("function _selectHoardEngine(", start);
assert.ok(start >= 0 && end > start, "_renderEngineTabs is found");
const run = (engines, picked) => new Function("engines", "picked", `
  let _hoardEngine = picked, _hoardEngineList = [];
  const strip = { style: { display: "" } };
  const summary = { textContent: "", hidden: false };
  const box = { innerHTML: "" };
  const document = {
    getElementById: id => ({ "hoard-engine-tabs": box, "hoard-engine-summary": summary })[id] || null,
    querySelector: () => strip,
  };
  const t = s => s, esc = s => s, _selectHoardEngine = () => {};
  const formatSpeed = n => n + " bps", fmtInt = n => n.toLocaleString("en-US");
  ${src.slice(start, end)}
  _renderEngineTabs(engines);
  return { strip: strip.style.display, hidden: summary.hidden, text: summary.textContent };`)(engines, picked);
const hoard = (id, n) => ({ id, role: "hoard", torrents: n, stats: { upload_rate: 1, download_rate: 0 } });
// One engine with torrents and an empty one, on "All": the strip says it all.
let r = run([hoard("hoard", 1053638), hoard("test1", 0)], "");
assert.strictEqual(r.strip, "");
assert.strictEqual(r.hidden, true, "a single engine with torrents: no repeated line");
// Several engines with torrents, on "All": the line is the only total.
r = run([hoard("hoard", 10), hoard("other", 5)], "");
assert.strictEqual(r.hidden, false, "several engines with torrents: the total is shown");
assert.ok(r.text.startsWith("15 "), r.text);
// Another engine picked: the strip is hidden, the line speaks for it.
r = run([hoard("hoard", 10), hoard("other", 1234567)], "other");
assert.strictEqual(r.strip, "none");
assert.strictEqual(r.hidden, false);
assert.ok(r.text.startsWith("1,234,567 "), "the count is formatted: " + r.text);
console.log("hoard_engine_summary: ok");
