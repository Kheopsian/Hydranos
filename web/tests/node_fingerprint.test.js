// The Nodes page shows the certificate fingerprint recorded for a node, so it
// can be compared with the one the node printed when it enrolled; the label is
// translated in every language. Run with: node web/tests/node_fingerprint.test.js
"use strict";
const fs = require("fs");
const path = require("path");
const assert = require("assert");
const src = fs.readFileSync(process.env.APP_JS || path.join(__dirname, "..", "static", "app.js"), "utf8");

const from = src.indexOf("async function updateNodes(");
assert.ok(from > 0, "updateNodes not found");
const to = src.indexOf("\n}\n", from) + 3;
const FP = "0123456789abcdef".repeat(4);
async function paint(nodes) {
    const tb = { innerHTML: "" };
    await new Function("api", "tb", "t", "esc", `
        const document = { getElementById: () => tb };
        ${src.slice(from, to)}
        return updateNodes();`)(
        async () => nodes, tb, k => k, s => String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/"/g, "&quot;"));
    return tb.innerHTML;
}

(async () => {
    const online = { online: true, version: "4.27.0", engines: ["race"], torrents: 3 };
    const html = await paint([
        { name: "pinned", url: "https://198.51.100.20:8199", fingerprint: FP, health: online },
        { name: "plain", url: "http://127.0.0.1:8199", fingerprint: "", health: online },
    ]);
    const rows = html.split("</tr>");
    assert.ok(rows[0].includes(FP), "the fingerprint is on the pinned node's row");
    assert.ok(rows[0].includes("Certificate (SHA-256)"), "and labelled");
    assert.ok(!rows[1].includes("Certificate (SHA-256)"), "a node without one shows no label");
    // Whatever the controller sends is escaped.
    const evil = await paint([{ name: "x", url: "https://a", fingerprint: "<img src=x>", health: online }]);
    assert.ok(!evil.includes("<img"), "escaped");

    for (const lang of ["de", "es", "fr", "it", "nl", "pt"]) {
        const dict = JSON.parse(fs.readFileSync(path.join(__dirname, "..", "static", "i18n", lang + ".json"), "utf8"));
        assert.ok(dict["Certificate (SHA-256)"] && dict["Certificate (SHA-256)"] !== "Certificate (SHA-256)", lang + " has the label");
    }
    console.log("ok   node fingerprint");
})().catch(e => { console.error("FAIL", e.message); process.exit(1); });
