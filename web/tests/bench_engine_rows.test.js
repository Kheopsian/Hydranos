// The top of the Benchmark tab: every engine, fixed or declared, is one row with
// the same four series (upload, download, peers, torrents); a row is dimmed only
// when the daemon COUNTS zero torrents; the Announces line says "not measured yet"
// once, in its own note, not in each figure. Run with:
// node web/tests/bench_engine_rows.test.js (from the repository root).
"use strict";
const fs = require("fs");
const path = require("path");
const assert = require("assert");
const src = fs.readFileSync(process.env.APP_JS || path.join(__dirname, "..", "static", "app.js"), "utf8");
const tpl = fs.readFileSync(path.join(__dirname, "..", "templates", "index.html"), "utf8");

function slice(from, to) {
    const a = src.indexOf(from), b = src.indexOf(to, a);
    assert.ok(a > 0 && b > a, from + " not found in app.js");
    return src.slice(a, b);
}

// A page of a few elements, by id: text, class list and innerHTML.
function page() {
    const els = {};
    const el = id => (els[id] = els[id] || {
        id, textContent: "", innerHTML: "", className: "", style: {},
        classList: { on: {}, toggle(c, v) { this.on[c] = !!v; } },
        classes() { return Object.keys(this.classList.on).filter(c => this.classList.on[c]); },
    });
    const tab = { classList: { contains: c => c === "active" } };
    const document = { hidden: false, getElementById: id => (id === "tab-benchmark" ? tab : el(id)) };
    return { els, el, document };
}

const live = new Function("document", `
    const t = (s, v) => (v ? s.replace(/\\{(\\w+)\\}/g, (m, k) => v[k]) : s);
    const esc = s => String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/"/g, "&quot;");
    const formatSpeed = n => n + "B/s", formatBytes = n => n + "B", fmtInt = n => String(n);
    const _showZfsOnly = () => {}, _renderReadCache = () => {};
    ${slice("function _engineIsEmpty(", "// The ARC cards and chart belong")}
    return { _engineIsEmpty, _extraEngineRowsHtml, _renderExtraBenchCards, _renderBenchmarkLive };`);

const frame = {
    race: { total_upload_rate: 10, total_download_rate: 20, total_peers: 30 },
    hoard: { active_upload_rate: 11, active_download_rate: 21, active_peers: 31 },
    engines: [
        { id: "race", stats: { upload_rate: 10, download_rate: 20, peers: 30, torrents: 120 } },
        { id: "hoard", stats: { upload_rate: 11, download_rate: 21, peers: 31, torrents: 1053702 } },
        { id: "test1", stats: { upload_rate: 0, download_rate: 0, peers: 0, torrents: 0 } },
        { id: "test2", stats: { upload_rate: 5, download_rate: 6, peers: 7 } },
    ],
};

// Dimmed only when the count is known and zero: idle is not empty, unknown is not empty.
{
    const p = page();
    const { _engineIsEmpty } = live(p.document);
    assert.strictEqual(_engineIsEmpty({ torrents: 0 }), true);
    assert.strictEqual(_engineIsEmpty({ torrents: 3 }), false);
    assert.strictEqual(_engineIsEmpty({ torrents: undefined }), false, "an unknown count is not zero");
    assert.strictEqual(_engineIsEmpty({ torrents: null }), false);
    assert.strictEqual(_engineIsEmpty({ upload_rate: 0, download_rate: 0, peers: 0, torrents: 7 }), false, "idle with torrents");
}

// The same series for every engine: the fixed rows' cells and the drawn rows' cells.
{
    const p = page();
    const { _renderBenchmarkLive } = live(p.document);
    _renderBenchmarkLive(frame);
    for (const [id, vals] of [["race", [10, 20, 30, 120]], ["hoard", [11, 21, 31, 1053702]]]) {
        const got = ["upload", "download", "peers", "torrents"].map(k => p.els[`bm-${id}-${k}`].textContent);
        assert.deepStrictEqual(got, [vals[0] + "B/s", vals[1] + "B/s", String(vals[2]), String(vals[3])], id + " figures");
    }
    const rows = p.els["bm-extra-engines"].innerHTML.split("</tr>").filter(r => r.includes("<tr"));
    assert.strictEqual(rows.length, 2, "one row per engine beyond race and hoard");
    for (const r of rows) assert.strictEqual((r.match(/<td/g) || []).length, 5, "name + four series");
    const cells = r => [...r.matchAll(/<td[^>]*>([^<]*)<\/td>/g)].map(m => m[1]);
    assert.deepStrictEqual(cells(rows[0]), ["test1", "0B/s", "0B/s", "0", "0"]);
    assert.deepStrictEqual(cells(rows[1]), ["test2", "5B/s", "6B/s", "7", "--"], "an unknown count prints --");
    assert.ok(/class="bm-empty"[^>]*data-engine="test1"/.test(rows[0]), "test1 counts zero torrents: dimmed");
    assert.ok(!rows[1].includes("bm-empty"), "test2 count unknown: not dimmed");
    assert.deepStrictEqual(p.els["bm-row-race"].classes(), [], "race has 120 torrents");
    assert.strictEqual(p.els["bm-row-race"].classList.on["bm-empty"], false);
    assert.strictEqual(p.els["bm-row-hoard"].classList.on["bm-empty"], false);
    // A fixed engine that counts zero is dimmed like the others.
    frame.engines[1].stats.torrents = 0;
    _renderBenchmarkLive(frame);
    assert.strictEqual(p.els["bm-row-hoard"].classList.on["bm-empty"], true, "hoard at 0 torrents");
    assert.strictEqual(p.els["bm-hoard-torrents"].textContent, "0");
    frame.engines[1].stats.torrents = 1053702;
}

