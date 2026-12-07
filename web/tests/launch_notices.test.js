"use strict";
// What changed, take care: at load the page asks /api/notices and lists the
// notices the person has not acknowledged yet in a modal. "Got it" remembers
// them by id (localStorage hydranos.notice.<id>) so they do not come back; an
// empty list shows nothing; the server's words go through esc().
const fs = require("fs"), path = require("path"), vm = require("vm"), assert = require("assert");
const src = fs.readFileSync(path.join(__dirname, "../static/app.js"), "utf8");
const tpl = fs.readFileSync(path.join(__dirname, "../templates/index.html"), "utf8");
for (const id of ["notices-modal", "notices-list", "notices-ok"]) {
    assert.ok(tpl.includes(`id="${id}"`), `${id} is in the page`);
}
const start = src.indexOf("// ── Launch notices");
const end = src.indexOf("// end of the launch notices", start);
assert.ok(start >= 0 && end > start, "the launch notices section exists");
const section = src.slice(start, end);

const NOTICE = {
    id: "download-roots-unset", level: "warning",
    title: "Download folders are not limited",
    body: "The API may name any folder except the configuration folder, the data folder and an engine's state folder.",
};

function setup(answer, stored = {}) {
    const store = { ...stored }, calls = [], events = {};
    const els = {
        "notices-modal": { style: { display: "none" } },
        "notices-list": { innerHTML: "" },
        "notices-ok": { textContent: "", onclick: null },
    };
    const context = {
        document: { getElementById: id => els[id] || null },
        window: { addEventListener: (type, cb) => { events[type] = cb; } },
        localStorage: {
            getItem: k => (k in store ? store[k] : null),
            setItem: (k, v) => { store[k] = String(v); },
        },
        api: async url => { calls.push(url); if (answer instanceof Error) throw answer; return answer; },
        t: s => s,
        esc: s => String(s).replace(/[&<>"']/g, ch => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[ch])),
        console,
    };
    vm.createContext(context);
    vm.runInContext(section + "\nthis.show = showLaunchNotices;", context);
    return { context, els, store, calls, events };
}

(async () => {
    // The page asks at load.
    let h = setup([NOTICE]);
    assert.strictEqual(typeof h.events.DOMContentLoaded, "function", "asked once the page has loaded");
    await h.context.show();
    assert.deepStrictEqual(h.calls, ["/api/notices"]);
    assert.strictEqual(h.els["notices-modal"].style.display, "", "an unacknowledged notice is shown");
    assert.ok(h.els["notices-list"].innerHTML.includes("Download folders are not limited"));
    assert.ok(h.els["notices-list"].innerHTML.includes("notice-warning"));
    assert.strictEqual(h.els["notices-ok"].textContent, "Got it");

    // "Got it" hides it and remembers it by id.
    h.els["notices-ok"].onclick();
    assert.strictEqual(h.els["notices-modal"].style.display, "none");
    assert.ok("hydranos.notice.download-roots-unset" in h.store, "the acknowledgement is kept by id");

    // The next load, with the same notice: nothing.
    h = setup([NOTICE], h.store);
    await h.context.show();
    assert.strictEqual(h.els["notices-modal"].style.display, "none", "an acknowledged notice does not come back");

    // A new id is shown, the acknowledged one is not listed again with it.
    const other = { id: "other", level: "info", title: "Other", body: "Something else" };
    h = setup([NOTICE, other], h.store);
    await h.context.show();
    assert.strictEqual(h.els["notices-modal"].style.display, "");
    assert.ok(h.els["notices-list"].innerHTML.includes("Something else"));
    assert.ok(!h.els["notices-list"].innerHTML.includes("Download folders"), "only what is new");

    // No notice (the list is set): nothing is shown.
    h = setup([]);
    await h.context.show();
    assert.strictEqual(h.els["notices-modal"].style.display, "none", "an empty list shows nothing");
    assert.strictEqual(h.els["notices-list"].innerHTML, "");

    // A failed or malformed answer shows nothing and throws nothing.
    h = setup(new Error("API error: 500"));
    await h.context.show();
    assert.strictEqual(h.els["notices-modal"].style.display, "none");
    h = setup({ not: "a list" });
    await h.context.show();
    assert.strictEqual(h.els["notices-modal"].style.display, "none");

    // What the server sent is text, never markup.
    h = setup([{ id: "x", level: "warning\"><script>", title: "<img src=x onerror=alert(1)>", body: "a & <b>b</b>" }]);
    await h.context.show();
    const html = h.els["notices-list"].innerHTML;
    assert.ok(!html.includes("<img") && !html.includes("<b>") && !html.includes("<script"), html);
    assert.ok(html.includes("&lt;img") && html.includes("a &amp; &lt;b&gt;"), html);
    console.log("launch_notices ok");
})().catch(e => { console.error(e); process.exit(1); });
