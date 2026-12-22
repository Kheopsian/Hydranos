// Text that comes from another node, a peer or a tracker is drawn as text.
// Run with: node web/tests/untrusted_cells.test.js (from the repository root).
"use strict";
const fs = require("fs"), path = require("path"), assert = require("assert");
const src = fs.readFileSync(path.join(__dirname, "..", "static", "app.js"), "utf8").replace(/\r\n/g, "\n");
function fn(name) {
    const start = src.indexOf(`function ${name}(`);
    assert.ok(start >= 0, `${name} not found in app.js`);
    return src.slice(start, src.indexOf("\n}\n", start) + 2);
}
function column(re) {
    const line = src.split("\n").find(l => re.test(l));
    assert.ok(line, `no column matches ${re}`);
    return "(" + line.trim().replace(/,$/, "") + ")";
}
const EVIL = `<b class="x">`;
const drawn = {};
const page = new Function("drawn", `
    const window = { t: k => k }, t = window.t, _incognito = false;
    const document = { getElementById: id => (drawn[id] = drawn[id] || {}) };
    const incoName = r => r.name, trackerErrorText = m => m;
    const formatBytes = () => "0 B", formatDuration = () => "0s";
    ${["esc", "incoIP", "_pctText", "displayState", "renderTimelinePeers", "renderTimelineEvents"].map(fn).join("\n")}
    return {
        state: ${column(/id: "state", label: "State"/)}.render,
        ip: ${column(/id: "ip", label: "IP", sort: "ip"/)}.render,
        race: ${column(/id: "name", label: "Name".*uploader-badge/)}.render,
        renderTimelinePeers, renderTimelineEvents };`)(drawn);

function safe(what, html) {
    assert.ok(html.includes("&lt;b class"), `${what}: the hostile text was not drawn at all: ${html}`);
    assert.ok(!html.includes("<b class"), `${what} lets markup through: ${html}`);
}
const failures = [];
function check(what, html) {
    try { safe(what, html()); } catch (e) { failures.push(e.message); }
}

check("the State cell", () => page.state({ state: EVIL }));
check("a peer's port", () => page.ip({ ip: "192.0.2.1", port: EVIL }).replace(/title="[^"]*"/, ""));
check("the uploader badge", () => page.race({ info_hash: "aa", name: "n", uploader: EVIL, injected_peers: 1 }));
check("the injected peer count", () => page.race({ info_hash: "aa", name: "n", uploader: "", injected_peers: EVIL }));
check("a timeline event's name", () => {
    page.renderTimelineEvents([{ event: EVIL, ts: 1, peers: 1, swarm_seeds: 1, swarm_leechers: 1 }], 0);
    return drawn["tl-events-log"].innerHTML;
});
check("a timeline event's detail", () => {
    page.renderTimelineEvents([{ event: "uploader_injected", ts: 1, uploader: EVIL, injected_peers: 1 }], 0);
    return drawn["tl-events-log"].innerHTML;
});
for (const field of ["ip", "flags"]) {
    check(`a timeline peer's ${field}`, () => {
        page.renderTimelinePeers({ peers_json: JSON.stringify([{ ip: "192.0.2.1", progress: 0, [field]: EVIL }]) });
        const tbody = Object.values(drawn).find(e => /<tr>/.test(e.innerHTML || ""));
        return tbody.innerHTML;
    });
}
assert.deepStrictEqual(failures, []);

// An error message written into the page goes through esc() too.
const raw = src.split("\n").filter(l => /innerHTML = /.test(l) && /\$\{(?:String\()?\w+\.message\)?\}/.test(l));
assert.deepStrictEqual(raw, [], "an error message is written unescaped");

// What was right stays right.
assert.match(page.state({ state: "seeding" }), /<span class="state-badge state-active" title="seeding">seeding<\/span>/);
assert.match(page.ip({ ip: "192.0.2.1", port: 6881 }), />192\.0\.2\.1:6881<\/td>/);
console.log("untrusted cells OK");