// One "not measured yet", in the line's note; the figures keep their own sub empty.
{
    const p = page();
    const f = new Function("document", `
        const t = (s, v) => (v ? s.replace(/\\{(\\w+)\\}/g, (m, k) => v[k]) : s);
        const fmtInt = n => String(n), _fmtAnnRate = n => n.toFixed(1) + "/s", _fmtLag = s => s + "s";
        ${slice("function _renderAnnounceFigures(", "// A delay in seconds")}
        return _renderAnnounceFigures;`)(p.document);
    f([]);
    assert.strictEqual(p.els["bm-ann-note"].textContent, "not measured yet");
    for (const id of ["rate", "late", "conc", "429"]) {
        assert.strictEqual(p.els[`bm-ann-${id}`].textContent, "--");
        assert.strictEqual(p.els[`bm-ann-${id}-sub`].textContent, "", id + " carries no note of its own");
    }
    const said = Object.values(p.els).filter(e => e.textContent.includes("not measured yet"));
    assert.strictEqual(said.length, 1, "said once");
    f([{ ts: 100, hoard_announce_concurrency: 8, hoard_announce_in_flight: 3, hoard_announce_rate: 4, hoard_announce_needed: 4 }]);
    assert.strictEqual(p.els["bm-ann-note"].textContent, "", "measured: the note goes");
    assert.strictEqual(p.els["bm-ann-conc"].textContent, "3 / 8");
}

// The template keeps one note, inside the last figure's cell, and no per-figure copy.
{
    const a = tpl.indexOf('<section id="tab-benchmark"'), b = tpl.indexOf('<div class="bm-range-bar">', a);
    const block = tpl.slice(a, b);
    assert.strictEqual((block.match(/id="bm-ann-note"/g) || []).length, 1, "one note element");
    const note = block.indexOf('id="bm-ann-note"');
    assert.ok(block.lastIndexOf('<span class="bm-kv-item"', note) > block.indexOf('id="bm-ann-429"') - 400, "the note is in the refused (429) cell");
    assert.ok(block.indexOf('id="bm-ann-429"') < note, "after its figure");
    // The four figures of a group are the same cells at every width: each has a label and a value.
    for (const id of ["bm-iowait", "bm-arc-hit", "bm-arc-miss", "bm-arc-size", "bm-rc-hit", "bm-rc-reads", "bm-rc-size", "bm-rc-waste",
        "bm-ann-rate", "bm-ann-late", "bm-ann-conc", "bm-ann-429"]) {
        const i = block.indexOf(`id="${id}"`);
        assert.ok(i > 0, id + " present");
        const open = block.lastIndexOf('<span class="bm-kv-item"', i);
        assert.ok(block.slice(open, i).includes("bm-kv-k") && block.slice(open, i).includes("bm-kv-v"), id + " has its label and its value cell");
    }
}

// French: every label and title of the block has its translation, and "not measured yet" is short
// enough to sit beside the last figure.
{
    const a = tpl.indexOf('<section id="tab-benchmark"'), b = tpl.indexOf('<div class="bm-range-bar">', a);
    const block = tpl.slice(a, b);
    const fr = JSON.parse(fs.readFileSync(path.join(__dirname, "..", "static", "i18n", "fr.json"), "utf8"));
    const texts = new Set();
    for (const m of block.matchAll(/<(?:span class="bm-kv-(?:label|k)"|th(?: class="num")?)>([^<]+)</g)) texts.add(m[1].trim());
    for (const m of block.matchAll(/ title="([^"]+)"/g)) if (m[1].trim()) texts.add(m[1].trim());
    texts.add("not measured yet");
    assert.ok(texts.size >= 20, "found the labels: " + texts.size);
    for (const k of texts) assert.ok(typeof fr[k] === "string" && fr[k] !== "", "fr.json has: " + k);
    assert.ok(fr["not measured yet"].length <= 12, "the note stays short in French");
}

console.log("bench_engine_rows: ok");
