// The workflow list's on/off box: a refused switch is said, and the list is
// read again so that the box shows what the daemon holds.
// Run with: node web/tests/workflow_toggle.test.js (from the repository root).
"use strict";
const fs = require("fs");
const path = require("path");
const assert = require("assert");

const src = fs.readFileSync(path.join(__dirname, "..", "static", "app.js"), "utf8");
const start = src.indexOf("async function toggleWorkflow(");
assert.ok(start >= 0, "toggleWorkflow not found in app.js");
const body = src.slice(start, src.indexOf("\n}\n", start) + 2);

async function toggle(post) {
    const seen = { alerts: [], reloads: 0, sent: null };
    const api = async (url, opts) => {
        if (!opts) return [{ id: "w", enabled: true }];
        seen.sent = JSON.parse(opts.body);
        return post();
    };
    const run = new Function("api", "alert", "updateWorkflows", body + "\nreturn toggleWorkflow;")(
        api, m => seen.alerts.push(m), () => { seen.reloads++; });
    await run("w", false);
    return seen;
}

(async () => {
    const ok = await toggle(() => ({}));
    assert.deepStrictEqual(ok, { alerts: [], reloads: 1, sent: { id: "w", enabled: false } });

    const refused = await toggle(() => { throw new Error("why not"); });
    assert.deepStrictEqual(refused.alerts, ["why not"], "the refusal is shown");
    assert.strictEqual(refused.reloads, 1, "the box goes back to what is stored");
    console.log("workflow toggle: OK");
})().catch(e => { console.error(e); process.exit(1); });
