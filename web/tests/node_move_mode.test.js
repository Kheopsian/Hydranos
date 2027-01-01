// How a torrent goes between two nodes: the choice made in the menu reaches the
// request, and fast, which a private tracker counts as a download, asks first.
const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");

const app = fs.readFileSync(path.join(__dirname, "..", "static", "app.js"), "utf8");

function source(name) {
    const at = app.search(new RegExp(`\\n(async )?function ${name}\\(`));
    assert.ok(at >= 0, name);
    const open = app.indexOf("{", app.indexOf(")", at));
    for (let depth = 0, i = open; i < app.length; i++) {
        if (app[i] === "{") depth++;
        if (app[i] === "}" && --depth === 0) return app.slice(at, i + 1);
    }
}

function page(confirmed) {
    const seen = { asked: 0, sent: [] };
    const fns = ["_setNodeMoveMode", "_confirmFastMove", "_sendToEngineSelected", "_fetchFromNode"];
    const code = 'let _nodeMoveMode = "";\n' + fns.map(source).join("\n") + `\nreturn { ${fns.join(", ")} };`;
    const api = new Function("t", "_hideCtxMenu", "hydraConfirm", "_runSelection", "_bulkNote", "fetchHoardPage", code)(
        s => s, () => {},
        async () => { seen.asked++; return confirmed; },
        async (action, params) => { seen.sent.push([action, params]); return { tally: { ok: 1 } }; },
        () => {}, () => {});
    return { api, seen };
}

test("the setting decides unless the menu says otherwise", async () => {
    const { api, seen } = page(true);
    await api._sendToEngineSelected("nas", "hoard", "remove");
    api._setNodeMoveMode("direct");
    await api._fetchFromNode("nas", "race", "hoard");
    assert.deepStrictEqual(seen.sent.map(([a, p]) => [a, p.mode]), [["handoff", ""], ["node-fetch", "direct"]]);
    assert.strictEqual(seen.asked, 0);
});

test("fast asks first, and a no sends nothing", async () => {
    for (const yes of [false, true]) {
        const { api, seen } = page(yes);
        api._setNodeMoveMode("fast");
        await api._sendToEngineSelected("nas", "hoard", "remove");
        await api._fetchFromNode("nas", "race", "hoard");
        assert.strictEqual(seen.asked, 2);
        assert.deepStrictEqual(seen.sent.map(([, p]) => p.mode), yes ? ["fast", "fast"] : []);
    }
});

test("a waiting job says where the move is", () => {
    const label = new Function("t", source("_jobStateLabel") + "\nreturn _jobStateLabel;")(s => s);
    assert.strictEqual(label("waiting", "copying"), "Copying to the other node");
    assert.strictEqual(label("waiting", "committing"), "Handing over (stopped)");
    assert.strictEqual(label("waiting", "cleanup"), "Removing the old copy");
    assert.strictEqual(label("waiting"), "Waiting for the node");
    assert.strictEqual(label("done", "cleanup"), "Done");
});
