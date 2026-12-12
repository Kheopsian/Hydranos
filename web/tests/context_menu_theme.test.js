// The right-click menu takes its colours from the theme. Its background was a
// dark literal while its text followed the theme, so on Daylight the entries
// were dark on dark.
const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");

const css = fs.readFileSync(path.join(__dirname, "..", "static", "style.css"), "utf8");

function rule(selector) {
    const at = css.search(new RegExp("(^|\\n)" + selector.replace(/[.*+?^${}()|[\]\\]/g, "\\$&") + "\\s*\\{"));
    assert.ok(at >= 0, `${selector} has a rule`);
    const body = css.slice(css.indexOf("{", at) + 1, css.indexOf("}", at));
    return Object.fromEntries(
        body.split(";").map(d => d.split(":")).filter(p => p.length > 1)
            .map(([k, ...v]) => [k.trim(), v.join(":").trim()])
    );
}

const literal = /^#[0-9a-f]{3,8}\b|^rgb/i;

test("the menu's background and borders follow the theme", () => {
    for (const [sel, props] of [
        [".ctx-menu", ["background", "border"]],
        [".ctx-separator", ["background"]],
    ]) {
        const r = rule(sel);
        for (const p of props) {
            assert.ok(r[p], `${sel} sets ${p}`);
            const colour = r[p].replace(/^\d+px\s+solid\s+/, "");
            assert.ok(!literal.test(colour), `${sel} ${p} is a fixed colour: ${r[p]}`);
            assert.match(colour, /^var\(--/, `${sel} ${p} comes from a theme variable`);
        }
    }
});

test("every theme defines the variables the menu reads", () => {
    const themes = [...css.matchAll(/html\[data-theme="([a-z]+)"\]\s*\{([^}]*)\}/g)];
    assert.ok(themes.length >= 2);
    const vars = [".ctx-menu", ".ctx-separator"]
        .flatMap(s => Object.values(rule(s)))
        .flatMap(v => [...v.matchAll(/var\((--[a-z-]+)(,[^)]*)?\)/g)].filter(m => !m[2]).map(m => m[1]));
    for (const [, name, body] of themes) {
        for (const v of vars) {
            assert.ok(body.includes(v + ":"), `theme ${name} defines ${v}`);
        }
    }
});

// The same fault anywhere else: a surface that carries text with an opaque dark
// background written as a fixed colour, outside the themes. The veils behind
// dialogs (overlay, scrim) are dark on every theme on purpose.
test("no surface has a fixed dark background outside the themes", () => {
    const found = [];
    for (const m of css.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
        const sel = m[1].replace(/\/\*[\s\S]*?\*\//g, "").trim();
        if (/data-theme|overlay|scrim|@keyframes|^\d+%|^from|^to/.test(sel)) continue;
        for (const d of m[2].matchAll(/background(?:-color)?\s*:\s*([^;]+)/g)) {
            for (const c of d[1].matchAll(/#([0-9a-f]{6}|[0-9a-f]{3})\b|rgba?\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)\s*(?:,\s*([\d.]+))?/gi)) {
                let r, g, b, a = 1;
                if (c[1]) {
                    const h = c[1].length === 3 ? [...c[1]].map(x => x + x).join("") : c[1];
                    [r, g, b] = [0, 2, 4].map(i => parseInt(h.slice(i, i + 2), 16));
                } else {
                    [r, g, b] = [c[2], c[3], c[4]].map(Number);
                    if (c[5] !== undefined) a = Number(c[5]);
                }
                // Inside var(--x, #fallback) the theme decides.
                const inFallback = /var\(--[a-z-]+\s*,[^)]*$/.test(d[1].slice(0, c.index));
                if (!inFallback && Math.max(r, g, b) < 70 && a >= 0.5) found.push(`${sel}: ${d[1].trim()}`);
            }
        }
    }
    assert.deepStrictEqual(found, []);
});
