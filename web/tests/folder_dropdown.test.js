"use strict";
// The folder dropdown hangs off <body>. A listing that answers after the field
// lost focus used to draw it again, with nothing left to close it: it stayed
// over every tab until a reload.
const fs = require("fs"), path = require("path"), assert = require("assert");
const src = fs.readFileSync(path.join(__dirname, "../static/app.js"), "utf8");
const start = src.indexOf("let _fsDirs = [];");
const end = src.indexOf('_attachFsDropdown(document.getElementById("cat-save-path"));', start);
assert.ok(start >= 0 && end > start, "the dropdown code is found");

function harness() {
    return new Function(`
 const dropdown = { style: { display: "none" }, innerHTML: "", querySelectorAll: () => [] };
 const document = { getElementById: () => dropdown };
 const t = s => s, esc = s => s;
 const calls = [], timers = new Map(); let nextTimer = 1;
 const setTimeout = fn => { timers.set(nextTimer, fn); return nextTimer++; };
 const clearTimeout = id => timers.delete(id);
 const api = () => new Promise((resolve, reject) => calls.push({ resolve, reject }));
 ${src.slice(start, end)}
 const input = value => {
   const on = {};
   const el = { value, addEventListener: (n, fn) => { on[n] = fn; },
     getBoundingClientRect: () => ({ bottom: 0, left: 0, width: 0 }), fire: n => on[n]() };
   _attachFsDropdown(el);
   return el;
 };
 const runTimers = () => { const fns = [...timers.values()]; timers.clear(); fns.forEach(f => f()); };
 return { dropdown, calls, input, runTimers, close: _closeFsDropdown };`)();
}
const settle = () => new Promise(r => setImmediate(r));

(async () => {
    for (const how of ["resolve", "reject"]) {
        const h = harness(), el = h.input("/data/");
        el.fire("focus");
        assert.strictEqual(h.dropdown.style.display, "block", "open while loading");
        el.fire("blur"); h.runTimers();
        assert.strictEqual(h.dropdown.style.display, "none", "closed on blur");
        h.calls[0][how](how === "resolve" ? { path: "/data", dirs: ["a"] } : new Error("late"));
        await settle();
        assert.strictEqual(h.dropdown.style.display, "none", `a late ${how} does not reopen it`);
        assert.ok(!h.dropdown.innerHTML.includes("late"), "nor draw its error");
    }
    {
        const h = harness(), el = h.input("/old/");
        el.fire("focus");
        el.value = "/new/"; el.fire("input");
        h.calls[1].resolve({ path: "/new", dirs: ["n"] }); await settle();
        h.calls[0].resolve({ path: "/old", dirs: ["o"] }); await settle();
        assert.ok(h.dropdown.innerHTML.includes("/new/n"), "the listing of the current path stays");
    }
    {
        const h = harness(), a = h.input("/a/"), b = h.input("/b/");
        a.fire("focus"); a.fire("blur"); b.fire("focus"); h.runTimers();
        assert.strictEqual(h.dropdown.style.display, "block", "leaving one field does not close the next one's");
        h.calls[1].resolve({ path: "/b", dirs: ["x"] }); await settle();
        assert.ok(h.dropdown.innerHTML.includes("/b/x"));
    }
    const nav = src.slice(src.indexOf("function _activateTabNow("), src.indexOf("window.location.hash = name;"));
    assert.ok(nav.includes("_closeFsDropdown();"), "changing tab closes it");
    console.log("folder_dropdown: ok");
})().catch(e => { console.error(e); process.exit(1); });
