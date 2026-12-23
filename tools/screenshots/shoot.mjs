// Retakes the README screenshots: serves the real web/ folder over the fake API
// of mock.mjs, and drives a headless Chrome or Edge through each screen.
//
//   node tools/screenshots/shoot.mjs              every screenshot
//   node tools/screenshots/shoot.mjs hoard race   only these
//   node tools/screenshots/shoot.mjs --serve      no screenshot, browse it yourself
//
// Node 22 or later, no package to install. BROWSER=<path> picks the browser.
//
// It fails, and writes no image for that screen, when the UI asks for a route
// mock.mjs does not know, logs an error, or never draws what the scene waits
// for: a screen that changed has to be looked at, not published half empty.
import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { extname, join, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { NOW, answer, liveFrame, racedHash } from "./mock.mjs";

const ROOT = resolve(fileURLToPath(import.meta.url), "../../..");
const WEB = join(ROOT, "web");
const OUT = join(ROOT, "docs/img");
const WIDTH = 1680, HEIGHT = 1000, SCALE = 2;

// `run` is evaluated in the page once it is up; `ready` is polled until true.
// `full` takes the whole page instead of the window.
const drawn = id => `Chart.getChart(${JSON.stringify(id)})?.data.labels.length > 0`;
const SCENES = {
    overview: {
        file: "hydra_01_overview.png", tab: "overview",
        ready: `document.getElementById("ov-milestone-num").textContent.includes("1.42") && document.querySelectorAll("#ov-accel .ar").length > 0`,
    },
    race: {
        file: "hydra_02_race_timeline.png", tab: "race",
        run: `showDetail("${racedHash}", "local-race").then(() => switchDetailTab("timeline"))`,
        ready: `document.querySelectorAll("#race-tbody .t-row").length > 5 && document.querySelector("#tl-result .tl-pos") && ${drawn("tl-progress-chart")} && ${drawn("tl-peer-chart")}`,
    },
    hoard: {
        file: "hydra_03_hoard.png", tab: "hoard",
        ready: `document.querySelectorAll("#hoard-tbody .t-row").length > 10 && document.querySelectorAll("#hoard-tracker-chips .chip").length > 0 && document.querySelector("#hoard-volumes .vol")`,
    },
    benchmark: {
        file: "hydra_05_benchmark.png", tab: "benchmark",
        run: `document.querySelector('.bm-range-btn[data-span="86400"]').click()`,
        ready: `${drawn("chart-upload")} && ${drawn("chart-announce")} && document.getElementById("bm-rc-hit").textContent !== "--"`,
    },
    trackers: {
        file: "hydra_06_trackers.png", tab: "trackers",
        ready: `document.querySelectorAll("#trackers-tbody tr").length > 3 && ${drawn("trkstats-chart")}`,
    },
    workflows: {
        file: "hydra_07_workflows.png", tab: "workflows", full: true,
        run: `updateWorkflows().then(() => editWorkflow("wf-unlinked")).then(() => previewWorkflow())`,
        ready: `document.getElementById("wf-result").textContent.includes("matched") && document.querySelectorAll("#wf-activity tr").length > 1`,
    },
};

const version = readFileSync(join(ROOT, "CHANGELOG.md"), "utf8").match(/^## v(\d+\.\d+\.\d+)/m)[1];
const TYPES = { ".js": "text/javascript", ".css": "text/css", ".json": "application/json", ".png": "image/png", ".html": "text/html" };
const problems = [];

const server = createServer((req, res) => {
    const url = new URL(req.url, "http://localhost");
    if (url.pathname === "/api/events") {
        res.writeHead(200, { "Content-Type": "text/event-stream", "Cache-Control": "no-store" });
        const send = () => res.write(`data: ${JSON.stringify(liveFrame())}\n\n`);
        send();
        const timer = setInterval(send, 1000);
        res.on("close", () => clearInterval(timer));
        return;
    }
    if (url.pathname === "/" || url.pathname.startsWith("/static/")) {
        const file = url.pathname === "/" ? join(WEB, "templates/index.html") : resolve(WEB, "." + decodeURIComponent(url.pathname));
        if (file.startsWith(WEB + sep) && existsSync(file)) {
            res.writeHead(200, { "Content-Type": `${TYPES[extname(file)] || "application/octet-stream"}; charset=utf-8` });
            // The one construct of the template, which the daemon removes (web.rs).
            return res.end(url.pathname === "/" ? readFileSync(file, "utf8").replace("{{if not .FrontOnly}}", "").replace("{{end}}", "") : readFileSync(file));
        }
    }
    const body = answer(req.method, url, version);
    if (body === undefined) problems.push(`no mock for ${req.method} ${url.pathname}`);
    res.writeHead(body === undefined ? 404 : 200, { "Content-Type": "application/json" });
    res.end(JSON.stringify(body === undefined ? { error: "not mocked" } : body));
});

function findBrowser() {
    const found = [
        process.env.BROWSER,
        "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
        "C:/Program Files/Google/Chrome/Application/chrome.exe",
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/usr/bin/google-chrome", "/usr/bin/chromium", "/usr/bin/chromium-browser", "/usr/bin/microsoft-edge",
    ].find(p => p && existsSync(p));
    if (!found) throw new Error("no Chrome or Edge found: set BROWSER=<path>");
    return found;
}

const sleep = ms => new Promise(done => setTimeout(done, ms));
async function until(what, probe, ms = 15000) {
    for (const end = Date.now() + ms; Date.now() < end; await sleep(100)) {
        const value = await probe();
        if (value) return value;
    }
    throw new Error(`timed out waiting for ${what}`);
}

// The few lines of the DevTools protocol this needs.
async function connect(address) {
    const socket = new WebSocket(address);
    await new Promise((ok, ko) => { socket.onopen = ok; socket.onerror = () => ko(new Error("cannot reach the browser")); });
    const waiting = new Map(), listeners = [];
    let id = 0;
    socket.onmessage = ({ data }) => {
        const m = JSON.parse(data);
        if (!m.id) return listeners.forEach(l => l(m));
        const { ok, ko } = waiting.get(m.id);
        waiting.delete(m.id);
        m.error ? ko(new Error(m.error.message)) : ok(m.result);
    };
    return {
        on: l => listeners.push(l),
        send: (method, params = {}, sessionId) => new Promise((ok, ko) => {
            waiting.set(++id, { ok, ko });
            socket.send(JSON.stringify({ id, method, params, sessionId }));
        }),
    };
}

// Before any script of the page: its clock starts at NOW, and it looks like a
// signed-in browser that has already dismissed the import offer.
const PREPARE = `(() => {
    const Real = Date, offset = ${NOW * 1000} - Real.now();
    window.Date = class extends Real {
        constructor(...a) { a.length ? super(...a) : super(Real.now() + offset); }
        static now() { return Real.now() + offset; }
    };
    localStorage.clear();
    localStorage.setItem("hydra_lang", "en");
    localStorage.setItem("hydra_api_key", "demo");
    localStorage.setItem("hydra_import_dismissed", "1");
})()`;

async function shoot(browser, base, name, scene) {
    problems.length = 0;
    // A context of its own: no scene inherits what another one left behind.
    const { browserContextId } = await browser.send("Target.createBrowserContext");
    const { targetId } = await browser.send("Target.createTarget", { url: "about:blank", browserContextId });
    const { sessionId } = await browser.send("Target.attachToTarget", { targetId, flatten: true });
    const send = (method, params) => browser.send(method, params, sessionId);
    const evaluate = async expression => {
        const r = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
        if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
        return r.result.value;
    };
    browser.on(m => {
        if (m.sessionId !== sessionId) return;
        if (m.method === "Runtime.exceptionThrown") problems.push(m.params.exceptionDetails.exception?.description || m.params.exceptionDetails.text);
        if (m.method === "Runtime.consoleAPICalled" && m.params.type === "error") problems.push(m.params.args.map(a => a.description || a.value).join(" "));
    });
    const size = height => send("Emulation.setDeviceMetricsOverride", { width: WIDTH, height, deviceScaleFactor: SCALE, mobile: false });
    try {
        await send("Runtime.enable");
        await send("Page.enable");
        await size(HEIGHT);
        await send("Emulation.setTimezoneOverride", { timezoneId: "UTC" });
        await send("Emulation.setLocaleOverride", { locale: "en-US" });
        await send("Page.addScriptToEvaluateOnNewDocument", { source: PREPARE });
        await send("Page.navigate", { url: `${base}/#${scene.tab}` });
        await until("the page to start", () => evaluate(`document.readyState === "complete" && !document.getElementById("startup-overlay")`));
        await evaluate(`document.querySelector('.tab[data-tab="${scene.tab}"]').click()`);
        if (scene.run) await evaluate(scene.run);
        await until(`${name} to be drawn`, () => evaluate(`!!(${scene.ready})`));
        // The version, the exit address and the badges come on their own requests.
        await until("the header", () => evaluate(`document.getElementById("header-version").textContent && document.getElementById("header-exit-ip").textContent.includes("192.0.2.45")`));
        if (scene.full) await size(Math.max(HEIGHT, await evaluate("document.documentElement.scrollHeight")));
        await sleep(1200);   // slide-in and fade-in animations
        if (await evaluate(`document.body.innerText.includes("{{")`)) problems.push("a template marker is left on the page");
        if (problems.length) throw new Error([...new Set(problems)].join("\n  "));
        const { data } = await send("Page.captureScreenshot", { format: "png" });
        writeFileSync(join(OUT, scene.file), Buffer.from(data, "base64"));
        console.log(`${name}: docs/img/${scene.file}`);
    } catch (e) {
        const seen = [...new Set(problems)].filter(p => !e.message.includes(p));
        throw new Error([e.message, ...seen].join("\n  "));
    } finally {
        await browser.send("Target.disposeBrowserContext", { browserContextId });
    }
}

const args = process.argv.slice(2);
const serve = args.includes("--serve");
const wanted = args.filter(a => a !== "--serve");
const unknown = wanted.filter(n => !Object.hasOwn(SCENES, n));
if (unknown.length) {
    console.error(`unknown screenshot: ${unknown.join(", ")} (there are: ${Object.keys(SCENES).join(", ")})`);
    process.exit(2);
}

await new Promise((ok, ko) => server.once("error", ko).listen(serve ? 8198 : 0, "127.0.0.1", ok));
const base = `http://127.0.0.1:${server.address().port}`;

if (serve) {
    console.log(`Made-up data on ${base}, Ctrl+C to stop. Any API key signs you in.`);
} else {
    const profile = mkdtempSync(join(tmpdir(), "hydranos-shots-"));
    const child = spawn(findBrowser(), [
        "--headless=new", "--remote-debugging-port=0", `--user-data-dir=${profile}`,
        "--no-first-run", "--lang=en-US", "--no-default-browser-check", "--hide-scrollbars", "--force-color-profile=srgb", "about:blank",
    ], { stdio: "ignore" });
    const exited = new Promise(done => { child.once("exit", done); child.once("error", done); });
    let failed = 0;
    try {
        const portFile = join(profile, "DevToolsActivePort");
        const [port, path] = await until("the browser", () => {
            const lines = existsSync(portFile) ? readFileSync(portFile, "utf8").split("\n") : [];
            return lines.length > 1 && lines;
        });
        const browser = await connect(`ws://127.0.0.1:${port}${path}`);
        for (const name of wanted.length ? wanted : Object.keys(SCENES)) {
            try {
                await shoot(browser, base, name, SCENES[name]);
            } catch (e) {
                failed++;
                console.error(`${name}: FAILED\n  ${e.message}`);
            }
        }
        await Promise.race([browser.send("Browser.close").catch(() => {}), exited]);
        await Promise.race([exited, sleep(5000)]);
    } finally {
        child.kill();
        server.close();
        server.closeAllConnections();
        try { rmSync(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 }); } catch { /* a temp folder the browser still holds */ }
    }
    process.exit(failed ? 1 : 0);
}
