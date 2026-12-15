// The Seeds / Leechers cells of the torrent list and the DHT lines of the
// panel: the trackers' figure unless no tracker has counted, the DHT's
// estimate (BEP 33) starred then.
// Run with: node web/tests/dht_swarm_cell.test.js (from the repository root).
"use strict";
const fs = require("fs"), path = require("path"), assert = require("assert");
const src = fs.readFileSync(path.join(__dirname, "..", "static", "app.js"), "utf8");
function fn(name) {
    const start = src.indexOf(`function ${name}(`);
    assert.ok(start >= 0, `${name} not found in app.js`);
    return src.slice(start, src.indexOf("\n}\n", start) + 2);
}
const esc = s => String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;");
const { cell, text } = new Function("esc", fn("_dhtEstimateText") + fn("_swarmCell") + "\nreturn { cell: _swarmCell, text: _dhtEstimateText };")(esc);

// A row with no estimate: the cell is what it always was, whatever the tracker said.
assert.strictEqual(cell({ swarm_seeds: 7 }, "seeds"), "<td>7</td>");
assert.strictEqual(cell({ swarm_seeds: 0, swarm_leechers: 0 }, "leechers"), "<td>0</td>");
assert.strictEqual(cell({}, "seeds"), "<td>-</td>");

// A tracker answered 0 and the DHT counts 1225: the 0 is a real 0.
const answered = { swarm_seeds: 0, swarm_leechers: 0, swarm_counted: true, dht_swarm_seeds: 1225, dht_swarm_leechers: 40 };
assert.strictEqual(cell(answered, "seeds"), "<td>0</td>");
assert.strictEqual(cell(answered, "leechers"), "<td>0</td>");

// No tracker has answered: the estimate, starred, with its tooltip.
const silent = { swarm_seeds: 0, swarm_leechers: 0, swarm_counted: false, dht_swarm_seeds: 1225, dht_swarm_leechers: 40 };
assert.strictEqual(cell(silent, "seeds"), '<td title="DHT estimate (no tracker count)">1225*</td>');
assert.strictEqual(cell(silent, "leechers"), '<td title="DHT estimate (no tracker count)">40*</td>');

// A full filter is a floor.
assert.strictEqual(cell({ ...silent, dht_swarm_seeds: 7800, dht_swarm_saturated: true }, "seeds"),
    '<td title="DHT estimate (no tracker count)">≥7800*</td>');

// An estimate of 0 is an estimate (the DHT looked and found nobody).
assert.strictEqual(cell({ ...silent, dht_swarm_seeds: 0 }, "seeds"), '<td title="DHT estimate (no tracker count)">0*</td>');

// The panel lines: a number, "≥ N" when saturated, a dash for none.
assert.strictEqual(text(1225, false), "1225");
assert.strictEqual(text(7800, true), "≥ 7800");
assert.strictEqual(text(0, false), "0");
assert.strictEqual(text(null, false), "—");
assert.strictEqual(text(undefined, true), "—");

// The page wires them: both tables use the cell, and the panel reads the fields.
assert.strictEqual((src.match(/_swarmCell\(t, "seeds"\)/g) || []).length, 2);
assert.strictEqual((src.match(/_swarmCell\(t, "leechers"\)/g) || []).length, 2);
assert.ok(src.includes('getElementById("detail-dht-seeds").textContent = _dhtEstimateText(d.dht_swarm_seeds, d.dht_swarm_saturated)'));
assert.ok(src.includes('getElementById("detail-dht-leechers").textContent = _dhtEstimateText(d.dht_swarm_leechers, d.dht_swarm_saturated)'));
const html = fs.readFileSync(path.join(__dirname, "..", "templates", "index.html"), "utf8");
assert.ok(html.includes('id="detail-dht-seeds"') && html.includes('id="detail-dht-leechers"'));
console.log("dht_swarm_cell: ok");
