// Declarative event handlers, for a page whose Content-Security-Policy allows
// no inline script.
//
// The interface writes its buttons and inputs as markup, and markup cannot
// carry code under that policy: an `onclick="..."` attribute is refused by the
// browser, and so is anything that would run it through eval. What the markup
// carries instead is `data-on-click="fn(this.dataset.id)"` (also `change`,
// `input`, `keydown`, `contextmenu`): a short call, read here and run by a
// small parser of its own. This file is the only place that reads those
// attributes; it never calls eval or Function.
//
// The language is deliberately small: statements separated by `;`, an optional
// `return`, calls of the page's own functions, `Number`/`parseInt`/`parseFloat`/
// `String`, string, number and boolean literals, `this`, `event`, a few
// property reads (`dataset.x`, `value`, `checked`, `key`, `parentElement`),
// `!`, `===`, `!==`, `&&`, `||`, and the four methods the page uses on an
// element or event. The functions a handler may call are named one by one in
// CALLABLE: what the page's own buttons call, and nothing else. `api`, which
// sends any request it is told to, is not a button, so markup that reaches the
// page from outside cannot do more than press one of the page's own. A new
// handler that calls a new function adds its name there; inline_handlers.test.js
// says so when it is missing, or when no handler calls it any more. A built-in
// such as `fetch` or `eval` (whatever the window held before the page's own
// script ran) is refused even under a listed name.
(function (root) {
    "use strict";

    const EVENTS = ["click", "change", "input", "keydown", "contextmenu"];
    const BUILTINS = {
        Number: Number, parseInt: parseInt, parseFloat: parseFloat, String: String,
    };
    const METHODS = new Set(["stopPropagation", "preventDefault", "closest", "remove"]);
    const PROPS = new Set(["dataset", "value", "checked", "key", "parentElement"]);

    const CALLABLE = new Set([
        "_catModeChanged", "_catMoveTarget", "_catRenderTargets", "_catToggleTarget",
        "_changeCategorySelected", "_copyPasskeyChoice", "_copyToLocalEngine",
        "_editAnnounceSelected", "_editTrackersOfOpenTorrent", "_exportSelected", "_fetchFromNode",
        "_limitRateSelected", "_moveOnNode", "_moveToLocalEngine", "_newTagKey", "_pauseSelected",
        "_pinSelected", "_reannounceSelected", "_recheckFile", "_recheckSelected",
        "_removeSelected", "_rpToggleHist", "_rpVolDrain", "_rpVolSave", "_selectHoardEngine",
        "_sendToEngineSelected", "_setFilePriority", "_setLocationSelected", "_shareLimitsSelected",
        "_showCategoryPicker", "_showEnginePicker", "_showPasskeyPicker", "_showTagPicker",
        "_sortColumn", "_toggleOrderSelected", "_toggleSeedOnlySelected", "_toggleTagSelected",
        "_wfSyncTrigger", "activateTab", "addActionRow", "addBan", "addWatchRow", "adoptCategory",
        "banPeer", "cancelJob", "cancelTrackerMove", "changePassword", "chooseLandingPage",
        "chooseTheme", "clearTrackerAlert", "clearTrackerPasskey", "closeBulkAnnounce", "closeDetail",
        "closeHoardDetail", "closeNetPanel", "closeTrackerEditor", "closeTrackerErrors",
        "copyAccountApiKey", "copyEnrol", "copyField", "copyLogs", "deleteCategory",
        "deleteWorkflow", "editCategory", "editNode", "editTracker", "editWorkflow", "enrolNode",
        "exportLogs", "fetchPublicIp", "filterSettings", "genApiKey", "hideCategoryForm",
        "hideEngineForm", "hideEnrolCard", "hideNodeForm", "hideSmallTrackers", "hideTracker",
        "hideTrackerForm", "hideWorkflowForm", "importFromQbit", "loadConfigEngineNetwork",
        "loadJobs", "loadLogs", "loadTrackerStatsChart", "loadWorkflowsTab", "logout",
        "muteTracker", "netEgressSave", "netModeCheck", "netModeSave", "netModeSelect",
        "netWgDeleteConfig", "netWgProviderChanged", "netWgSave", "netWgUpload", "newWorkflow",
        "openEngineCreation", "openNetPanel", "openNode", "openSelectionActions", "pickDedupMethod",
        "previewTrackerFormat", "previewWorkflow", "releaseStartupPause", "removeBan",
        "removeEngine", "removeMagnet", "removeNode", "renderRaceTable", "resetHoardFilters",
        "resetPersonalisation", "resetSettings", "restartDaemon", "restartHydra", "retryMagnet",
        "rotateNodeKey", "rssCloseArticles", "rssDeleteFeed", "rssDeleteRule", "rssDownload",
        "rssEditFeed", "rssEditRule", "rssHideFeedForm", "rssHideRuleForm", "rssMarkAllRead",
        "rssNewRule", "rssOpenArticles", "rssPreviewRule", "rssRefresh", "rssRefreshAll",
        "rssSaveFeed", "rssSaveRule", "rssShowFeedForm", "rssToggleRule", "runCompare",
        "runVpnSpeedtest", "runWorkflow", "saveAddEngineFolder", "saveBulkAnnounce", "saveCategory",
        "saveConfigEngineNetwork", "saveDedupMode", "saveEngine", "saveIpFilter", "saveNode",
        "savePreallocate", "saveSettings", "saveTracker", "saveTrackerEditor", "saveWatch",
        "saveWorkflow", "scheduleHoardPage", "scrollToSection", "setHoardCatFilter",
        "setHoardCheckSub", "setHoardErrFilter", "setHoardStateFilter", "setHoardTagFilter",
        "setHoardTrackerFilter", "setUiLang", "setUnitPref", "showCategoryForm", "showEngineForm",
        "showNodeForm", "showSettingsPanel", "showTrackerErrorTorrents", "showTrackerErrors",
        "showTrackerForm", "sortHoard", "sortRace", "sortTrackers", "switchDetailTab",
        "switchHoardDetailTab", "syncActionRow", "syncCondOps", "testNode", "toggleAccountApiKey",
        "toggleColumn", "toggleEngineI2P", "toggleHiddenTrackers", "toggleHoardDetailCollapsed",
        "toggleHoardFacets", "toggleIncognito", "toggleSelectAll", "toggleStorageVolumes",
        "toggleTabVisible", "toggleTrackerFormat", "toggleWorkflow", "unhideAllTrackers",
    ]);

    function tokenize(src) {
        const out = [];
        let i = 0;
        while (i < src.length) {
            const c = src[i];
            if (/\s/.test(c)) { i++; continue; }
            if (c === "'" || c === '"') {
                let j = i + 1, s = "";
                while (j < src.length && src[j] !== c) {
                    if (src[j] === "\\" && j + 1 < src.length) {
                        const n = src[j + 1];
                        s += n === "n" ? "\n" : n === "t" ? "\t" : n;
                        j += 2;
                    } else s += src[j++];
                }
                if (j >= src.length) throw new SyntaxError("unterminated string");
                out.push({ t: "str", v: s });
                i = j + 1;
                continue;
            }
            let m = /^\d+(?:\.\d+)?/.exec(src.slice(i));
            if (m) { out.push({ t: "num", v: Number(m[0]) }); i += m[0].length; continue; }
            m = /^[A-Za-z_$][\w$]*/.exec(src.slice(i));
            if (m) { out.push({ t: "id", v: m[0] }); i += m[0].length; continue; }
            m = /^(===|!==|&&|\|\|)/.exec(src.slice(i));
            if (m) { out.push({ t: "op", v: m[0] }); i += m[0].length; continue; }
            if ("().,;!-".includes(c)) { out.push({ t: "op", v: c }); i++; continue; }
            throw new SyntaxError("unexpected " + JSON.stringify(c));
        }
        return out;
    }

    // A parsed handler is a list of statements; each is a function of the
    // context {el, ev, fns}. `fns` is where the page's own functions live.
    function parse(src) {
        const toks = tokenize(src);
        let p = 0;
        const peek = () => toks[p];
        const isOp = v => toks[p] && toks[p].t === "op" && toks[p].v === v;
        const eat = v => {
            if (!isOp(v)) throw new SyntaxError("expected " + v);
            p++;
        };

        function args() {
            const list = [];
            eat("(");
            if (!isOp(")")) {
                do list.push(expr()); while (isOp(",") && (p++, true));
            }
            eat(")");
            return list;
        }

        function primary() {
            const tk = peek();
            if (!tk) throw new SyntaxError("unexpected end");
            if (isOp("(")) { p++; const e = expr(); eat(")"); return e; }
            if (isOp("!")) { p++; const e = primary(); return c => !e(c); }
            if (isOp("-")) { p++; const e = primary(); return c => -e(c); }
            p++;
            if (tk.t === "num" || tk.t === "str") return () => tk.v;
            if (tk.t !== "id") throw new SyntaxError("unexpected " + tk.v);
            if (tk.v === "true") return () => true;
            if (tk.v === "false") return () => false;
            if (tk.v === "null") return () => null;
            if (tk.v === "undefined") return () => undefined;
            let get;
            if (tk.v === "this") get = c => c.el;
            else if (tk.v === "event") get = c => c.ev;
            else if (isOp("(")) {
                const a = args();
                const name = tk.v;
                return post(c => {
                    const fn = Object.prototype.hasOwnProperty.call(BUILTINS, name) ? BUILTINS[name] : c.fns(name);
                    if (typeof fn !== "function") throw new ReferenceError(name + " is not a page function");
                    return fn.apply(undefined, a.map(f => f(c)));
                });
            } else {
                // A bare name is read only as a callee; a variable is not a value here.
                throw new SyntaxError("unexpected name " + tk.v);
            }
            return post(get);
        }

        // `.prop` reads and `.method(args)` calls after a value.
        function post(base) {
            let cur = base;
            let prevName = "";
            while (isOp(".")) {
                p++;
                const nameTok = peek();
                if (!nameTok || nameTok.t !== "id") throw new SyntaxError("expected a name");
                p++;
                const name = nameTok.v;
                const prev = cur;
                const afterDataset = prevName === "dataset";
                prevName = name;
                if (isOp("(")) {
                    if (!METHODS.has(name)) throw new SyntaxError("method " + name + " is not allowed");
                    const a = args();
                    cur = c => {
                        const o = prev(c);
                        return o[name].apply(o, a.map(f => f(c)));
                    };
                } else {
                    cur = c => {
                        const o = prev(c);
                        if (o == null) return undefined;
                        if (!PROPS.has(name) && !afterDataset) {
                            throw new Error("property " + name + " is not allowed");
                        }
                        return o[name];
                    };
                }
            }
            return cur;
        }

        function cmp() {
            let left = unary();
            while (isOp("===") || isOp("!==")) {
                const op = toks[p++].v, l = left, r = unary();
                left = op === "===" ? c => l(c) === r(c) : c => l(c) !== r(c);
            }
            return left;
        }
        function unary() { return primary(); }
        function and() {
            let left = cmp();
            while (isOp("&&")) { p++; const l = left, r = cmp(); left = c => l(c) && r(c); }
            return left;
        }
        function expr() {
            let left = and();
            while (isOp("||")) { p++; const l = left, r = and(); left = c => l(c) || r(c); }
            return left;
        }

        const stmts = [];
        while (p < toks.length) {
            if (isOp(";")) { p++; continue; }
            if (toks[p].t === "id" && toks[p].v === "return") {
                p++;
                const e = isOp(";") || p >= toks.length ? () => undefined : expr();
                stmts.push({ ret: true, run: e });
            } else {
                stmts.push({ ret: false, run: expr() });
            }
            if (p < toks.length) eat(";");
        }
        return stmts;
    }

    const cache = new Map();
    function compile(src) {
        let prog = cache.get(src);
        if (!prog) { prog = parse(src); cache.set(src, prog); }
        return prog;
    }

    // Run a handler as the browser ran the attribute: `return false` cancels.
    function run(src, el, ev, fns) {
        const c = { el: el, ev: ev, fns: fns };
        for (const s of compile(src)) {
            const v = s.run(c);
            if (s.ret) {
                if (v === false && ev && ev.preventDefault) ev.preventDefault();
                return v;
            }
        }
        return undefined;
    }

    // What the window held before the page's own scripts ran, and the way to
    // find a function the page declared since: an own property of the window
    // that was not in that snapshot, and that `callable` names. `fetch`, `eval`,
    // `setTimeout` and the rest were there already, so no handler can name them.
    function snapshot(win) { return new Set(Object.getOwnPropertyNames(win)); }
    function resolver(win, before, callable = CALLABLE) {
        return name => (callable.has(name) && Object.prototype.hasOwnProperty.call(win, name) && !before.has(name) ? win[name] : undefined);
    }

    const SELECTOR = EVENTS.map(e => "[data-on-" + e + "]").join(",");

    function bindOne(el, doc, fns) {
        for (const type of EVENTS) {
            const attr = "data-on-" + type;
            if (!el.hasAttribute(attr)) continue;
            const src = el.getAttribute(attr);
            el.removeAttribute(attr);
            el.addEventListener(type, ev => {
                try { run(src, el, ev, fns); }
                catch (e) { if (root.console) root.console.error("handler", src, e); }
            });
        }
    }

    function bindTree(node, doc, fns) {
        if (node.nodeType !== 1) return;
        if (node.matches(SELECTOR)) bindOne(node, doc, fns);
        node.querySelectorAll(SELECTOR).forEach(el => bindOne(el, doc, fns));
    }

    // Bind what is there, then everything the page adds later.
    function install(doc, win, callable = CALLABLE) {
        const fns = resolver(win, snapshot(win), callable);
        bindTree(doc.documentElement, doc, fns);
        const obs = new root.MutationObserver(list => {
            for (const m of list) m.addedNodes.forEach(n => bindTree(n, doc, fns));
        });
        obs.observe(doc.documentElement, { childList: true, subtree: true });
        return obs;
    }

    const api = { parse: parse, compile: compile, run: run, install: install, snapshot: snapshot, resolver: resolver, EVENTS: EVENTS, CALLABLE: CALLABLE };
    if (typeof module !== "undefined" && module.exports) module.exports = api;
    else root.HydraInlineHandlers = api;
    if (root.document && root.MutationObserver && root.window === root) install(root.document, root);
})(typeof window !== "undefined" ? window : globalThis);
