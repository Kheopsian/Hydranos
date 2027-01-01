// Hydranos WebUI - Dashboard

// A key handed over in the URL FRAGMENT, by the fleet page of another Hydranos
// opening this one (`/node/<name>/open`). Consumed before anything reads
// API_KEY, then stripped from the address bar with replaceState so a reload or
// a bookmark does not carry it.
//
// The fragment is chosen over a query string because it is never sent to any
// server: it appears in no access log and in no Referer. What it leaves behind
// is an entry in THIS origin's localStorage -- the same place, and the same
// exposure, as a key typed into the login box by hand.
//
// Any page can link here with a fragment of its own, and nothing tells that
// link from the fleet page's. So a key this browser already holds is replaced
// only if the user says so.
(function adoptKeyFromFragment() {
    try {
        const m = /(?:^|[#&])key=([^&]+)/.exec(location.hash || "");
        if (!m) return;
        history.replaceState(null, "", location.pathname + location.search);
        const key = decodeURIComponent(m[1]);
        const held = localStorage.getItem("hydra_api_key");
        if (!key || key === held) return;
        if (held && !confirm(t("This link carries another API key. Replace the one saved in this browser? Only accept if you opened it from your own Hydranos."))) return;
        localStorage.setItem("hydra_api_key", key);
    } catch (e) { /* a hostile fragment must not stop the page loading */ }
})();

const API_KEY = localStorage.getItem("hydra_api_key") || "";

// What a stream or a navigation carries instead of the key. EventSource, a
// form POST and a window.open cannot set a header, and the key in their URL
// ends up in the browser history, a proxy's access log and the Referer. The
// daemon's own session cookie (HttpOnly, the one the qBittorrent login sets)
// goes with every same-origin request, so the page signs in once with the key
// it already holds and lets the cookie authenticate those. The key travels in
// a request body and in a header, never in an address. Resolves true when
// this browser holds a live session afterwards.
let _sessionReady = null;
function ensureSession(force) {
    if (!API_KEY) return Promise.resolve(false);
    if (_sessionReady && !force) return _sessionReady;
    _sessionReady = (async () => {
        try {
            // A session already live (a reload inside its hour) costs one
            // light request, not a new session per page load.
            const live = await fetch("/api/provenance", { credentials: "same-origin" });
            if (live.ok) return true;
            // Only a key the daemon accepts is worth a login: a stale key
            // would otherwise count against this address's failed attempts.
            const keyed = await fetch("/api/provenance", { headers: { "X-Api-Key": API_KEY } });
            if (!keyed.ok) return false;
            const res = await fetch("/api/v2/auth/login", {
                method: "POST",
                credentials: "same-origin",
                // The key header also tells the daemon this is its own page,
                // whatever a proxy did to Host.
                headers: { "Content-Type": "application/x-www-form-urlencoded", "X-Api-Key": API_KEY },
                body: "username=hydranos&password=" + encodeURIComponent(API_KEY),
            });
            return (await res.text()).trim() === "Ok.";
        } catch (_) {
            return false;
        }
    })();
    return _sessionReady;
}
let _provenance = null;
const POLL_INTERVAL = 1000;

let _sessionBaselineUl = null;
let _sessionBaselineDl = null;

// The dot answers "can a peer open a connection to us", from what actually
// happened: a peer from outside connected to the engine since it started
// (`inbound_peers`). A probe we sent ourselves would turn around at our own
// router and prove nothing. Until 4.4 the route answered constants, so the dot
// was red on every install whatever the network did.
function _forwardLine(f) {
    f = f || {};
    if ((f.by === "upnp" || f.by === "natpmp") && !f.udp)
        return t("port {port} forwarded by {by}, TCP only: {why}", { port: f.external_port, by: f.by, why: f.udp_error || "" });
    if (f.by === "upnp" || f.by === "natpmp") return t("port {port} forwarded by {by}, TCP and UDP", { port: f.external_port, by: f.by });
    if (f.by === "wireguard") return t("port {port} forwarded by the WireGuard tunnel", { port: f.external_port });
    if (f.by === "gluetun") return f.pending ? t("waiting for gluetun's port") : t("port {port} taken from gluetun", { port: f.external_port });
    if (f.by === "off") return t("automatic port forwarding is off");
    if (f.by === "pending") return t("the router has not answered yet");
    if (f.refused) return t("not forwarded: {why}", { why: f.refused });
    if (f.error) return t("not forwarded: {why}", { why: f.error });
    return t("not forwarded");
}

async function fetchPortForward() {
    try {
        const d = await api("/api/port-forward");
        const dot = document.getElementById("health-dot");
        const engines = d.engines || [];
        const cls = !d.listen_healthy ? "error" : (d.all_connectable ? "ok" : "warn");
        if (dot) {
            dot.className = "health-dot " + cls;
            const lines = engines.map(e => {
                const head = e.reachable === "yes"
                    ? t("{engine}: {n} peers from outside connected on port {port}", { engine: e.engine, n: e.inbound_peers, port: e.listen_port })
                    : (e.reachable === "no"
                        ? t("{engine}: not listening (port {port} could not be bound)", { engine: e.engine, port: e.listen_port })
                        : t("{engine}: listening on port {port}, no peer from outside yet (not proven)", { engine: e.engine, port: e.listen_port }));
                return head + " — " + _forwardLine(e.forward);
            });
            const row = dot.closest(".health-row") || dot;
            row.title = lines.join("\n");
        }
        _ipv6Wanted = !!d.ipv6_wanted;
        // The header address is written by the per-engine measurement now (see
        // updateNetPoly). This one is the whole process's default route, which
        // is not any engine's exit as soon as one is bound to a tunnel.
    } catch {}
}

// Whether IPv6 was asked for in the settings. Remembered so the manual refresh,
// which only knows the addresses, still renders the same thing as the poll.
let _ipv6Wanted = false;

// One node's exit address as {html, title}, one line per family. Shared by the
// header and the agents table so a remote node reads exactly like this one.
function _exitIPMarkup(v4, v6, v6Wanted) {
    const lines = [], tips = [];
    if (v4) { lines.push(`<span class="ip-line">${esc(incoExitIP(v4))}</span>`); tips.push(incoExitIP(v4)); }
    if (v6) {
        lines.push(`<span class="ip-line">${esc(incoExitIP(v6))}</span>`);
        tips.push(incoExitIP(v6));
    } else if (v6Wanted) {
        // Asked for, not available: saying so beats a lone v4 that passes for a
        // working dual stack.
        lines.push(`<span class="ip-line net-warn">${esc(t("IPv6 unavailable"))}</span>`);
        tips.push(t("IPv6 is enabled in the settings, but this host has no IPv6 address, so nothing is listening or announced on it."));
        return { html: lines.join(""), title: tips.join(" / ") };
    }
    // The tooltip holds every address, masked the same way, so a clipped line
    // is never the only copy and incognito stays incognito on hover.
    return { html: lines.join("") || "\u2014", title: tips.join(" / ") };
}

// The single place the header address is written. Two writers used to race
// here, and the one behind the click knew nothing about IPv6, so refreshing by
// hand dropped the second address.
function _renderHeaderIP(v4, v6) {
    const el = document.getElementById("header-exit-ip");
    if (!el || (!v4 && !v6)) return;
    const m = _exitIPMarkup(v4, v6, _ipv6Wanted);
    el.innerHTML = m.html;
    el.title = m.title;
}

// Filled by updateNetPoly (below). Declared here because fetchPublicIp, which
// runs first, has to know whether the per-engine measurement owns the header.
let _netEngines = [];

let ipScrambleTimer = null;
// Slot-machine scramble on the exit-IP text while a manual refresh is in flight.
// What the field held before the animation covered it, so the animation can
// never be the final state.
let _ipScramblePrev = null;
function startIpScramble(el) {
    if (!el) return;
    stopIpScramble();
    _ipScramblePrev = el.innerHTML;
    const chars = "0123456789.";
    el.style.fontFamily = "ui-monospace, monospace";
    ipScrambleTimer = setInterval(() => {
        let out = "";
        for (let i = 0; i < 11; i++) out += chars[(Math.random() * chars.length) | 0];
        el.textContent = out;
    }, 45);
}
function stopIpScramble() {
    const running = ipScrambleTimer !== null;
    if (ipScrambleTimer) { clearInterval(ipScrambleTimer); ipScrambleTimer = null; }
    const el = document.getElementById("header-exit-ip");
    if (el) el.style.fontFamily = "";
    // Put back what was there. Whoever has a fresh address overwrites this a
    // moment later; without it, any path that stops the animation without
    // rendering leaves random digits in the header as the finished result.
    if (running && el && _ipScramblePrev !== null) el.innerHTML = _ipScramblePrev;
    _ipScramblePrev = null;
}

async function fetchPublicIp(force) {
    const hdrScr = document.getElementById("header-exit-ip");
    const prevHdr = hdrScr ? hdrScr.textContent : "";
    let ipUpdated = false;
    const rbtn = document.querySelector(".ip-refresh-btn");
    if (force) { startIpScramble(hdrScr); if (rbtn) rbtn.classList.add("spin"); }
    try {
        const d = await api("/api/public-ip" + (force ? "?refresh=1" : ""));
        if (d.ip && d.ip !== "unknown") {
            if (force) stopIpScramble();
            // This is the PROCESS's exit -- its default route -- which is not
            // any engine's as soon as one is bound to a tunnel. It only writes
            // the header while the per-engine measurement has nothing to say.
            if (!_netEngines.some(e => e.exit_ip)) _renderHeaderIP(d.ip, d.ip_v6);
            ipUpdated = true;
            // Leak detection: any IP that is NOT our home WAN means we're
            // properly behind a tunnel. Avoids hardcoding takehost IPs which
            // change when DPI bans hit and we rotate to a new VPS IP.
            // Direct mode (prod direct depuis 2026-08-01) : l'IP maison EST
            // l'exit voulu, plus une fuite. Le dot suit le port-forward/listen.
            const el = document.getElementById("tunnel-info");
            const dot = document.getElementById("health-dot");
            if (el) el.classList.remove("tunnel-leak");
            const _leakRow = el && el.querySelector(".tunnel-leak-row");
            if (_leakRow) _leakRow.remove();
            if (dot) { dot.style.background = ""; dot.title = t("Exit IP: {ip}", { ip: d.ip + (d.ip_v6 ? " / " + d.ip_v6 : "") }); }
            const exitEl = document.getElementById("proxy-exit-ip");
            if (exitEl) exitEl.textContent = incoExitIP(d.ip_v6 || d.ip);
        }
    } catch {}
    finally {
        if (force) {
            stopIpScramble();
            if (rbtn) rbtn.classList.remove("spin");
            if (!ipUpdated && hdrScr) hdrScr.textContent = prevHdr;
            // A manual refresh means "measure again", which for the engines
            // happens on the node: ask for it, then read the result once it has
            // had time to land rather than holding the click open for it.
            try { await api("/api/network/engines?refresh=1"); } catch (_) {}
            setTimeout(updateNetPoly, 4000);
        }
    }
}

// ─── Utilities ──────────────────────────────────────────

// ─── Personalisation: themes, and which tabs you actually want ─────────────
//
// Both live in localStorage, next to the unit and incognito preferences that
// were already there. Deliberately NOT in default.toml: this is one person's
// view of one browser, and writing it to the daemon config would make an
// operator hiding the Race tab hide it for everyone on the instance -- and
// would need a restart banner to change a colour.
//
// The daemon serves the same page to everyone either way; hiding a tab hides
// a link, not an endpoint. Nothing here is a permission.

const THEMES = [
    { id: "abyss",    name: "Abyss",    swatch: ["#080c14", "#58a6ff", "#f0883e"] },
    { id: "slate",    name: "Slate",    swatch: ["#0d0d0f", "#7dd3fc", "#fb923c"] },
    { id: "ember",    name: "Ember",    swatch: ["#120e0b", "#e0b062", "#ff9d4d"] },
    { id: "kelp",     name: "Kelp",     swatch: ["#06110d", "#4fd1a5", "#f0a03e"] },
    { id: "daylight", name: "Daylight", swatch: ["#f4f6fa", "#1f6feb", "#c2601a"] },
];
const DEFAULT_THEME = "abyss";

// Config is never hideable: it is the only way back to this panel, and a user
// who hid it would have to clear their browser storage to undo it.
const UNHIDEABLE_TABS = ["overview", "config"];

function currentTheme() {
    const v = localStorage.getItem("hydra_theme") || DEFAULT_THEME;
    return THEMES.some(t => t.id === v) ? v : DEFAULT_THEME;
}

function applyTheme(id) {
    document.documentElement.setAttribute("data-theme", currentThemeSet(id));
}

// Stores and returns, so applyTheme stays the one place that touches the DOM.
function currentThemeSet(id) {
    if (id && THEMES.some(t => t.id === id)) {
        localStorage.setItem("hydra_theme", id);
        return id;
    }
    return currentTheme();
}

function hiddenTabs() {
    try {
        const raw = JSON.parse(localStorage.getItem("hydra_hidden_tabs") || "[]");
        return Array.isArray(raw) ? raw.filter(x => !UNHIDEABLE_TABS.includes(x)) : [];
    } catch (_) {
        return [];
    }
}

// Only visible navigation destinations can be used as a landing page.
function landingPage(hash = "") {
    const hidden = hiddenTabs();
    const available = Array.from(document.querySelectorAll("nav .tab"))
        .map(tab => tab.dataset.tab).filter(id => !hidden.includes(id));
    const requested = hash.replace(/^#/, "");
    if (available.includes(requested)) return requested;
    const saved = localStorage.getItem("hydra_landing_page");
    return available.includes(saved) ? saved : "overview";
}

function chooseLandingPage(id) {
    localStorage.setItem("hydra_landing_page", landingPage("#" + id));
}

function setHiddenTabs(list) {
    localStorage.setItem("hydra_hidden_tabs", JSON.stringify(list.filter(x => !UNHIDEABLE_TABS.includes(x))));
    applyHiddenTabs();
    renderPersonalisation();
}

function applyHiddenTabs() {
    const hidden = hiddenTabs();
    document.querySelectorAll("nav .tab").forEach(tab => {
        tab.style.display = hidden.includes(tab.dataset.tab) ? "none" : "";
        if (tab.dataset.tab === "trackers") tab.parentElement.style.display = tab.style.display;
    });
    // Landing on a hidden tab -- from a bookmarked #hash, or from hiding the
    // one you are standing on -- would leave the page on a section with no way
    // back to it. Step off it rather than leave a tab active and invisible.
    const active = document.querySelector(".tab.active");
    if (active && hidden.includes(active.dataset.tab)) {
        activateTab("overview");
    }
}

// Rendered into the Config page every time it opens, so it always agrees with
// what is stored even if another tab of the same browser changed it.
function renderPersonalisation() {
    const themeBox = document.getElementById("perso-themes");
    if (themeBox) {
        const active = currentTheme();
        themeBox.innerHTML = THEMES.map(th => `
            <button type="button" class="theme-card${th.id === active ? " active" : ""}"
                    data-theme-id="${esc(th.id)}" data-on-click="chooseTheme(this.dataset.themeId)"
                    aria-pressed="${th.id === active}">
                <span class="theme-swatch">
                    ${th.swatch.map(c => `<i style="background:${esc(c)}"></i>`).join("")}
                </span>
                <span class="theme-name">${esc(th.name)}</span>
            </button>`).join("");
    }

    const landing = document.getElementById("perso-landing");
    if (landing) {
        const hidden = hiddenTabs();
        landing.innerHTML = Array.from(document.querySelectorAll("nav .tab"))
            .filter(tab => !hidden.includes(tab.dataset.tab))
            .map(tab => {
                const label = Array.from(tab.childNodes).filter(n => n.nodeType === Node.TEXT_NODE)
                    .map(n => n.nodeValue).join("").trim() || tab.dataset.tab;
                return `<option value="${esc(tab.dataset.tab)}">${esc(label)}</option>`;
            }).join("");
        landing.value = landingPage();
    }

    const tabBox = document.getElementById("perso-tabs");
    if (tabBox) {
        const hidden = hiddenTabs();
        // Read the tabs off the page rather than from a second list here: a
        // tab added to the nav and forgotten here would be one nobody could
        // hide, and worse, one this panel would silently drop.
        const tabs = Array.from(document.querySelectorAll("nav .tab"));
        tabBox.innerHTML = tabs.map(tab => {
            const id = tab.dataset.tab;
            // Not textContent: the Trackers tab carries a count badge inside
            // it, and reading the whole node gave a checkbox labelled
            // "Trackers7". Take the text nodes only.
            const label = Array.from(tab.childNodes)
                .filter(n => n.nodeType === Node.TEXT_NODE)
                .map(n => n.nodeValue)
                .join("")
                .trim() || id;
            const locked = UNHIDEABLE_TABS.includes(id);
            const shown = !hidden.includes(id);
            return `<label class="perso-tab${locked ? " locked" : ""}"${locked ? ` title="${esc(t("Always shown: this is the way back to these settings."))}"` : ""}>
                <input type="checkbox" data-tab-id="${esc(id)}" ${shown ? "checked" : ""} ${locked ? "disabled" : ""}
                       data-on-change="toggleTabVisible(this)">
                <span>${esc(label)}</span>
            </label>`;
        }).join("");
    }
}

function chooseTheme(id) {
    applyTheme(id);
    renderPersonalisation();
}

function toggleTabVisible(input) {
    const id = input.dataset.tabId;
    const hidden = new Set(hiddenTabs());
    if (input.checked) hidden.delete(id); else hidden.add(id);
    setHiddenTabs(Array.from(hidden));
}

function resetPersonalisation() {
    localStorage.removeItem("hydra_theme");
    localStorage.removeItem("hydra_hidden_tabs");
    localStorage.removeItem("hydra_landing_page");
    applyTheme(DEFAULT_THEME);
    applyHiddenTabs();
    renderPersonalisation();
}

function _unitSize() { return localStorage.getItem("hydra_unit_size") || "binary"; }
function _unitSpeed() { return localStorage.getItem("hydra_unit_speed") || "bytes"; }
function setUnitPref(kind, value) {
    localStorage.setItem(kind === "size" ? "hydra_unit_size" : "hydra_unit_speed", value);
    try { updateOverview(); } catch (_) {}
    try { if (typeof _scheduleHoardRender === "function") _scheduleHoardRender(); } catch (_) {}
    try { if (typeof updateRaceTorrents === "function") updateRaceTorrents(); } catch (_) {}
}

function formatBytes(bytes) {
    if (bytes === 0) return "0 B";
    const decimal = _unitSize() === "decimal";
    const k = decimal ? 1000 : 1024;
    const sizes = decimal
        ? ["B", "KB", "MB", "GB", "TB", "PB"]
        : ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    // Clamped at 0 too: a chart axis ticks at fractions of a byte on an idle
    // node, the logarithm goes negative, and sizes[-1] printed "819.2 undefined/s".
    const i = Math.max(0, Math.min(Math.floor(Math.log(bytes) / Math.log(k)), sizes.length - 1));
    return (bytes / Math.pow(k, i)).toPrecision(4) + " " + sizes[i];
}

function formatSpeed(bytesPerSec) {
    return _unitSpeed() === "bits" ? formatGbps(bytesPerSec) : formatBytes(bytesPerSec) + "/s";
}

// Switching language reloads the page on purpose: re-translating a DOM that is
// already translated cannot work, since the English key it was built from is
// gone by then. Same reasoning as the first-run picker.
function setUiLang(code) {
    I18N.setLang(code).then(() => location.reload());
}

function _languageCardHTML() {
    const cur = I18N.current();
    const opts = I18N.languages.map(l =>
        `<option value="${l.code}"${l.code === cur ? " selected" : ""}>${l.label}</option>`
    ).join("");
    return `<div class="settings-section" style="margin-bottom:18px">
        <div class="settings-section-title">${t("Language")}</div>
        <div class="settings-row">
            <div class="sr-label"><span class="sr-key">${t("Interface language")}</span><span class="sr-desc">${t("Language of the WebUI. Stored in this browser, so each browser can differ. Changing it reloads the page.")}</span></div>
            <div class="sr-field"><select class="sr-input" data-on-change="setUiLang(this.value)">${opts}</select></div>
        </div>
    </div>`;
}

function _unitsCardHTML() {
    const sz = _unitSize(), sp = _unitSpeed();
    const opt = (v, cur, label) => `<option value="${v}"${v === cur ? " selected" : ""}>${label}</option>`;
    return `<div class="settings-section" style="margin-bottom:18px">
        <div class="settings-section-title">${t("Display units")}</div>
        <div class="settings-row">
            <div class="sr-label"><span class="sr-key">${t("Sizes")}</span><span class="sr-desc">${t("Binary (MiB, \u00d71024) or decimal (MB, \u00d71000).")}</span></div>
            <div class="sr-field"><select class="sr-input" data-on-change="setUnitPref('size', this.value)">${opt("binary", sz, t("Binary \u2014 KiB / MiB / GiB"))}${opt("decimal", sz, t("Decimal \u2014 KB / MB / GB"))}</select></div>
        </div>
        <div class="settings-row">
            <div class="sr-label"><span class="sr-key">${t("Speeds")}</span><span class="sr-desc">${t("Bytes per second (MiB/s) or bits per second (Mbps).")}</span></div>
            <div class="sr-field"><select class="sr-input" data-on-change="setUnitPref('speed', this.value)">${opt("bytes", sp, t("Bytes/s \u2014 KiB/s, MiB/s"))}${opt("bits", sp, t("Bits/s \u2014 Mbps, Gbps"))}</select></div>
        </div>
    </div>`;
}

function _interfacesCardHTML(list) {
    const rows = (list && list.length)
        ? list.map((i) => `<div class="settings-row"><div class="sr-label"><span class="sr-key">${esc(i.name)}</span><span class="sr-desc">${i.up ? t("up") : t("down")}</span></div><div class="sr-field"><code class="sr-readonly">${esc(i.ip)}</code></div></div>`).join("")
        : `<div class="settings-row"><div class="sr-desc">${t("No non-loopback interfaces detected.")}</div></div>`;
    return `<div class="settings-section" style="margin-bottom:18px">
        <div class="settings-section-title">${t("Network interfaces")}</div>
        <div class="sr-desc" style="padding:0 0 8px">${t("Detected on this host. To pin an engine to one, set <code>bind_interface</code> to its <b>name</b> (survives VPN IP changes) under [race]/[hoard].")}</div>
        ${rows}
    </div>`;
}

// Throughput in bits/s (network convention, decimal), Option 2: VOLUMES in iB, RATES in Gbps.
function formatGbps(bytesPerSec) {
    const bits = (bytesPerSec || 0) * 8;
    if (bits >= 1e9) return (bits / 1e9).toFixed(2) + " Gbps";
    if (bits >= 1e6) return Math.round(bits / 1e6) + " Mbps";
    if (bits >= 1e3) return Math.round(bits / 1e3) + " Kbps";
    return Math.round(bits) + " bps";
}

function formatCount(n) {
    if (n >= 1e6) return (n / 1e6).toFixed(1) + "M";
    if (n >= 1e3) return (n / 1e3).toFixed(1) + "k";
    return n.toString();
}

// An integer with the thousands separator of the interface language: 930 230
// in French, 930,230 in English. Near a million torrents a bare 930230 has to
// be read digit by digit. The language is read on each call, so switching it
// in the menu applies without a reload.
const _intFormats = {};
function fmtInt(n) {
    const v = Number(n);
    if (n == null || !Number.isFinite(v)) return n == null ? "0" : String(n);
    const lang = (document.documentElement && document.documentElement.lang) || "";
    const f = _intFormats[lang] || (_intFormats[lang] =
        new Intl.NumberFormat(lang || undefined, { maximumFractionDigits: 0 }));
    return f.format(v);
}

function formatUptime(seconds) {
    const d = Math.floor(seconds / 86400);
    const h = Math.floor((seconds % 86400) / 3600);
    const m = Math.floor((seconds % 3600) / 60);
    if (d > 0) return `${d}d ${h}h`;
    if (h > 0) return `${h}h ${m}m`;
    return `${m}m`;
}

let _setupOpen = false;
// Ecran de premier lancement : aucun compte admin n existe encore, l humain
// choisit son mot de passe. Hydranos n en genere plus aucun -> rien a perdre si le
// demarrage echoue en route. POST /api/setup renvoie l API key comme /api/login.
// Il exige le code a usage unique que le demon ecrit dans son journal au boot.
function promptFirstRunSetup(networkStorage) {
    if (_setupOpen) return;
    _setupOpen = true;
    const warn = networkStorage ? `<p class="modal-desc" style="color:var(--accent-orange)">
        Config on network storage detected (${esc(networkStorage)}). Hydranos can handle this,
        but the database cannot use its safest journal mode there: if the share drops
        mid-write it can be corrupted. Keep backups of your data_dir, or move data_dir
        to a local disk (your downloads can stay on the share).</p>` : "";
    const ov = document.createElement("div");
    ov.className = "modal-overlay";
    ov.innerHTML = `<div class="modal-box">
        <h3>${t("Welcome to Hydranos")}</h3>
        <label class="setup-lang-row">${t("Language")}
            <select id="setup-lang">${I18N.languages.map(l =>
                `<option value="${l.code}"${l.code === I18N.current() ? " selected" : ""}>${l.label}</option>`
            ).join("")}</select>
        </label>
        <p class="modal-desc" id="setup-msg">${t("Create your admin account to get started.")}</p>
        ${warn}
        <input type="text" id="setup-user" placeholder="${t("Username")}" autocomplete="username" value="admin" style="width:100%;margin-bottom:8px">
        <input type="password" id="setup-pass" placeholder="${t("Password (min 8 characters)")}" autocomplete="new-password" style="width:100%;margin-bottom:8px">
        <input type="password" id="setup-pass2" placeholder="${t("Confirm password")}" autocomplete="new-password" style="width:100%;margin-bottom:8px">
        <p class="modal-desc">${t("The setup code is printed in the Hydranos log at startup (docker logs hydranos, journalctl -u hydranos, or hydranos.log).")}</p>
        <input type="text" id="setup-code" placeholder="${t("Setup code")}" autocomplete="one-time-code" spellcheck="false" style="width:100%">
        <div class="modal-actions">
            <button class="btn-primary" id="setup-go">${t("Create account")}</button>
        </div>
    </div>`;
    document.body.appendChild(ov);
    // Reloading is the honest way to switch: re-translating an already
    // translated DOM cannot work, the English key is gone by then.
    const langSel = ov.querySelector("#setup-lang");
    if (langSel) langSel.addEventListener("change", () => {
        I18N.setLang(langSel.value).then(() => location.reload());
    });
    const user = ov.querySelector("#setup-user");
    const pass = ov.querySelector("#setup-pass");
    const pass2 = ov.querySelector("#setup-pass2");
    const code = ov.querySelector("#setup-code");
    const msg = ov.querySelector("#setup-msg");
    pass.focus();
    const fail = (t) => { msg.textContent = t; msg.style.color = "var(--accent-red)"; };
    const go = async () => {
        if (pass.value.length < 8) return fail(t("Password too short (min 8 characters)."));
        if (pass.value !== pass2.value) return fail(t("The two passwords do not match."));
        try {
            const res = await fetch("/api/setup", {
                method: "POST",
                headers: { "Content-Type": "application/json" },
                body: JSON.stringify({ username: user.value, password: pass.value, setup_code: code.value }),
            });
            const d = await res.json().catch(() => ({}));
            if (!res.ok) return fail(d.error || t("Setup failed ({status})", { status: res.status }));
            localStorage.setItem("hydra_api_key", d.api_key);
            location.reload();
        } catch (err) {
            fail(t("Network error: {msg}", { msg: err.message }));
        }
    };
    ov.querySelector("#setup-go").addEventListener("click", go);
    [user, pass, pass2, code].forEach(el => el.addEventListener("keydown", e => { if (e.key === "Enter") go(); }));
}

// Sign out. The page holds the API key in localStorage, so signing out means
// forgetting it here: the reload then finds no key, the first call answers
// 401 and the login screen opens. A SID cookie from the qBittorrent login,
// if this browser has one, is ended on the server too. The key itself stays
// valid: it is the instance's, shared by every client (`[daemon] api_key`),
// and a sign-out in one browser must not cut off the *arr stack.
async function logout() {
    try { await fetch("/api/v2/auth/logout", { method: "POST", credentials: "same-origin" }); } catch (_) {}
    try { localStorage.removeItem("hydra_api_key"); } catch (_) {}
    location.replace(location.pathname);
}

let _loginOpen = false;
// Modale de login user/mot de passe. POST /api/login -> renvoie l API key,
// stockee en localStorage (la WebUI l utilise ensuite pour X-Api-Key).
// Une install neuve n a pas encore de compte -> on bascule sur l ecran de setup.
async function promptLogin(reason) {
    if (_loginOpen || _setupOpen) return;
    try {
        const st = await (await fetch("/api/setup")).json();
        if (st && st.needs_setup) return promptFirstRunSetup(st.network_storage);
    } catch (_) { /* pas joignable: on retombe sur le login normal */ }
    if (_loginOpen) return;
    _loginOpen = true;
    const ov = document.createElement("div");
    ov.className = "modal-overlay";
    ov.innerHTML = `<div class="modal-box">
        <h3>${t("Hydranos login")}</h3>
        <p class="modal-desc" id="login-msg">${esc(reason || "Sign in to continue.")}</p>
        <input type="text" id="login-user" placeholder="${t("Username")}" autocomplete="username" value="admin" style="width:100%;margin-bottom:8px">
        <input type="password" id="login-pass" placeholder="${t("Password")}" autocomplete="current-password" style="width:100%">
        <div class="modal-actions">
            <button class="btn-primary" id="login-go">${t("Sign in")}</button>
        </div>
    </div>`;
    document.body.appendChild(ov);
    const user = ov.querySelector("#login-user");
    const pass = ov.querySelector("#login-pass");
    const msg = ov.querySelector("#login-msg");
    pass.focus();
    const go = async () => {
        try {
            const res = await fetch("/api/login", {
                method: "POST",
                headers: { "Content-Type": "application/json" },
                body: JSON.stringify({ username: user.value, password: pass.value }),
            });
            const d = await res.json().catch(() => ({}));
            if (!res.ok) {
                msg.textContent = d.error || t("Login failed ({status})", { status: res.status });
                msg.style.color = "var(--accent-red)";
                return;
            }
            localStorage.setItem("hydra_api_key", d.api_key);
            location.reload();
        } catch (err) {
            msg.textContent = t("Network error: {msg}", { msg: err.message });
            msg.style.color = "var(--accent-red)";
        }
    };
    ov.querySelector("#login-go").addEventListener("click", go);
    [user, pass].forEach(el => el.addEventListener("keydown", e => { if (e.key === "Enter") go(); }));
}

let _apiKeyPromptOpen = false;
// Modale de saisie de la clef API. La WebUI lit sa clef dans localStorage
// ("hydra_api_key") ; sans champ de saisie, un navigateur neuf est bloque.
function promptApiKey(reason) {
    if (_apiKeyPromptOpen) return;
    _apiKeyPromptOpen = true;
    const ov = document.createElement("div");
    ov.className = "modal-overlay";
    ov.innerHTML = `<div class="modal-box">
        <h3>${t("API key")}</h3>
        <p class="modal-desc">${esc(reason || "Enter the daemon API key (config: [daemon] api_key).")}</p>
        <input type="text" id="apikey-input" placeholder="X-Api-Key" value="${esc(API_KEY || "")}" autocomplete="off" spellcheck="false" style="width:100%">
        <div class="modal-actions">
            <button class="btn-primary" id="apikey-save">${t("Save & reload")}</button>
        </div>
    </div>`;
    document.body.appendChild(ov);
    const inp = ov.querySelector("#apikey-input");
    inp.focus();
    inp.select();
    const save = () => {
        const v = inp.value.trim();
        if (!v) return;
        localStorage.setItem("hydra_api_key", v);
        location.reload();
    };
    ov.querySelector("#apikey-save").addEventListener("click", save);
    inp.addEventListener("keydown", e => { if (e.key === "Enter") save(); });
}

// ── qBittorrent import wizard ─────────────────────────────────────────────
// Onboarding: connect to a running qBittorrent WebUI and seed its library into
// Hydranos (hoard). 3 steps: credentials → preview → live progress (SSE).
// Opened two ways, and the exit button is not the same thing in each: from the
// first-run prompt it is "Skip", which also means "stop asking me"; from
// Settings the user went looking for the wizard, so it is a plain "Cancel" that
// must not silently dismiss the onboarding.
let _importOpen = false;
function importWizard(opts) {
    const fromSettings = !!(opts && opts.fromSettings);
    if (_importOpen) return;
    _importOpen = true;
    const ov = document.createElement("div");
    ov.className = "modal-overlay";
    const box = document.createElement("div");
    box.className = "modal-box";
    box.style.maxWidth = "560px";
    ov.appendChild(box);
    document.body.appendChild(ov);
    const close = () => { ov.remove(); _importOpen = false; };

    function stepSource() {
        box.innerHTML = `<h3>${t("Import an existing library")}</h3>
            <p class="modal-desc">Hydranos seeds the data already on your disk, completed torrents skip the hash-check, so nothing is re-downloaded.</p>
            <div style="display:flex;gap:8px;margin:12px 0">
                <button class="btn-primary" id="src-qbit" style="flex:1">qBittorrent</button>
                <button class="btn-primary" id="src-tr" style="flex:1">Transmission</button>
            </div>
            <div class="modal-actions"><button id="src-skip" class="btn-small">${fromSettings ? t("Cancel") : t("Skip")}</button></div>`;
        box.querySelector("#src-skip").onclick = () => {
            if (!fromSettings) localStorage.setItem("hydra_import_dismissed", "1");
            close();
        };
        box.querySelector("#src-qbit").onclick = () => stepCreds();
        box.querySelector("#src-tr").onclick = () => stepTransmission();
    }

    // Transmission cannot hand over a .torrent (its RPC only exposes the path),
    // so the import reads its config folder. Which also means it works when
    // Transmission is already stopped, usually the case during a migration.
    function stepTransmission(prefill) {
        box.innerHTML = `<h3>${t("Import from Transmission")}</h3>
            <p class="modal-desc">${t("Hydranos reads Transmission's <b>config folder</b>, the one holding <code>torrents/</code> and <code>resume/</code>. Transmission does not need to be running.")}</p>
            <input type="text" id="tr-dir" placeholder="/config/transmission or ~/.config/transmission-daemon" style="width:100%;margin-bottom:8px" value="${esc(prefill && prefill.dir || "")}">
            <p class="modal-desc" style="margin:6px 0">${t("Not visible from Hydranos? Upload a zip of that folder instead:")}</p>
            <input type="file" id="tr-zip" accept=".zip" style="width:100%;margin-bottom:8px">
            <label style="display:block;margin-bottom:4px"><input type="checkbox" id="tr-cats" checked> ${t("Create one category per destination folder")}</label>
            <label style="display:block"><input type="checkbox" id="tr-labels" checked> ${t("Import labels as tags")}</label>
            <p class="modal-desc" id="tr-msg" style="min-height:1em"></p>
            <div class="modal-actions">
                <button id="tr-back">${t("Back")}</button>
                <button class="btn-primary" id="tr-preview">${t("Preview")}</button>
            </div>`;
        box.querySelector("#tr-back").onclick = () => stepSource();
        const msg = box.querySelector("#tr-msg");
        box.querySelector("#tr-preview").onclick = async () => {
            let dir = box.querySelector("#tr-dir").value.trim();
            const zip = box.querySelector("#tr-zip").files[0];
            msg.style.color = ""; msg.textContent = zip ? t("Uploading…") : t("Reading…");
            try {
                if (zip) {
                    const fd = new FormData();
                    fd.append("file", zip);
                    const up = await fetch("/api/import/transmission/upload", {
                        method: "POST", headers: { "X-Api-Key": API_KEY }, body: fd,
                    });
                    const ud = await up.json().catch(() => ({}));
                    if (!up.ok) { msg.style.color = "var(--accent-red)"; msg.textContent = ud.error || t("Upload failed"); return; }
                    dir = ud.dir;
                } else if (!dir) {
                    msg.style.color = "var(--accent-red)";
                    msg.textContent = t("Give a folder, or upload a zip of it.");
                    return;
                }
                const req = {
                    dir,
                    categories_from_dirs: box.querySelector("#tr-cats").checked,
                    import_labels: box.querySelector("#tr-labels").checked,
                };
                const res = await fetch("/api/import/transmission/preview", {
                    method: "POST",
                    headers: { "Content-Type": "application/json", "X-Api-Key": API_KEY },
                    body: JSON.stringify(req),
                });
                const d = await res.json().catch(() => ({}));
                if (!res.ok) { msg.style.color = "var(--accent-red)"; msg.textContent = d.error || t("Preview failed ({status})", { status: res.status }); return; }
                stepTransmissionReview(req, d);
            } catch (e) { msg.style.color = "var(--accent-red)"; msg.textContent = t("Error: {msg}", { msg: e.message }); }
        };
    }

    function stepTransmissionReview(req, d) {
        const prefixes = d.path_prefixes || [];
        const rows = prefixes.map(p => `<div style="display:flex;gap:6px;align-items:center;margin-bottom:4px">
            <code style="flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap" title="${esc(p)}">${esc(p)}</code>
            <span>→</span>
            <input type="text" class="tr-map" data-from="${esc(p)}" value="${esc(p)}" style="flex:1">
        </div>`).join("");
        const probs = (d.problems || []).length;
        box.innerHTML = `<h3>${t("Import preview")}</h3>
            <p class="modal-desc">${t("<b>{total}</b> torrents · <b>{complete}</b> complete (seed-mode) · <b>{partial}</b> partial · <b>{stopped}</b> stopped in Transmission · carried upload <b>{carried}</b>", { total: d.total, complete: d.completed, partial: d.incomplete, stopped: d.stopped, carried: formatBytes(d.carried_uploaded_bytes) })}</p>
            <p class="modal-desc">${t("Categories to create: {list}, all as <b>hoard</b>.", { list: (d.categories || []).map(c => esc(c.name)).join(", ") || "-" })}</p>
            ${probs ? `<p class="modal-desc" style="color:var(--accent-red)">${t("{n} file(s) unreadable, they will be skipped.", { n: probs })}</p>` : ""}
            ${d.without_resume ? `<p class="modal-desc">${t("{n} torrent(s) have no resume file: no save path, they will be skipped.", { n: d.without_resume })}</p>` : ""}
            ${d.likely_isolated ? `<p class="modal-desc" style="color:var(--accent-yellow)">${t("{n} torrents share their data path with an earlier one of another size (a repack under the same name): each is added stopped in a folder of its own, not trusted, and would download its data there.", { n: d.likely_isolated })}</p>` : ""}
            <p class="modal-desc" style="margin-bottom:4px">${t("Path mapping (Transmission path → what Hydranos sees):")}</p>
            <div style="max-height:150px;overflow:auto;margin-bottom:8px;border:1px solid var(--border);border-radius:4px;padding:6px">${rows || `<i>${t("no paths detected")}</i>`}</div>
            <label style="display:block;margin-bottom:6px"><input type="checkbox" id="tr-stopped" checked> ${t("Import everything stopped, no announce until you start them")}</label>
            <p class="modal-desc" id="tr-msg2" style="min-height:1em"></p>
            <div class="modal-actions">
                <button id="tr-back2">${t("Back")}</button>
                <button class="btn-primary" id="tr-go">${t("Import {n} torrents", { n: d.total })}</button>
            </div>`;
        box.querySelector("#tr-back2").onclick = () => stepTransmission({ dir: req.dir });
        box.querySelector("#tr-go").onclick = async () => {
            const path_map = {};
            box.querySelectorAll(".tr-map").forEach(inp => {
                const f = inp.dataset.from, t = inp.value.trim();
                if (t && t !== f) path_map[f] = t;
            });
            const msg = box.querySelector("#tr-msg2");
            msg.style.color = ""; msg.textContent = t("Starting…");
            try {
                const res = await fetch("/api/import/transmission/start", {
                    method: "POST",
                    headers: { "Content-Type": "application/json", "X-Api-Key": API_KEY },
                    body: JSON.stringify(Object.assign({}, req, {
                        path_map,
                        start_stopped: box.querySelector("#tr-stopped").checked,
                    })),
                });
                const d2 = await res.json().catch(() => ({}));
                if (!res.ok) { msg.style.color = "var(--accent-red)"; msg.textContent = d2.error || t("Start failed ({status})", { status: res.status }); return; }
                stepProgress();
            } catch (e) { msg.style.color = "var(--accent-red)"; msg.textContent = t("Network error: {msg}", { msg: e.message }); }
        };
    }

    function stepCreds(prefill) {
        box.innerHTML = `<h3>${t("Import from qBittorrent")}</h3>
            <p class="modal-desc">${t("Point Hydranos at your qBittorrent WebUI. Hydranos seeds the data already on disk (completed torrents skip the hash-check), so nothing is re-downloaded.")}</p>
            <input type="text" id="qb-url" placeholder="http://qbittorrent:8080" style="width:100%;margin-bottom:8px" value="${esc(prefill && prefill.url || "")}">
            <input type="text" id="qb-user" placeholder="${t("Username")}" autocomplete="off" style="width:100%;margin-bottom:8px" value="${esc(prefill && prefill.user || "admin")}">
            <input type="password" id="qb-pass" placeholder="${t("Password")}" autocomplete="off" style="width:100%;margin-bottom:8px" value="${esc(prefill && prefill.pass || "")}">
            <label style="display:block" title="${t("For a WebUI on https:// with a self-signed certificate. Hydranos then accepts the certificate without checking it, for this import only.")}"><input type="checkbox" id="qb-insecure"${prefill && prefill.insecure ? " checked" : ""}> ${t("Trust this qBittorrent's certificate (self-signed HTTPS)")}</label>
            <p class="modal-desc" id="qb-msg" style="min-height:1em"></p>
            <div class="modal-actions">
                <button id="qb-skip" class="btn-small">${t("Back")}</button>
                <button class="btn-primary" id="qb-preview">${t("Preview")}</button>
            </div>`;
        box.querySelector("#qb-skip").onclick = () => stepSource();
        const msg = box.querySelector("#qb-msg");
        box.querySelector("#qb-preview").onclick = async () => {
            const creds = {
                url: box.querySelector("#qb-url").value.trim(),
                username: box.querySelector("#qb-user").value,
                password: box.querySelector("#qb-pass").value,
                insecure: box.querySelector("#qb-insecure").checked,
            };
            if (!creds.url) { msg.textContent = t("Enter the qBittorrent URL."); return; }
            msg.style.color = ""; msg.textContent = t("Connecting…");
            try {
                const res = await fetch("/api/import/qbit/preview", {
                    method: "POST",
                    headers: { "Content-Type": "application/json", "X-Api-Key": API_KEY },
                    body: JSON.stringify(creds),
                });
                const d = await res.json().catch(() => ({}));
                if (!res.ok) { msg.style.color = "var(--accent-red)"; msg.textContent = d.error || t("Preview failed ({status})", { status: res.status }); return; }
                stepReview(creds, d);
            } catch (e) { msg.style.color = "var(--accent-red)"; msg.textContent = t("Network error: {msg}", { msg: e.message }); }
        };
        box.querySelector("#qb-pass").addEventListener("keydown", e => { if (e.key === "Enter") box.querySelector("#qb-preview").click(); });
    }

    // What the data sample found, worded for the line under the mapping.
    function sampleLine(d) {
        if (!d.data_checked) return { text: "", bad: false };
        if (d.data_found === 0 && !d.data_elsewhere && !d.data_incomplete) return {
            text: t("No data found for any of the {checked} torrents sampled. Nothing is reachable at these paths, so every torrent would restart from zero. Fix the mapping above.", { checked: d.data_checked }),
            bad: true,
        };
        return {
            text: t("Data found for {found} of {checked} torrents sampled.", { found: d.data_found, checked: d.data_checked })
                + (d.data_elsewhere ? " " + t("{n} more have their data in a layout Hydranos does not reproduce (a renamed file, or files without their torrent's folder): those are added stopped, with a note saying where their data is.", { n: d.data_elsewhere }) : "")
                + (d.data_incomplete ? " " + t("{n} more are downloads qBittorrent had not finished, in its incomplete folder or as .!qB files: those are added stopped, with a note saying how to move them or download them again.", { n: d.data_incomplete }) : ""),
            bad: false,
        };
    }

    function stepReview(creds, d) {
        const sample = sampleLine(d);
        const prefixes = d.path_prefixes || [];
        // What each torrent's own settings do: carried, and left behind.
        const carried = [];
        if (d.limits_carried) carried.push(t("share or speed limits on {n} torrents", { n: d.limits_carried }));
        if (d.caps_carried) carried.push(t("speed caps on {n} torrents", { n: d.caps_carried }));
        if (d.order_carried) carried.push(t("sequential or first/last piece download on {n} torrents", { n: d.order_carried }));
        const leftLabels = {
            force_start: n => t("force start ({n})", { n }),
            super_seeding: n => t("super seeding ({n})", { n }),
            auto_tmm: n => t("automatic torrent management ({n})", { n }),
            queue_position: n => t("queue position ({n})", { n }),
        };
        const left = (d.not_carried || []).map(x => leftLabels[x.what] ? leftLabels[x.what](x.count) : "");
        const settingsNote = (carried.length ? `<p class="modal-desc">${t("Carried over: {list}.", { list: carried.join(", ") })}</p>` : "")
            + (left.length ? `<p class="modal-desc" style="color:var(--accent-yellow)">${t("Not carried over: {list}.", { list: left.filter(Boolean).join(", ") })}</p>` : "");
        const rows = prefixes.map(p => `<div style="display:flex;gap:6px;align-items:center;margin-bottom:4px">
            <code style="flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap" title="${esc(p)}">${esc(p)}</code>
            <span>→</span>
            <input type="text" class="qb-map" data-from="${esc(p)}" value="${esc(p)}" style="flex:1">
            <span class="qb-map-st" style="flex:0 0 1.4em;text-align:center;font-weight:700"></span>
        </div>`).join("");
        box.innerHTML = `<h3>${t("Import preview")}</h3>
            <p class="modal-desc">${t("<b>{total}</b> torrents · <b>{complete}</b> complete (seed-mode) · <b>{partial}</b> partial (verify + resume) · carried upload <b>{carried}</b>", { total: d.total, complete: d.completed, partial: d.incomplete, carried: formatBytes(d.carried_uploaded_bytes) })}</p>
            <p class="modal-desc">${t("Categories: {list}, all imported as <b>hoard</b>.", { list: (d.categories || []).map(c => esc(c.name)).join(", ") || "-" })}</p>
            ${settingsNote}
            <p class="modal-desc" style="margin-bottom:4px">${t("Path mapping (qBit path → what Hydranos sees). Fix these if Hydranos mounts the data elsewhere:")}</p>
            <div style="max-height:160px;overflow:auto;margin-bottom:8px;border:1px solid var(--border);border-radius:4px;padding:6px">${rows || `<i>${t("no paths detected")}</i>`}</div>
            <div style="display:flex;gap:8px;align-items:center;margin-bottom:8px">
                <p class="modal-desc" id="qb-data" style="margin:0;flex:1${sample.bad ? ";color:var(--accent-red);font-weight:600" : ""}">${sample.text}</p>
                <button id="qb-check" style="flex:0 0 auto;width:auto">${t("Re-check paths")}</button>
            </div>
            ${d.likely_isolated ? `<p class="modal-desc" style="color:var(--accent-yellow)">${t("{n} torrents share their data path with an earlier one of another size (a repack under the same name): each is added stopped in a folder of its own, not trusted, and would download its data there.", { n: d.likely_isolated })}</p>` : ""}
            <label style="display:block;margin-bottom:6px"><input type="checkbox" id="qb-stopped" checked> ${t("Import everything stopped, no announce until you start them")}</label>
            <p class="modal-desc" id="qb-msg2" style="min-height:1em"></p>
            <div class="modal-actions">
                <button id="qb-back">${t("Back")}</button>
                <button class="btn-primary" id="qb-go">${t("Import {n} torrents", { n: d.total })}</button>
            </div>`;
        // The mapping as the start sends it: only the rows the user changed.
        const pathMap = () => {
            const path_map = {};
            box.querySelectorAll(".qb-map").forEach(inp => {
                const f = inp.dataset.from, t = inp.value.trim();
                if (t && t !== f) path_map[f] = t;
            });
            return path_map;
        };
        box.querySelector("#qb-check").onclick = async () => {
            // Two answers: each mapped folder gets its tick at once, then the
            // data sample runs again through the mapping, as the import will
            // read it. A folder that exists can still hold none of the data.
            const inputs = Array.from(box.querySelectorAll(".qb-map"));
            const info = box.querySelector("#qb-data");
            info.style.color = ""; info.style.fontWeight = "";
            info.textContent = t("Checking…");
            try {
                const res = await fetch("/api/import/check-paths", {
                    method: "POST",
                    headers: { "Content-Type": "application/json", "X-Api-Key": API_KEY },
                    body: JSON.stringify({ paths: inputs.map(i => i.value.trim()) }),
                });
                const r = await res.json().catch(() => ({}));
                const results = r.results || [];
                let good = 0;
                inputs.forEach((inp, i) => {
                    const st = inp.parentElement.querySelector(".qb-map-st");
                    const found = !!(results[i] && results[i].exists);
                    if (found) good++;
                    st.textContent = found ? "\u2713" : "\u2717";
                    st.style.color = found ? "var(--accent-green)" : "var(--accent-red)";
                });
                const bad = inputs.length - good;
                if (bad === 0) {
                    info.style.color = "var(--accent-green)";
                    info.textContent = t("All {n} mapped folders are reachable by Hydranos.", { n: good });
                } else {
                    info.style.color = "var(--accent-red)"; info.style.fontWeight = "600";
                    info.textContent = t("{bad} of {n} mapped folders are not reachable by Hydranos. Those torrents would restart from zero.", { bad: bad, n: inputs.length });
                }
                // Lists the library again, so it can take a while: the folder
                // line above stands until the sample answers, and stays if it
                // cannot.
                const pres = await fetch("/api/import/qbit/preview", {
                    method: "POST",
                    headers: { "Content-Type": "application/json", "X-Api-Key": API_KEY },
                    body: JSON.stringify(Object.assign({}, creds, { path_map: pathMap() })),
                });
                const pd = await pres.json().catch(() => ({}));
                if (pres.ok && pd.data_checked) {
                    const s = sampleLine(pd);
                    info.style.color = s.bad ? "var(--accent-red)" : "";
                    info.style.fontWeight = s.bad ? "600" : "";
                    info.textContent = s.text;
                }
            } catch (e) {
                info.style.color = "var(--accent-red)";
                info.textContent = t("Network error: {msg}", { msg: e.message });
            }
        };
        // The password comes back too: it only ever lived in this page, and
        // retyping it to fix one path mapping was the whole cost of "Back".
        box.querySelector("#qb-back").onclick = () => stepCreds({ url: creds.url, user: creds.username, pass: creds.password, insecure: creds.insecure });
        box.querySelector("#qb-go").onclick = async () => {
            const path_map = pathMap();
            const msg = box.querySelector("#qb-msg2");
            msg.style.color = ""; msg.textContent = t("Starting…");
            try {
                const res = await fetch("/api/import/qbit/start", {
                    method: "POST",
                    headers: { "Content-Type": "application/json", "X-Api-Key": API_KEY },
                    body: JSON.stringify(Object.assign({}, creds, {
                        path_map,
                        start_stopped: box.querySelector("#qb-stopped").checked,
                    })),
                });
                const d2 = await res.json().catch(() => ({}));
                if (!res.ok) { msg.style.color = "var(--accent-red)"; msg.textContent = d2.error || t("Start failed ({status})", { status: res.status }); return; }
                stepProgress();
            } catch (e) { msg.style.color = "var(--accent-red)"; msg.textContent = t("Network error: {msg}", { msg: e.message }); }
        };
    }

    async function stepProgress() {
        box.innerHTML = `<h3 id="qb-title">${t("Importing…")}</h3>
            <p class="modal-desc" id="qb-phase">${t("Connecting…")}</p>
            <div style="background:var(--border);border-radius:4px;height:10px;overflow:hidden;margin:8px 0">
                <div id="qb-bar" style="height:100%;width:0;background:var(--accent-hoard);transition:width .2s"></div>
            </div>
            <p class="modal-desc" id="qb-stats"></p>
            <p class="modal-desc" id="qb-cur" style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap;opacity:.7"></p>
            <p class="modal-desc" id="qb-note"></p>
            <p class="modal-desc" id="qb-pause" style="display:none;color:var(--accent-red)"></p>
            <div id="qb-isolated" style="display:none;max-height:160px;overflow:auto;margin-bottom:8px;border:1px solid var(--border);border-radius:4px;padding:6px;font-size:12px"></div>
            <div id="qb-fails" style="display:none;max-height:160px;overflow:auto;margin-bottom:8px;border:1px solid var(--border);border-radius:4px;padding:6px;font-size:12px"></div>
            <div id="qb-retry-map" style="display:none"></div>
            <p class="modal-desc" id="qb-retry-msg" style="min-height:1em"></p>
            <div class="modal-actions">
                <button id="qb-retry" style="display:none">${t("Retry failed")}</button>
                <button class="btn-primary" id="qb-done" style="display:none">${t("Close &amp; reload")}</button>
            </div>`;
        await ensureSession(true);
        const es = new EventSource("/api/import/qbit/events");
        const title = box.querySelector("#qb-title"),
            phase = box.querySelector("#qb-phase"), bar = box.querySelector("#qb-bar"),
            stats = box.querySelector("#qb-stats"), cur = box.querySelector("#qb-cur"),
            doneBtn = box.querySelector("#qb-done"), note = box.querySelector("#qb-note"),
            fails = box.querySelector("#qb-fails"), isolatedBox = box.querySelector("#qb-isolated"), retryBtn = box.querySelector("#qb-retry"),
            retryMsg = box.querySelector("#qb-retry-msg"), pauseMsg = box.querySelector("#qb-pause"),
            retryMap = box.querySelector("#qb-retry-map");
        const labels = { connect: t("Connecting…"), categories: t("Creating categories…"), torrents: t("Importing torrents…"), done: t("Done"), paused: t("Paused"), error: t("Error") };
        es.onmessage = (ev) => {
            let d; try { d = JSON.parse(ev.data); } catch (e) { return; }
            phase.style.color = ""; phase.textContent = labels[d.phase] || d.phase;
            if (d.total > 0) bar.style.width = Math.round(100 * d.done / d.total) + "%";
            // What the data was (complete and found, or to check), then whether
            // it announces. 4.3 said "7821 seeding" over torrents that had all
            // been added stopped, as the wizard's default asks.
            stats.textContent = t("{done}/{total} · {complete} complete, data found · {check} to check or download · {failed} failed", {
                done: d.done, total: d.total, complete: d.seeded, check: d.downloading, failed: d.failed })
                + (d.isolated ? " · " + t("{n} isolated", { n: d.isolated }) : "")
                + (d.skipped ? " · " + t("{n} skipped", { n: d.skipped }) : "")
                + (d.stopped ? " · " + t("{n} added stopped", { n: d.stopped }) : "");
            cur.textContent = d.current ? t("last: {name}", { name: d.current }) : "";
            if (d.phase === "error") { phase.style.color = "var(--accent-red)"; phase.textContent = t("Error: {msg}", { msg: d.error || t("unknown") }); }
            if (d.finished) {
                es.close();
                // The heading has to stop saying "Importing…" too, or it sits
                // there contradicting the line right under it.
                if (d.phase === "error") {
                    title.textContent = t("Import failed");
                } else {
                    bar.style.width = "100%";
                    title.textContent = t("Import complete");
                    phase.textContent = labels.done; // not the title again
                }
                if (d.phase === "paused") {
                    // qBittorrent stopped answering: say why the job ended early,
                    // which torrent it was at, and that nothing is lost.
                    title.textContent = t("Import paused");
                    phase.textContent = labels.paused;
                    bar.style.width = "100%";
                    pauseMsg.style.display = "";
                    pauseMsg.textContent = d.error || t("unknown");
                }
                if (d.stalled_at) {
                    pauseMsg.style.display = "";
                    // The server's pause message has no final stop: end its
                    // sentence before the next one starts.
                    const prev = pauseMsg.textContent;
                    pauseMsg.textContent += (prev ? (/[.!?]$/.test(prev) ? " " : ". ") : "")
                        + (d.last_ok
                            ? t("Likely trigger: \"{last}\", the last torrent qBittorrent exported, or \"{name}\", the first it left unanswered. Look at both in qBittorrent.", { last: d.last_ok, name: d.stalled_at })
                            : t("Likely trigger: qBittorrent first stopped answering at \"{name}\", after exporting others. Look at that torrent in qBittorrent.", { name: d.stalled_at }));
                }
                if (d.stopped) {
                    note.textContent = t("{n} torrents were added stopped, as chosen: nothing announces until you start them from the list.", { n: d.stopped });
                }
                // Cross-seeds whose files at that path had other bytes: in a
                // folder of their own, stopped, their data not trusted.
                const iso = d.isolations || [];
                if (iso.length) {
                    isolatedBox.style.display = "";
                    isolatedBox.innerHTML = `<div>${t("{n} torrents share their path with another torrent whose files there have other bytes. They were added stopped, each in a folder of its own; starting one downloads what is not already there:", { n: d.isolated })}</div>`
                        + iso.map(i => `<div><b>${esc(i.name)}</b>: <code>${esc(i.save_path)}</code></div>`).join("")
                        + (d.isolated > iso.length ? `<div><i>${t("…and {n} more, in the log.", { n: d.isolated - iso.length })}</i></div>` : "");
                }
                const list = d.failures || [];
                if (list.length) {
                    fails.style.display = "";
                    fails.innerHTML = list.map(f => `<div><b>${esc(f.name)}</b>: ${esc(f.error)}</div>`).join("")
                        + (d.failed > list.length ? `<div><i>${t("…and {n} more, in the log.", { n: d.failed - list.length })}</i></div>` : "");
                }
                if (d.retryable) {
                    retryBtn.style.display = "";
                    retryBtn.textContent = d.not_attempted
                        ? t("Retry the {n} failed or not attempted", { n: d.failed + d.not_attempted })
                        : t("Retry the {n} failed", { n: d.failed });
                    // The failed job's mapping, editable: a wrong path is the
                    // usual reason to retry, and the retry takes the new one.
                    const maps = d.retry_paths || [];
                    if (maps.length) {
                        retryMap.style.display = "";
                        retryMap.innerHTML = `<p class="modal-desc" style="margin-bottom:4px">${t("Path mapping for the retry (source path → what Hydranos sees):")}</p>
                            <div style="max-height:160px;overflow:auto;margin-bottom:8px;border:1px solid var(--border);border-radius:4px;padding:6px">${maps.map(m => `<div style="display:flex;gap:6px;align-items:center;margin-bottom:4px">
                                <code style="flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap" title="${esc(m.from)}">${esc(m.from)}</code>
                                <span>→</span>
                                <input type="text" class="qb-rmap" data-from="${esc(m.from)}" value="${esc(m.to)}" style="flex:1">
                            </div>`).join("")}</div>`;
                    }
                    retryBtn.onclick = async () => {
                        retryMsg.style.color = ""; retryMsg.textContent = t("Starting…");
                        const path_map = {};
                        retryMap.querySelectorAll(".qb-rmap").forEach(inp => {
                            const f = inp.dataset.from, to = inp.value.trim();
                            if (to && to !== f) path_map[f] = to;
                        });
                        try {
                            const res = await fetch("/api/import/retry", {
                                method: "POST",
                                headers: { "Content-Type": "application/json", "X-Api-Key": API_KEY },
                                // No rows: nothing to remap, keep the failed job's mapping.
                                body: maps.length ? JSON.stringify({ path_map }) : "",
                            });
                            const r = await res.json().catch(() => ({}));
                            if (!res.ok) { retryMsg.style.color = "var(--accent-red)"; retryMsg.textContent = r.error || t("Start failed ({status})", { status: res.status }); return; }
                            stepProgress();
                        } catch (e) { retryMsg.style.color = "var(--accent-red)"; retryMsg.textContent = t("Network error: {msg}", { msg: e.message }); }
                    };
                }
                doneBtn.style.display = "";
                doneBtn.onclick = () => location.reload();
            }
        };
        es.onerror = () => { /* EventSource auto-retries; a finished job's stream 404s and stops */ };
    }

    stepSource();
}
window.importFromQbit = () => importWizard({ fromSettings: true });

// Offer the import once on a fresh instance: no recorded provenance yet, and
// no import job in this daemon's life. Provenance is only written when a job
// ends having added something, so on its own it let the wizard pop up again
// over a reload during an import, or after one where every torrent failed.
function shouldOfferImport(prov, job, dismissed) {
    if (dismissed || !prov || prov.present) return false;
    // A status we could not read says nothing: offering then is the old behaviour.
    return !(job && (job.running || job.job_id));
}

function maybeOfferImport() {
    if (!API_KEY) return;
    const headers = { "X-Api-Key": API_KEY };
    const job = fetch("/api/import/qbit/status", { headers })
        .then(r => r.ok ? r.json() : null)
        .catch(() => null);
    fetch("/api/provenance", { headers })
        .then(r => r.json())
        .then(async p => {
            _provenance = p;
            if (shouldOfferImport(p, await job, localStorage.getItem("hydra_import_dismissed"))) importWizard();
        })
        .catch(() => { });
}

async function api(endpoint, options = {}) {
    const headers = { "X-Api-Key": API_KEY, ...options.headers };
    const res = await fetch(endpoint, { ...options, headers });
    if (res.status === 401) {
        promptLogin(t("Session invalid, please sign in again."));
        throw new Error("API error: 401");
    }
    if (!res.ok) {
        // Surface what the daemon actually said. It writes careful messages --
        // "port 16372 is already taken by engine hoard", "no interface named
        // wg9 is up" -- and throwing only the status code discarded every one
        // of them, leaving the operator with "API error: 409" and no idea
        // which engine or which port.
        let detail = "";
        try {
            const body = await res.text();
            if (body) {
                try {
                    const j = JSON.parse(body);
                    detail = j && typeof j.error === "string" ? j.error : "";
                } catch (_) {
                    // Not JSON: a proxy error page, say. Keep it short.
                    detail = body.slice(0, 200);
                }
            }
        } catch (_) { /* a body we cannot read must not hide the status */ }
        throw new Error(detail ? `${detail} (${res.status})` : `API error: ${res.status}`);
    }
    return res.json();
}

// ─── Tabs ───────────────────────────────────────────────

// Edits typed but never saved are lost the moment the page is swapped out, with
// nothing to show they existed. Everything below exists to ask first.
let _netOrig = null;

function _settingsDirtyCount() {
    return _pendingEdits().count;
}

// True when the network form differs from what was loaded only by the race
// and/or hoard listen port, in the same mode.
function _netOnlyPortsChanged(cur) {
    try {
        const orig = JSON.parse(_netOrig);
        if (!orig || orig.mode !== _netState.mode) return false;
        const strip = (f) => {
            const c = Object.assign({}, f);
            delete c.race_listen_port;
            delete c.hoard_listen_port;
            return _stableJson(c);
        };
        return strip(orig.fields || {}) === strip(cur);
    } catch (e) { return false; }
}

// Counts the edits and says whether applying them needs a restart, so the
// dialog can offer the action that actually finishes the job.
function _pendingEdits() {
    let count = 0, needsRestart = false;
    for (const [id, orig] of Object.entries(_settingsOrig || {})) {
        try {
            if (_readSettingField(id, orig) === orig.value) continue;
            count++;
            if (_settingTier(orig.section, orig.key) !== "hot") needsRestart = true;
        } catch (e) {}
    }
    if (_netModeDirty()) {
        count++;
        // The network mode rewrites the engines' listen and proxy keys,
        // which only take effect on restart. A listen port alone is the
        // exception: the daemon moves it on the running listener.
        if (!_netOnlyPortsChanged(_netSnapshot().fields)) needsRestart = true;
    }
    const eg = _egressDirty();
    if (eg) {
        count++;
        // The daemon's route applies at once; only which engines the kill
        // switch blocks waits for a restart.
        if (eg.needsRestart) needsRestart = true;
    }
    return { count: count, needsRestart: needsRestart };
}

// The network form as a save would send it: what the chosen mode owns, the
// other modes' keys blank. Comparing the raw form instead made the page look
// edited right after a save -- the save keeps only the owned keys, the form
// reads a hidden gluetun engine back as "hoard" -- so the leave prompt fired
// on a page that had nothing left to save.
function _netSnapshot() {
    const cur = netModeCollect();
    if (!cur || !_netState) return null;
    return { mode: _netState.mode, fields: _netOwnedFields(_netState.mode, cur) };
}

function _netModeDirty() {
    if (!_netState || !_netOrig) return false;
    const snap = _netSnapshot();
    return !!snap && _stableJson(snap) !== _netOrig;
}

// Whether the daemon-traffic block differs from what was loaded, and whether
// saving it needs a restart (the kill switch or an engine's "direct" box).
// It has its own endpoint, and was left out of this check: an edit there was
// lost on leaving with no prompt, and "Save and restart" never sent it.
function _egressDirty() {
    if (!_egress || !_egressOrig) return null;
    const cur = netEgressCollect();
    if (!cur || _stableJson(cur) === _egressOrig) return null;
    let needsRestart = false;
    try {
        const orig = JSON.parse(_egressOrig);
        needsRestart = _stableJson(orig.kill_switch) !== _stableJson(cur.kill_switch) ||
            _stableJson(orig.allow_direct) !== _stableJson(cur.allow_direct);
    } catch (e) { needsRestart = true; }
    return { needsRestart: needsRestart };
}

// Saves whatever the Network tab holds unsaved. False when a save failed: its
// error is on the page and leaving would hide it.
async function _saveNetworkEdits() {
    if (_netModeDirty() && !await netModeSave({ withEgress: false })) return false;
    if (_egressDirty() && !await netEgressSave()) return false;
    return true;
}

// Three ways out, all explicit: save and go, drop them and go, or stay. No
// default action, since two of the three lose work.
function _confirmLeaveSettings(count, onLeave) {
    const pending = _pendingEdits();
    const ov = document.createElement("div");
    ov.className = "modal-overlay";
    ov.innerHTML = `<div class="modal-box">
        <h3>${t("Unsaved settings")}</h3>
        <p class="modal-desc">${esc(t("{n} setting(s) changed and not saved. Leaving this page discards them.", { n: count }))}</p>
        <div class="modal-actions">
            <button class="btn-small" id="leave-stay">${t("Stay here")}</button>
            <button class="btn-small btn-danger" id="leave-discard">${t("Discard and leave")}</button>
            <button class="btn-primary" id="leave-save">${pending.needsRestart ? t("Save and restart") : t("Save and leave")}</button>
        </div>
    </div>`;
    document.body.appendChild(ov);
    const close = () => ov.remove();
    ov.querySelector("#leave-stay").onclick = close;
    ov.querySelector("#leave-discard").onclick = () => { close(); onLeave(); };
    ov.querySelector("#leave-save").onclick = async () => {
        close();
        // The Network tab saves through its own endpoints: saveSettings only
        // writes the generic fields, so a network edit was restarted away.
        if (!await _saveNetworkEdits()) return;
        try { await saveSettings(); } catch (e) { return; }
        if (pending.needsRestart) {
            // Restarting reloads the page, so there is nothing to leave to: the
            // alternative was dropping the user elsewhere with a restart still
            // owed and the notice about it on the page they just left.
            await restartDaemon(true);
            return;
        }
        onLeave();
    };
}

function activateTab(name) {
    // Only when actually leaving the settings page, and only with real edits.
    const current = document.querySelector(".tab.active");
    if (current && current.dataset.tab === "config" && name !== "config") {
        const dirty = _settingsDirtyCount();
        if (dirty > 0) {
            _confirmLeaveSettings(dirty, () => _activateTabNow(name));
            return;
        }
    }
    _activateTabNow(name);
}

function _activateTabNow(name) {
    hideAccountApiKey();
    const tab = document.querySelector(`.tab[data-tab="${name}"]`);
    const content = document.getElementById("tab-" + name);
    if (!tab || !content) return;
    // It hangs off <body>, not off the tab, so hiding the tab does not hide it.
    _closeFsDropdown();
    document.querySelectorAll(".tab").forEach(t => t.classList.remove("active"));
    document.querySelectorAll(".tab-content").forEach(c => c.classList.remove("active"));
    tab.classList.add("active");
    content.classList.add("active");
    _syncHoardDetailChrome();
    window.location.hash = name;
    if (name !== "logs") stopLogsTail();
    // The hoard table skips its render while off screen, so pay the deferred
    // one now rather than leaving a stale table until the next snapshot.
    if (name === "hoard" && _hoardRenderDirty) _scheduleHoardRender();
    // Every loader of a tab belongs HERE, not in a click handler: a reload
    // restores the tab from the URL without a click, and the watched folders
    // came up empty -- one Save away from erasing them all.
    if (name === "config") { updateSettings(); renderPersonalisation(); loadIpFilter(); loadWatch(); }
    else if (name === "add") { refreshCategoryOptions(); refreshAddEngines(); updateMagnets(); }
    else if (name === "changelog") loadChangelog();
    else if (name === "nodes") { updateNodes(); }
    else if (name === "workflows") { updateWorkflows(); }
    else if (name === "rss") { updateRss(); }
    else if (name === "trackers") { updateTrackers(); loadTrackerStats(); }
    else if (name === "logs") loadLogs();
    else if (name === "jobs") startJobsPolling();
    if (name !== "jobs") stopJobsPolling();
}

document.querySelectorAll(".tab").forEach(tab => {
    tab.addEventListener("click", () => {
        if (tab.dataset.tab === "trackers") _trackerAlert = "";
        activateTab(tab.dataset.tab);
    });
});

// Restore tab from URL hash on load. Deferred to DOMContentLoaded so module-level
// state declared later in this file (e.g. _logsInit) is already initialized when a
// tab loader runs. A parse-time activateTab("logs") otherwise hits a TDZ
// ReferenceError ("Cannot access '_logsInit' before initialization"), the fetch
// never fires, and the Logs tab stays stuck on "Loading..." after a refresh.
window.addEventListener("DOMContentLoaded", () => {
    // Before the hash is honoured: a bookmark pointing at a hidden tab has to
    // land somewhere visible, and applyHiddenTabs is what decides that.
    applyHiddenTabs();
    const _hashTab = landingPage(window.location.hash);
    activateTab(_hashTab);
    // Start the list request HERE, in parallel with the startup overlay, rather
    // than after it fades. The overlay, its 750 ms fade-out and the first poll
    // all happen before anything used to ask for rows, so the table sat empty
    // for a second or two of otherwise idle waiting.
    if (_hashTab === "hoard") { try { fetchHoardPage(true); } catch (_) {} }
    window.addEventListener("load", async () => {
        if (_hashTab === "race") await updateRaceTorrents();
        else if (_hashTab === "hoard") await updateHoardStats();
        else if (_hashTab === "categories") await updateCategories(true);
        else if (_hashTab === "nodes") { await updateNodes(); }
        else if (_hashTab === "trackers") { await updateTrackers(); loadTrackerStats(); }
        else if (_hashTab === "benchmark") await updateBenchmark(true);
        else if (_hashTab === "jobs") startJobsPolling();
    });
});

// Bandeau "data_dir sur stockage reseau". Le warning existe aussi au demarrage
// dans les logs, mais un log defile et personne ne le relit : la consequence
// (base corrompue par une coupure du partage) merite d etre visible la ou l
// utilisateur regarde. Masquable, et la version masquee est retenue par kind :
// changer de type de montage le reaffiche.
// Set once the daemon says it is waiting to be repaired. The startup poller
// reads it: there is no state to restore and never will be until the database
// is converted, so the boot overlay must stop pretending otherwise.
let STORE_REPAIR_MODE = false;

// Blocking screen for a daemon that cannot open its database.
//
// This is not a warning the user can dismiss: until the database is converted
// there is nothing running behind the interface. The one action offered copies
// each file aside before touching it, because the alternative to a recoverable
// problem should never be an unrecoverable one.
async function showStoreRepairModal() {
    let st = {};
    try { st = (await (await fetch("/api/store/repair")).json()) || {}; } catch (_) {}
    const targets = st.targets || [];
    const hot = targets.filter(x => x.hot_wal);

    STORE_REPAIR_MODE = true;
    // The boot overlay polls for a startup that is never coming, and covers the
    // whole viewport while it does. Take it out before saying anything.
    const boot = document.getElementById("startup-overlay");
    if (boot) boot.remove();

    const ov = document.createElement("div");
    ov.className = "modal-overlay";
    ov.innerHTML = `<div class="modal-box">
        <h3>${t("Hydranos cannot open its database")}</h3>
        <p class="modal-desc">${t("Your data_dir now points at {kind} storage. The database was created on a local disk, so it uses a write-ahead log, and a network share cannot host one.", { kind: esc(st.filesystem || "network") })}</p>
        <p class="modal-desc">${t("Nothing has been lost. Hydranos has deliberately not started its engines: carrying on without the database is what would destroy your lifetime upload counters.")}</p>
        <p class="modal-desc">${t("Affected: {list}", { list: esc(targets.map(x => x.name).join(", ") || "-") })}</p>
        ${hot.length ? `<p class="modal-desc" style="color:var(--accent-orange)">${t("{list} still holds changes that were never written back. Start Hydranos once on the machine it came from, stop it cleanly, then move it here.", { list: esc(hot.map(x => x.name).join(", ")) })}</p>` : ""}
        <p class="modal-desc">${t("Hydranos can convert the database to the journal a share can host. Every file is copied to a .bak alongside it first, so the originals stay recoverable whatever happens.")}</p>
        <p class="modal-desc" id="repair-msg" style="min-height:1em"></p>
        <div class="modal-actions">
            <button class="btn-primary" id="repair-go">${t("Back up and convert")}</button>
        </div>
    </div>`;
    document.body.appendChild(ov);

    const msg = ov.querySelector("#repair-msg");
    let btn = ov.querySelector("#repair-go");

    // Second half of the flow: the databases are converted, but this process
    // registered its routes at boot and has no agents behind them. Only a
    // restart finishes the job, so that is the only thing left to offer.
    const offerRestart = (results) => {
        msg.style.color = "var(--accent-green, #3a9)";
        msg.innerHTML = (results || []).map(r =>
            t("{name}: converted. Backup kept at {backup}", { name: esc(r.name), backup: esc(r.backup || "-") })
        ).join("<br>") + "<br>" + t("Restart Hydranos to finish.");
        const fresh = btn.cloneNode(true); // drops the convert handler
        fresh.textContent = t("Restart Hydranos");
        fresh.disabled = false;
        btn.replaceWith(fresh);
        btn = fresh;
        btn.addEventListener("click", async () => {
            btn.disabled = true;
            try {
                const r = await fetch("/api/settings/restart", { method: "POST", headers: { "X-Api-Key": API_KEY } });
                if (r.status === 401) {
                    ov.remove();
                    promptApiKey(t("Enter the API key of the config file to restart Hydranos."));
                    return;
                }
            } catch (_) {}
            msg.textContent = t("Hydranos is stopping. Under Docker or systemd it comes back on its own; if you started it by hand, start it again.");
            setTimeout(() => location.reload(), 8000);
        });
    };

    // Reloading after a successful conversion lands here. Offering to convert
    // again would be wrong twice over: the work is done, and the reason the
    // interface still will not load is the pending restart, not the database.
    if (st.ran && st.repaired) {
        offerRestart(st.results);
        return;
    }

    btn.addEventListener("click", async () => {
        btn.disabled = true;
        msg.style.color = "";
        msg.textContent = t("Backing up, then converting. Do not stop Hydranos.");
        let res, body = {};
        try {
            res = await fetch("/api/store/repair", { method: "POST", headers: { "X-Api-Key": API_KEY } });
            body = (await res.json()) || {};
        } catch (e) {
            msg.style.color = "var(--accent-red)";
            msg.textContent = t("The daemon did not answer: {err}", { err: String(e) });
            btn.disabled = false;
            return;
        }
        if (res.status === 401) {
            // Step aside rather than stacking a second full-screen overlay on
            // the first: both carry the same z-index, so which one takes the
            // clicks is a matter of DOM order, and a login box you cannot type
            // into is worse than no login box. Saving the key ends in a reload,
            // which brings this screen straight back, key in hand. The key
            // itself, not a login: the rescue surface has no /api/login.
            ov.remove();
            promptApiKey(t("Hydranos needs the API key of the config file ([daemon] api_key) to repair the database."));
            return;
        }
        const results = body.results || [];
        const failed = results.filter(r => r.error);
        if (!body.repaired || failed.length) {
            msg.style.color = "var(--accent-red)";
            msg.innerHTML = failed.map(r => t("{name}: {err}", { name: esc(r.name), err: esc(r.error) })).join("<br>")
                || esc(body.error || "") || t("The conversion did not complete.");
            btn.disabled = false;
            return;
        }
        offerRestart(results);
    });
}

window.addEventListener("DOMContentLoaded", () => { _refreshCtxNodes(); });

window.addEventListener("DOMContentLoaded", async () => {
    _refreshHoardPins();
    // Pick the language and translate the static markup before anything else
    // paints. Everything in the DOM at this point came from index.html.
    try { await I18N.load(I18N.detect()); I18N.translateDOM(document.body); } catch (e) {}
    // After the dictionary: the panels are drawn in the page's language.
    _bulkRestore();

    let setup = null;
    try {
        setup = (await (await fetch("/api/setup")).json()) || {};
    } catch (_) { return; }
    // The daemon came up unable to open its database. Nothing else in the UI
    // has anything to show: there are no agents behind it. Explain, offer the
    // repair, and go no further.
    if (setup.store_repair) return showStoreRepairModal();
    const kind = setup.network_storage || "";
    if (!kind || localStorage.getItem("hydra_netfs_ack") === kind) return;
    const bar = document.createElement("div");
    bar.style.cssText = "padding:10px 14px;background:var(--accent-orange,#c87f0a);color:#fff;" +
        "font-size:13px;display:flex;gap:12px;align-items:center;justify-content:center";
    bar.innerHTML = "<span>" + t("Config on network storage detected ({kind}). Hydranos can handle this, but the database cannot use its safest journal mode there: a share that drops mid-write can corrupt it. <b>Keep backups of your data_dir</b>, or move data_dir to a local disk (your downloads can stay on the share).", { kind: esc(kind) }) + "</span>";
    const btn = document.createElement("button");
    btn.textContent = t("Got it");
    btn.className = "btn-secondary";
    // The bar is a flex row: without this the button is a shrinkable flex item
    // and the text wraps it onto two lines.
    btn.style.cssText = "flex:0 0 auto;white-space:nowrap";
    btn.addEventListener("click", () => { localStorage.setItem("hydra_netfs_ack", kind); bar.remove(); });
    bar.appendChild(btn);
    document.body.prepend(bar);
});

// ─── Health check ───────────────────────────────────────

async function checkHealth() {
    try {
        const data = await api("/health");
        if (data.version) {
            const v = "v" + data.version;
            document.getElementById("header-version").textContent = v;
            document.getElementById("footer-version").textContent = v;
            checkForUpdate();
        }
    } catch {
        // Do not touch the health dot here: it reflects port-forward / listen
        // health (owned by fetchPortForward). A single transient /health blip on
        // a loaded box must not latch it red until the next 60s port check.
    }
}

// ─── Overview polling ───────────────────────────────────

// _renderStatus applies a /api/status payload to the DOM. Called both by
// the legacy fetch path (updateOverview, used on tab change) and by the SSE
// status_snapshot handler. Pure render, does no I/O.
function _renderStatus(data) {
        // Race stats
        if (data.race) {
            document.getElementById("race-count").textContent = fmtInt(data.race.torrents);
            document.getElementById("race-with-peers").textContent = fmtInt(data.race.torrents_with_peers || 0);
            document.getElementById("race-upload").textContent = formatSpeed(data.race.total_upload_rate);
            document.getElementById("race-download").textContent = formatSpeed(data.race.total_download_rate);
            document.getElementById("race-peers").textContent = fmtInt(data.race.total_peers);
            document.getElementById("race-ov-ratio").textContent = _fmtRatio(data.race.ratio);

            // Race tab strip: the same cells, in the same order, as Hoard's.
            _paintEngineStrip("race", {
                total: data.race.torrents, uploading: data.race.active_seeds,
                downloading: data.race.active_downloads, upload_rate: data.race.total_upload_rate,
                ratio: data.race.ratio, ratio_uploaded: data.race.ratio_uploaded, ratio_base: data.race.ratio_base, peers: data.race.total_peers, swarm: 0,
                with_peers: data.race.torrents_with_peers, announced: data.race.torrents_announced,
                avg_share: data.race.avg_share, grabbed: data.race.session_grabbed,
            });

            // Header speeds (Option 2 : Gbps)
            const _raceUlRateCurrent = data.race.total_upload_rate || 0; window._lastRaceUlRate = _raceUlRateCurrent; window._lastRaceDlRate = data.race.total_download_rate || 0; const hydraUl = _raceUlRateCurrent + (data.hoard?.active_upload_rate || 0);
            const hydraDl = data.race.total_download_rate + (data.hoard?.active_download_rate || 0);
            document.getElementById("total-upload").textContent = formatSpeed(hydraUl);
            document.getElementById("total-download").textContent = formatSpeed(hydraDl);
        }

        // Hoard stats
        if (data.hoard) {
            document.getElementById("hoard-total").textContent = fmtInt(data.hoard.total_torrents);
            document.getElementById("hoard-with-peers").textContent = fmtInt(data.hoard.torrents_with_peers);
            document.getElementById("hoard-connections").textContent = fmtInt(data.hoard.active_peers);
            document.getElementById("hoard-upload").textContent = formatSpeed(data.hoard.active_upload_rate);
            document.getElementById("hoard-download").textContent = formatSpeed(data.hoard.active_download_rate);
            document.getElementById("hoard-ov-ratio").textContent = _fmtRatio(data.hoard.ratio);
            const ovt = document.getElementById("ov-torrents-total");
            if (ovt) ovt.textContent = fmtInt((data.hoard.total_torrents || 0) + (data.race?.torrents || 0) + _extraTorrents);
        }
        // The stream carries every engine's card and the I/O gauges; polling
        // /api/engines is only the fallback for a frame from an older daemon.
        if (Array.isArray(data.engines)) {
            _renderExtraEngines(data.engines);
            _renderBenchmarkLive(data);
        } else {
            _maybeUpdateExtraEngines();
        }

        // Seed size (tracker pass, 30 s) against the space it takes (link
        // scanner, up to a day old). Null until each has run once: "-", not 0.
        const _bytesOrDash = v => (v == null ? "-" : formatBytes(v));
        const _setText = (id, txt) => { const el = document.getElementById(id); if (el) el.textContent = txt; };
        _setText("race-seed-size", _bytesOrDash(data.race?.seed_size));
        _setText("hoard-seed-size", _bytesOrDash(data.hoard?.seed_size));
        if (data.storage) {
            const st = data.storage;
            _setText("ov-seed-size", _bytesOrDash(st.seeded_bytes));
            _setText("ov-data-bytes", _bytesOrDash(st.data_bytes));
            _setText("ov-shared-bytes", _bytesOrDash(st.shared_bytes));
            _setText("ov-own-bytes", st.data_bytes == null ? "-" : formatBytes(st.data_bytes - st.shared_bytes));
            _setText("ov-missing-files", st.missing_files == null ? "-" : fmtInt(st.missing_files));
            _setText("ov-usage-at", st.measured_at == null ? t("not yet")
                : t("{when} · {n} torrents", { when: relTime(st.measured_at), n: fmtInt(st.measured_torrents) }));
        }

        // Day totals, UL/DL accumulated since midnight Europe/Paris (auto reset)
        const dayUl = data.day_uploaded || 0;
        const dayDl = data.day_downloaded || 0;
        document.getElementById("day-upload").textContent = formatBytes(dayUl);
        document.getElementById("day-download").textContent = formatBytes(dayDl);

        // All-time totals (baseline + current Rain session)
        if (data.baseline) {
            const globalUl = data.baseline.global_uploaded || 0;
            const globalDl = data.baseline.global_downloaded || 0;
            document.getElementById("total-ul-alltime").textContent = formatBytes(globalUl);
            document.getElementById("total-dl-alltime").textContent = formatBytes(globalDl);

            // Ratio (header + overview cap)
            const rStr = (globalDl > 0 ? globalUl / globalDl : 0).toFixed(2);
            const hr = document.getElementById("header-ratio"); if (hr) hr.textContent = rStr;
            const ovr = document.getElementById("ov-ratio"); if (ovr) ovr.textContent = rStr;
            const ovdl = document.getElementById("ov-dl-total"); if (ovdl) ovdl.textContent = formatBytes(globalDl);

            // Compteur milestone PiB DYNAMIQUE (prochain jalon entier), 1 PiB = 2^50 octets
            const PiB = 1125899906842624;
            const pib = globalUl / PiB;
            const goal = Math.floor(pib) + 1;        // prochain jalon
            const numEl = document.getElementById("ov-milestone-num");
            if (numEl) numEl.innerHTML = pib.toFixed(2) + '<span class="u">PiB</span>';
            const curEl = document.getElementById("ov-milestone-cur");
            if (curEl) curEl.textContent = pib.toFixed(2) + " PiB";
            const goalEl = document.getElementById("ov-milestone-goal") || document.querySelector(".milestone .goal");
            if (goalEl) goalEl.innerHTML = "\u25C6 " + goal.toFixed(2) + " PiB";
            const tagEl = document.getElementById("ov-milestone-tag") || document.querySelector(".card.wide h3 .tag");
            if (tagEl) tagEl.innerHTML = "\u25C6 " + t("{n} PiB milestone", { n: goal });
            const fillEl = document.getElementById("ov-milestone-fill");
            if (fillEl) fillEl.style.width = Math.min(100, (pib - (goal - 1)) * 100).toFixed(1) + "%";
            const togoEl = document.getElementById("ov-milestone-togo");
            if (togoEl) {
                const togoTiB = (goal - pib) * 1024;
                togoEl.textContent = t("{n} TiB to go", { n: togoTiB.toFixed(1) });
            }
        }

        // Tunnel stats
        if (data.tunnels && data.tunnels.length > 0) {
            const el = document.getElementById("tunnel-info");
            if (el) {
                const isLeak = el.classList.contains("tunnel-leak");
                const rows = data.tunnels.map(t => {
                    const ipColor = isLeak ? "#f85149" : "";
                    const barColor = isLeak ? "#f85149" : "";
                    return `<div class="tunnel-row">` +
                        `<span class="tunnel-iface"${isLeak ? ' style="color:#f85149"' : ''}>${esc(t.iface)}</span>` +
                        `<span class="tunnel-ip"${ipColor ? ` style="color:${ipColor}"` : ''}>${esc(incoIP(t.ip))}</span>` +
                        `<div class="tunnel-bar-wrap"><div class="tunnel-bar" style="width:${Number(t.tx_pct) || 0}%${barColor ? ';background:'+barColor : ''}"></div></div>` +
                        `<span class="tunnel-pct"${isLeak ? ' style="color:#f85149"' : ''}>${esc(t.tx_pct)}%</span>` +
                        `</div>`;
                });
                el.innerHTML = rows.join("");
                el.title = data.tunnels.map(t => t.iface + ": UL " + formatBytes(t.tx_rate) + "/s  DL " + formatBytes(t.rx_rate) + "/s").join("\n");
            }
        }


        // Peer intel stats
        if (data.peer_intel) {
            const it = document.getElementById("intel-total"); if (it) it.textContent = fmtInt(data.peer_intel.total_peers || 0);
            const is = document.getElementById("intel-seedboxes"); if (is) is.textContent = data.peer_intel.known_seedboxes || "0";
            const ia = document.getElementById("intel-avg-score"); if (ia) ia.textContent = (data.peer_intel.avg_score || 0).toFixed(3);
        }

        // Uptime, moved here from /metrics fetch (now sourced from status payload).
        if (typeof data.uptime === "number") {
            const upEl = document.getElementById("uptime-value");
            if (upEl) upEl.textContent = formatUptime(data.uptime);
        }

        document.getElementById("last-update").textContent =
            t("Last update: {time}", { time: new Date().toLocaleTimeString() });
}


// ─── Records all-time + jalons PiB (source: bench.db via /api/benchmark/records) ───
let _recordsLastFetch = 0;
async function updateRecords(force) {
    const nowMs = Date.now();
    if (!force && nowMs - _recordsLastFetch < 60000) return;
    _recordsLastFetch = nowMs;
    let d;
    try { d = await api("/api/benchmark/records"); } catch (e) { return; }
    if (!d) return;

    // Records card (located by the h3 "Records" title)
    const recCard = [...document.querySelectorAll(".card")].find(c => {
        const h = c.querySelector("h3");
        return h && h.textContent.trim().startsWith("Records");
    });
    const rc = recCard ? recCard.querySelector(".card-body") : null;
    if (rc && Array.isArray(d.records) && !d.records.length) {
        // No bench.db, or nothing recorded yet: say so rather than leave the
        // placeholder row reading like a figure.
        rc.innerHTML = '<div class="metric"><span>' + esc(t("No records yet")) + '</span><span>-</span></div>';
    } else if (rc && Array.isArray(d.records)) {
        rc.innerHTML = d.records.map(r => {
            const val = r.unit ? (r.value + " " + r.unit) : fmtInt(Math.round(r.value));
            return '<div class="metric"><span>' + r.label + ' <small>' + (r.date || "") +
                '</small></span><span class="' + (r.hi ? "hi" : "") + '">' + val + '</span></div>';
        }).join("");
    }

    // Milestones (accel section): auto durations + next-milestone ETA line
    const ac = document.getElementById("ov-accel") || document.querySelector(".accel");
    if (ac && Array.isArray(d.milestones)) {
        const ord = ["1st","2nd","3rd","4th","5th","6th","7th","8th","9th","10th"];
        const label = n => t("{ord} pebibyte", { ord: ord[n - 1] || (n + "th") });
        const rows = [];
        if (_provenance && _provenance.present) {
            const since = _provenance.source_date ? new Date(_provenance.source_date * 1000).toLocaleDateString("en-US", { year: "numeric", month: "short" }) : "";
            rows.push('<div class="lead">' + t("same counter · carried over from {client}", { client: esc(_provenance.source_client || t("a previous client")) }) + (since ? (' · ' + t("since {date}", { date: since })) : '') + '</div>');
        }
        d.milestones.forEach((m, i) => {
            if (!m.observed) {
                rows.push('<div class="ar"><span class="when">' + label(m.pib) +
                    '</span><span class="via">libtorrent (C++) &middot; qBittorrent</span><span class="dur">pre-Hydranos</span></div>');
            } else {
                const hot = (i === d.milestones.length - 1) ? " hot" : "";
                // The date goes in the right-hand column, where the rows above
                // and below put theirs ("pre-Hydranos", "ETA ..."); the gap
                // since the previous milestone, when there is one, is detail.
                const gap = m.since_prev ? ' &middot; ' + m.since_prev : '';
                rows.push('<div class="ar' + hot + '"><span class="when">' + label(m.pib) +
                    '</span><span class="via">Typhon (Rust) &middot; Hydranos' + gap +
                    '</span><span class="dur">' + m.date + '</span></div>');
            }
        });
        if (d.next_eta_date) {
            rows.push('<div class="ar"><span class="when">' + label(d.next_pib) +
                '</span><span class="via">projected &middot; ' + d.rate_tib_day +
                ' TiB/day</span><span class="dur">ETA ' + d.next_eta_date + '</span></div>');
        }
        ac.innerHTML = rows.join("");
    }
}

// ─── Extra engines on the Overview ──────────────────────
//
// The Race and Hoard cards are fed by /api/status, which only knows those two
// engines by name. Every other engine (an `[[engine]]` block, one per tunnel)
// gets a card of the same shape here, from /api/engines. Until 4.4 they had
// none, and their torrents were missing from the overview's total.
let _extraTorrents = 0;
let _extraEnginesAt = 0;
function _maybeUpdateExtraEngines() {
    if (Date.now() - _extraEnginesAt < 3000) return;
    _extraEnginesAt = Date.now();
    _updateExtraEngines();
}
async function _updateExtraEngines() {
    const box = document.getElementById("ov-extra-engines");
    if (!box) return;
    let list;
    try { list = await api("/api/engines"); } catch (_) { return; }
    _renderExtraEngines(list);
}

function _renderExtraEngines(list) {
    _renderEngineTabs(list);
    const box = document.getElementById("ov-extra-engines");
    if (!box) return;
    const extra =(list || []).filter(e => e.id !== "race" && e.id !== "hoard" && e.stats);
    _extraTorrents = extra.reduce((n, e) => n + (e.stats.torrents || 0), 0);
    const row = (label, value, hi) =>
        `<div class="metric"><span>${esc(label)}</span><span${hi ? ' class="hi"' : ""}>${value}</span></div>`;
    box.innerHTML = extra.map(e => {
        const s = e.stats;
        const tag = e.listening ? esc(e.role) : `${esc(e.role)} · ${esc(t("not listening"))}`;
        return `<div class="card" data-engine="${esc(e.id)}">
            <h3>${esc(t("Engine {id}", { id: e.id }))} <span class="tag">${tag}</span></h3>
            <div class="card-body">
                ${row(t("Torrents"), fmtInt(s.torrents))}
                ${row(t("With peers"), fmtInt(s.with_peers))}
                ${row(t("Upload"), formatSpeed(s.upload_rate), true)}
                ${row(t("Download"), formatSpeed(s.download_rate))}
                ${row(t("Peers"), fmtInt(s.peers))}
                ${row(t("Seeding"), s.seed_size == null ? "-" : formatBytes(s.seed_size))}
                ${row(t("Ratio"), _fmtRatio(e.ratio))}
            </div>
        </div>`;
    }).join("");
}

async function updateOverview() {
    try {
        // Started before the await, not after it: the two are independent, and
        // chaining them made the Records card wait on a request it does not
        // need -- and skipped it entirely whenever /api/status threw.
        updateRecords();
        _renderStatus(await api("/api/status"));
    } catch (e) {
        console.error("Failed to update overview:", e);
    }
}

// ─── Race torrents ──────────────────────────────────────

// Whether the side panel is folded to the edge (Race and Hoard share it).
let _hoardDetailCollapsed = false;
try { _hoardDetailCollapsed = localStorage.getItem("hoardDetailCollapsed") === "1"; } catch (e) {}
let selectedTorrent = null;
let selectedTorrentAgent = "local";
let detailRefreshTimer = null;
let selectedHoardTorrent = null;
let selectedHoardTorrentAgent = "local";
let hoardDetailTimer = null;

// Race sort
let _raceSortCol = localStorage.getItem("hydra_race_sort_col") || "added_time";
let _raceSortAsc = localStorage.getItem("hydra_race_sort_asc") === "1";

function sortRace(th) {
    const col = th.dataset.col;
    if (_raceSortCol === col) {
        _raceSortAsc = !_raceSortAsc;
    } else {
        _raceSortCol = col;
        _raceSortAsc = true;
    }
    localStorage.setItem("hydra_race_sort_col", _raceSortCol);
    localStorage.setItem("hydra_race_sort_asc", _raceSortAsc ? "1" : "0");
    document.querySelectorAll("#race-table thead th").forEach(h => {
        h.classList.remove("sort-asc", "sort-desc");
    });
    th.classList.add(_raceSortAsc ? "sort-asc" : "sort-desc");
    updateRaceTorrents();
}

// Cache hoard torrents
let _hoardAllTorrents = [];
let _hoardLastFetch = 0;
let _hoardStateFilter = "";
// Under the Checking chip: "" (all of them), "__check_reading__" or
// "__check_waiting__". Cleared whenever the state chip changes.
let _hoardCheckSub = "";
// Two lists per facet family instead of one value. Include is OR inside a
// family, exclude wins over include, families are ANDed. Left click owns the
// include list, right click owns the exclude list -- one polarity per button,
// each a plain toggle, so clearing costs the same single click that set it.
let _hoardCatInc = [], _hoardCatExc = [];
let _hoardTrackerInc = [], _hoardTrackerExc = [];
let _hoardTagInc = [], _hoardTagExc = [];
// The KIND of tracker error. Same include/exclude shape as the other three,
// but the family only exists while something is in error, so the row is hidden
// rather than left as an empty label.
let _hoardErrInc = [], _hoardErrExc = [];

function _toggleFacet(inc, exc, value, negative) {
    const mine = negative ? exc : inc, other = negative ? inc : exc;
    const i = mine.indexOf(value);
    if (i >= 0) { mine.splice(i, 1); return; }
    const j = other.indexOf(value);
    if (j >= 0) other.splice(j, 1);
    mine.push(value);
}

function _paintChips(sel, key, inc, exc) {
    document.querySelectorAll(sel).forEach(c => {
        const v = c.dataset[key];
        c.classList.toggle("active", inc.includes(v));
        c.classList.toggle("excluded", exc.includes(v));
    });
}
let _hoardSortCol = localStorage.getItem("hydra_hoard_sort_col") || "added_time";
let _hoardSortAsc = localStorage.getItem("hydra_hoard_sort_asc") === "1";
const HOARD_RENDER_LIMIT = 500;

let _raceTorrents = [];

async function updateRaceTorrents() {
    loadRacePolicy();
    try {
        _raceTorrents = await api("/api/race/torrents");
        renderRaceTable();
    } catch (e) {
        console.error("Failed to update race torrents:", e);
    }
}

// Live figures from the stream, patched into the rows already on screen. True
// when at least one row moved.
function _applyRaceStats(rows) {
    if (!_raceTorrents || !_raceTorrents.length) return false;
    const byHash = new Map();
    for (const row of _raceTorrents) if (_isLocalAgent(row.agent)) byHash.set(row.info_hash, row);
    let touched = 0;
    for (const m of rows) {
        const row = byHash.get(m.info_hash);
        if (!row) continue;
        if (m.checking_progress == null) row.state = _stateOf(row, m.status);
        else row.state = "checking_files";
        row.checking_progress = m.checking_progress ?? null;
        row.check_queued = !!m.check_queued;
        row.upload_rate = m.upload_rate;
        row.download_rate = m.download_rate;
        row.total_upload = m.total_uploaded;
        row.total_download = m.total_downloaded;
        row.num_peers = m.peers_connected;
        if (typeof m.progress === "number") row.progress = m.progress;
        touched++;
    }
    return touched > 0;
}

let _raceRenderScheduled = false;
function _scheduleRaceRender() {
    if (_raceRenderScheduled || document.hidden || !_raceTabVisible()) return;
    _raceRenderScheduled = true;
    requestAnimationFrame(() => {
        _raceRenderScheduled = false;
        if (!document.hidden && _raceTabVisible()) { try { renderRaceTable(); } catch (_) {} }
    });
}
function _raceTabVisible() {
    return !!document.getElementById("tab-race")?.classList.contains("active");
}

// An add or a removal changes which rows exist: one fetch, however many
// events arrive in the same second.
let _raceRefetchTimer = null;
function _scheduleRaceRefetch() {
    if (_raceRefetchTimer !== null) return;
    _raceRefetchTimer = setTimeout(() => {
        _raceRefetchTimer = null;
        if (_raceTabVisible()) updateRaceTorrents();
    }, 500);
}

// Split out of the fetch so the search box can re-render from the rows already
// in hand. Race is served whole, so a keystroke is a filter, not a request --
// unlike hoard, where the server decides which rows exist at all.
function renderRaceTable() {
    const tbody = document.getElementById("race-tbody");
    if (!tbody) return;
    const raceCount = document.getElementById("race-filter-count");

    // Sort indicator
    document.querySelectorAll("#race-table thead th").forEach(h => {
        h.classList.remove("sort-asc", "sort-desc");
        if (h.dataset.col === _raceSortCol) h.classList.add(_raceSortAsc ? "sort-asc" : "sort-desc");
    });

    const torrents = _raceTorrents || [];
    if (torrents.length === 0) {
        tbody.innerHTML = `<tr><td colspan="${_visibleCols("race-table").length}" class="empty">${t("No race torrents")}</td></tr>`;
        if (raceCount) raceCount.textContent = "";
        return;
    }

    // Sort
    const col = _raceSortCol;
    const asc = _raceSortAsc;
    const sorted = [...torrents].sort((a, b) => {
        let va = a[col] ?? 0, vb = b[col] ?? 0;
        if (col === "progress") { va = _barProgress(a); vb = _barProgress(b); }
        else if (col === "state") {
            // A check waiting for the disk reads after the ones reading it.
            va = a.state === "checking_files" && a.check_queued ? "checking_files~" : String(va);
            vb = b.state === "checking_files" && b.check_queued ? "checking_files~" : String(vb);
        }
        if (typeof va === "string") {
            const cmp = va.localeCompare(vb);
            if (cmp !== 0) return asc ? cmp : -cmp;
        } else {
            const diff = asc ? va - vb : vb - va;
            if (diff !== 0) return diff;
        }
        return (a.info_hash || "").localeCompare(b.info_hash || "");
    });

    // Filter the RENDER only: the strip above describes the engine as a whole,
    // and comes from the server, so a search never moves it.
    const query = (document.getElementById("race-search")?.value || "").trim().toLowerCase();
    const visible = query ? sorted.filter(t => _searchMatches(t, query)) : sorted;
    if (raceCount) raceCount.textContent = query ? `${fmtInt(visible.length)} / ${fmtInt(torrents.length)}` : "";

    if (visible.length === 0) {
        tbody.innerHTML = `<tr><td colspan="${_visibleCols("race-table").length}" class="empty">${t("No match")}</td></tr>`;
    } else {
        _patchRows(tbody, visible, "race", "race-table");
    }
    _updateRowHighlights();
}

async function showDetail(infoHash, agent) {
    selectedTorrent = infoHash;
    selectedTorrentAgent = agent || "local";
    if (detailRefreshTimer) clearInterval(detailRefreshTimer);
    _syncHoardDetailChrome();
    // Folded to the side: selecting a row does not bring the panel back.
    if (_hoardDetailCollapsed) return;
    // Not on the 3 s refresh: this only moves when the torrent announces, and
    // re-fetching every tick would be a request per panel per 3 seconds for a
    // value that changes every half hour.
    loadPeerIdState(infoHash, "detail-peerid-state", selectedTorrentAgent);
    selectedTorrentAgent = agent || "local";
    const panel = document.getElementById("torrent-detail");
    panel.style.display = "block";

    // Reset to info tab
    switchDetailTab("info");

    // Auto-refresh detail
    if (detailRefreshTimer) clearInterval(detailRefreshTimer);
    await refreshDetail();
    // Folded or closed while that first fetch was out: no timer for a hidden panel.
    if (_hoardDetailCollapsed || selectedTorrent !== infoHash) return;
    detailRefreshTimer = setInterval(refreshDetail, 3000);
}

function closeDetail() {
    selectedTorrent = null;
    selectedTorrentAgent = "local";
    if (detailRefreshTimer) clearInterval(detailRefreshTimer);
    _syncHoardDetailChrome();
    if (_tlProgressChart) { _tlProgressChart.destroy(); _tlProgressChart = null; }
    if (_tlPeerChart) { _tlPeerChart.destroy(); _tlPeerChart = null; }
    const panel = document.getElementById("torrent-detail");
    if (panel.style.display === "none") return;
    panel.classList.add("closing");
    panel.addEventListener("animationend", () => {
        panel.style.display = "none";
        panel.classList.remove("closing");
    }, { once: true });
}

let _activeDetailTab = "info";
let _detailAddedTime = 0;

function switchDetailTab(tab) {
    _activeDetailTab = tab;
    document.querySelectorAll("#torrent-detail .detail-tab").forEach(btn =>
        btn.classList.toggle("active", btn.dataset.tab === tab)
    );
    document.getElementById("detail-tab-info").style.display = tab === "info" ? "" : "none";
    document.getElementById("detail-tab-timeline").style.display = tab === "timeline" ? "" : "none";
    document.getElementById("detail-tab-content").style.display = tab === "content" ? "" : "none";
    document.getElementById("detail-tab-workflows").style.display = tab === "workflows" ? "" : "none";
    if (tab === "timeline" && selectedTorrent) loadTimeline(selectedTorrent);
    if (tab === "workflows" && selectedTorrent) {
        loadWorkflowsTab(selectedTorrent, "detail-workflows-body", selectedTorrentAgent);
    }
    if (tab === "content" && selectedTorrent) {
        loadTorrentContent(selectedTorrent, "detail-content-body", "detail-content-summary", selectedTorrentAgent, "race");
    }
}

let _activeHoardDetailTab = "info";

function switchHoardDetailTab(tab) {
    _activeHoardDetailTab = tab;
    document.querySelectorAll("#hoard-detail-panel .h-detail-tab").forEach(btn =>
        btn.classList.toggle("active", btn.dataset.tab === tab)
    );
    document.getElementById("h-detail-tab-info").style.display = tab === "info" ? "" : "none";
    document.getElementById("h-detail-tab-content").style.display = tab === "content" ? "" : "none";
    document.getElementById("h-detail-tab-workflows").style.display = tab === "workflows" ? "" : "none";
    if (tab === "workflows" && selectedHoardTorrent) {
        loadWorkflowsTab(selectedHoardTorrent, "h-detail-workflows-body", selectedHoardTorrentAgent);
    }
    if (tab === "content" && selectedHoardTorrent) {
        loadTorrentContent(selectedHoardTorrent, "h-detail-content-body", "h-detail-content-summary", selectedHoardTorrentAgent, "hoard");
    }
}

// ---------------------------------------------------------------------------
// Workflows tab: which delay rules aim at this torrent, and when they act
// ---------------------------------------------------------------------------

// Only the newest request may paint, as for the Content tab.
let _wfTabReq = 0;

// Loaded when the tab opens and by its Recalculate button, never on a timer:
// the answer is a computation at one instant, and says which instant.
async function loadWorkflowsTab(infoHash, bodyId, agent) {
    const body = document.getElementById(bodyId);
    if (!body) return;
    const req = ++_wfTabReq;
    // The workflows of a node judge that node's torrents.
    if (agent && !_isLocalAgent(agent)) {
        body.innerHTML = `<div class="tc-empty">${esc(t("Workflows are not shown for a torrent of another node."))}</div>`;
        return;
    }
    body.innerHTML = `<div class="tc-empty">${esc(t("Loading…"))}</div>`;
    try {
        const [d] = await Promise.all([
            api(`/api/workflows/for/${encodeURIComponent(infoHash)}`),
            loadWorkflowFields().catch(() => []),
        ]);
        if (req !== _wfTabReq) return;
        body.innerHTML = renderWorkflowsTab(d, infoHash, bodyId);
    } catch (e) {
        if (req !== _wfTabReq) return;
        body.innerHTML = `<div class="tc-empty">${esc(e.message)}</div>`;
    }
}

// "4 d", "3 h", "12 min": the largest unit that gives a figure of 1 or more,
// two days and up counted in days.
function _wfTabSpan(secs) {
    const s = Math.max(0, Math.round(secs));
    if (s >= 2 * 86400) return t("{n} d", { n: Math.round(s / 86400) });
    if (s >= 3600) return t("{n} h", { n: Math.round(s / 3600) });
    if (s >= 60) return t("{n} min", { n: Math.round(s / 60) });
    return t("under a minute");
}

function _wfTabDate(ts) {
    return new Date(ts * 1000).toLocaleString(undefined, {
        day: "numeric", month: "short", hour: "2-digit", minute: "2-digit",
    });
}

// What a condition reads on the torrent, as a short string (not escaped).
function _wfTabCurrent(c) {
    const v = c.current;
    if (v === null || v === undefined) return "–";
    if (typeof v === "boolean") return v ? t("true") : t("false");
    if (Array.isArray(v)) return v.length ? v.join(", ") : "–";
    if (typeof v === "string") return v === "" ? "–" : v;
    if (c.kind === "size") return formatBytes(v);
    if (c.kind === "duration") return _wfTabSpan(v);
    if (c.kind === "percent") return `${Math.round(v * 10) / 10} %`;
    return String(Math.round(v * 100) / 100);
}

// The rule's own words for a field and an operator, from the editor's list.
function _wfTabWords(c) {
    const f = (_wfFields || []).find(x => x.name === c.field);
    const label = t(f && f.label ? f.label : c.field);
    const o = f && (f.operators_labelled || []).find(x => x.op === c.op);
    // The age of a tag reads "age of tag “keep” is older than 10d".
    const named = c.field === "tag_age" && c.tag ? t("age of tag “{tag}”", { tag: c.tag }) : label;
    return { label: named, op: t(o ? o.label : c.op) };
}

// "ratio is at least 1", "stopped by hand is true, for at least 7 d".
function _wfTabCondText(c) {
    const w = _wfTabWords(c);
    let s = `${w.label} ${w.op} ${c.value}`;
    if (c.for_secs && c.field !== "tag_age") {
        s += `, ${t("for at least {span}", { span: _wfTabSpan(c.for_secs) })}`;
    }
    return s;
}

// "stop the torrent", "move files to a folder: /archive".
function _wfTabAction(a) {
    const type = a.type === "delete" && a.with_files ? "delete_with_files" : a.type;
    const known = WF_ACTIONS.find(x => x.type === type);
    let s = t(known ? known.label : type);
    // Never the URL of a webhook: it often carries a secret.
    if (a.type === "set_location" && a.to) s += `: ${a.to}`;
    else if (a.type === "graduate" && a.to) s += `: ${a.to}` + (a.engine ? ` (${a.engine})` : "");
    else if (a.type === "set_category" && a.to) s += `: ${a.to}`;
    else if ((a.type === "add_tags" || a.type === "remove_tags") && a.tags) s += `: ${a.tags.join(", ")}`;
    return s;
}

function _wfTabCondRow(c, now) {
    const text = esc(_wfTabCondText(c));
    // A delay that is running: a bar from the date it started to the date it ends.
    if (c.for_secs && c.due !== undefined) {
        const elapsed = c.since === null ? 0 : Math.max(0, now - c.since);
        const pct = Math.min(100, Math.round(elapsed / c.for_secs * 100));
        // The mark's slot is always there, so the labels of a rule line up.
        const mark = c.holds ? `<span class="wft-mark wft-ok">✓</span>` : `<span class="wft-mark">…</span>`;
        const fig = c.since === null
            ? esc(t("from now on"))
            : esc(`${_wfTabSpan(elapsed)} / ${_wfTabSpan(c.for_secs)}`);
        return `<div class="wft-cond">
            <span class="wft-label">${mark}${text}</span>
            <div class="progress-bar"><div class="progress-fill" style="width:${pct}%"></div></div>
            <small>${fig}</small></div>`;
    }
    const mark = c.holds ? `<span class="wft-mark wft-ok">✓</span>` : `<span class="wft-mark wft-no">✗</span>`;
    return `<div class="wft-cond plain">
        <span class="wft-label">${mark}${text}</span>
        <small>${esc(_wfTabCurrent(c))}</small></div>`;
}

function _wfTabRow(w, now) {
    let when;
    if (w.ready) {
        when = `<span class="wft-when">${esc(t("acts on the next pass"))}</span>`;
    } else if (w.fires_at) {
        const text = t("acts on {date} · in {delay}", {
            date: _wfTabDate(w.fires_at),
            delay: _wfTabSpan(w.fires_at - now),
        });
        when = `<span class="wft-when">${esc(text)}</span>`;
    } else {
        const why = (w.blocked_by || []).map(c => {
            const words = _wfTabWords(c);
            return `${words.label} ${_wfTabCurrent(c)} (${words.op} ${c.value})`;
        }).join(", ");
        when = `<span class="wft-when blocked">${esc(t("blocked: {what}", { what: why }))}</span>`;
    }
    const acts = (w.then || []).map(_wfTabAction).join(", ");
    return `<div class="wft-row">
        <div class="wft-head"><span class="wft-name">${esc(w.name)}</span>${when}</div>
        <div class="wft-action">→ ${esc(acts)}</div>
        ${(w.conditions || []).map(c => _wfTabCondRow(c, now)).join("")}
    </div>`;
}

// The tab's markup for one answer of GET /api/workflows/for/:info_hash.
function renderWorkflowsTab(d, infoHash, bodyId) {
    const now = d.computed_at;
    const rows = (d.workflows || []).map(w => _wfTabRow(w, now)).join("");
    const at = new Date(now * 1000).toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
    return `${rows || `<div class="wft-empty">${esc(t("No rule with a delay aims at this torrent."))}</div>`}
        <div class="wft-foot">
            <span>${esc(t("computed at {time}", { time: at }))}</span>
            <button class="btn-small" data-hash="${esc(infoHash)}" data-body="${esc(bodyId)}"
                data-on-click="loadWorkflowsTab(this.dataset.hash, this.dataset.body)">${esc(t("Recalculate"))}</button>
        </div>`;
}

// ---------------------------------------------------------------------------
// Content tab, what is actually inside the torrent
// ---------------------------------------------------------------------------

// Guards against a slow response landing after the user selected another
// torrent: only the newest request is allowed to paint.
let _contentReq = 0;

// `quiet`: a refresh of what is on screen, which must not blink "Loading…".
async function loadTorrentContent(infoHash, bodyId, summaryId, agent, mode, quiet) {
    const body = document.getElementById(bodyId);
    const summary = document.getElementById(summaryId);
    if (!body) return;
    const req = ++_contentReq;
    if (!quiet) {
        body.innerHTML = `<div class="tc-empty">${t("Loading…")}</div>`;
        if (summary) summary.textContent = "";
    }
    let files, avail, order;
    // A file's priority is set on this node's copies; a row from another
    // node shows its priorities, read-only.
    const remote = !!(agent && !_isLocalAgent(agent));
    try {
        const params = new URLSearchParams();
        if (agent && agent !== "local") params.set("agent", agent);
        if (mode && agent && !_isLocalAgent(agent)) params.set("mode", mode);
        const q = params.toString() ? `?${params.toString()}` : "";
        const d = await api(`/api/torrents/${infoHash}/files${q}`);
        files = d.files || [];
        avail = d.availability || null;
        order = { sequential: !!d.sequential, first_last_piece: !!d.first_last_piece, complete: !!d.complete };
    } catch (err) {
        if (req !== _contentReq) return;
        body.innerHTML = `<div class="tc-empty">${t("Could not read the file list: {msg}", { msg: esc(err.message || String(err)) })}</div>`;
        return;
    }
    if (req !== _contentReq) return;
    if (files.length === 0) {
        body.innerHTML = `<div class="tc-empty">${t("The engine reports no files for this torrent.")}</div>`;
        return;
    }
    const total = files.reduce((a, f) => a + (f.size || 0), 0);
    // `done` is null when the engine cannot tell (no piece map): shown as a
    // dash, never as 0 %, which would read as "nothing downloaded".
    const known = files.every(f => f.done != null);
    const doneTotal = files.reduce((a, f) => a + (f.done || 0), 0);
    // Unfinished files first, then by size: what is still missing is what
    // this list is opened for.
    const sorted = files.slice().sort((a, b) => {
        const pa = a.progress == null ? 1 : a.progress, pb = b.progress == null ? 1 : b.progress;
        return (pa >= 1) - (pb >= 1) || (b.size || 0) - (a.size || 0);
    });
    const rows = sorted.map(f => {
        const pct = f.progress == null ? null : Math.min(100, f.progress * 100);
        const fill = pct == null ? 0 : pct;
        const cls = pct != null && pct >= 100 ? " tc-bar-done" : "";
        return `<tr>
            <td class="tc-path">${esc(f.path || "")}</td>
            <td class="tc-num">${formatBytes(f.size || 0)}</td>
            <td class="tc-num">${f.done == null ? "–" : formatBytes(f.done)}</td>
            <td class="tc-num">${pct == null ? "–" : _pctText(f.progress) + "%"}</td>
            <td class="tc-barcell"><div class="tc-bar"><div class="tc-bar-fill${cls}" style="width:${fill.toFixed(1)}%"></div></div></td>
            <td>${_filePrioSelect(infoHash, f, remote)}</td>
            <td>${_fileRecheckButton(infoHash, f, remote, agent, bodyId, summaryId, mode)}</td>
        </tr>`;
    }).join("");
    if (summary) {
        let line = tp(files.length, "{n} file", "{n} files") + " · " + formatBytes(total);
        if (known) {
            const missing = Math.max(0, total - doneTotal);
            line += " · " + t("{done} downloaded", { done: formatBytes(doneTotal) });
            if (missing > 0) line += " · " + t("{missing} missing", { missing: formatBytes(missing) });
        }
        // Only when the engine reports it. The route never sent it, and the
        // fallback said "seeding, no piece map" on every torrent, downloading
        // ones included.
        if (avail) {
            line += " · " + t("availability {range} (avg {avg} over {pieces} pieces)", {
                range: avail.min + (avail.max !== avail.min ? "-" + avail.max : ""),
                avg: avail.avg.toFixed(2), pieces: avail.num_pieces });
        }
        if (order.sequential) line += " · " + t("sequential");
        if (order.first_last_piece) line += " · " + t("first/last piece first");
        summary.textContent = line;
    }
    body.innerHTML = `<div class="tc-scroll"><table class="tc-table">
        <thead><tr><th>${t("Path")}</th><th class="tc-num">${t("Size")}</th><th class="tc-num">${t("Downloaded")}</th><th class="tc-num">${t("Progress")}</th><th></th><th title="${esc(t("The order files are downloaded in. Every file is always downloaded."))}">${t("Priority")}</th><th></th></tr></thead>
        <tbody>${rows}</tbody>
    </table></div>`;
}

// Normal / High / Maximum: qBittorrent's 1, 6, 7. There is no "do not
// download": Hydranos fetches every file, a priority only changes the order.
const _FILE_PRIOS = [[1, "Normal"], [6, "High"], [7, "Maximum"]];

function _filePrioSelect(infoHash, f, remote) {
    const cur = f.priority || 1;
    if (remote || f.index == null) {
        const p = _FILE_PRIOS.find(([v]) => v === cur);
        return esc(t(p ? p[1] : "Normal"));
    }
    const opts = _FILE_PRIOS.map(([v, l]) => `<option value="${v}"${v === cur ? " selected" : ""}>${esc(t(l))}</option>`).join("");
    return `<select class="tc-prio" data-hash="${esc(infoHash)}" data-index="${Number(f.index)}" data-on-change="_setFilePriority(this.dataset.hash, Number(this.dataset.index), this)">${opts}</select>`;
}

// Recheck one file: its pieces only, those it shares with the files beside it
// read whole. Not on another node's copy, nor on an empty file (no piece).
function _fileRecheckButton(infoHash, f, remote, agent, bodyId, summaryId, mode) {
    if (remote || f.index == null || !(f.size > 0)) return "";
    if (f.checking) return `<span class="tc-checking">${esc(t("Checking…"))}</span>`;
    return `<button class="btn-small tc-recheck" data-hash="${esc(infoHash)}" data-index="${Number(f.index)}"
        data-agent="${esc(agent || "")}" data-body="${esc(bodyId)}" data-summary="${esc(summaryId)}" data-mode="${esc(mode || "")}"
        title="${esc(t("Hash-check this file only."))}"
        data-on-click="_recheckFile(this)">${esc(t("Verify"))}</button>`;
}

async function _recheckFile(btn) {
    const d = btn.dataset;
    btn.disabled = true;
    try {
        const params = new URLSearchParams();
        if (d.agent && _isLocalAgent(d.agent)) params.set("agent", d.agent);
        const q = params.toString() ? `?${params.toString()}` : "";
        const r = await api(`/api/torrents/${encodeURIComponent(d.hash)}/files/recheck${q}`, {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ index: Number(d.index) }),
        });
        if (r && r.scope === "torrent") {
            hydraNotify(t("The whole torrent is being checked instead."));
        }
    } catch (err) {
        hydraNotify(t("File not rechecked: {err}", { err: err.message || String(err) }));
    }
    // Shows the file under the check, then its figures as the check reads.
    loadTorrentContent(d.hash, d.body, d.summary, d.agent || null, d.mode || null, true);
}

async function _setFilePriority(infoHash, index, sel) {
    const priority = Number(sel.value);
    sel.disabled = true;
    try {
        await api(`/api/torrents/${encodeURIComponent(infoHash)}/download-order`, {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ file_ids: [index], priority }),
        });
        // What the daemon now holds is what a later failure reverts to.
        sel.querySelectorAll("option").forEach(o => o.toggleAttribute("selected", o.value === sel.value));
    } catch (err) {
        hydraNotify(t("Priority not changed: {err}", { err: err.message || String(err) }));
        // Back to what the daemon holds.
        const back = sel.querySelector("option[selected]");
        if (back) sel.value = back.value;
    } finally {
        sel.disabled = false;
    }
}

// ---------------------------------------------------------------------------
// Timeline
// ---------------------------------------------------------------------------

let _tlProgressChart = null;
let _tlPeerChart = null;
const _tlPeerColors = ["#f0883e","#f85149","#d2a8ff","#58a6ff","#3fb950","#db61a2","#79c0ff","#ffa657","#7ee787","#ff7b72"];

async function loadTimeline(infoHash) {
    try {
        const data = await api(`/api/race/timeline/${infoHash}`);
        const events = data.events || [];
        let snapshots = data.snapshots || [];

        if (events.length === 0 && snapshots.length === 0) {
            document.getElementById("tl-result").style.display = "none";
            document.getElementById("tl-meta").style.display = "none";
            document.getElementById("tl-events-log").innerHTML = '<div class="empty">' + t("No timeline data") + '</div>';
            return;
        }

        // Truncate at completion: past 100% the snapshots are useless for analyzing the race.
        const firstCompleteIdx = snapshots.findIndex(s => (s.progress || 0) >= 1.0);
        if (firstCompleteIdx !== -1) {
            snapshots = snapshots.slice(0, firstCompleteIdx + 1);
        }

        const addedEv = events.find(e => e.event === "added");
        const completedEv = events.find(e => e.event === "completed");
        const t0 = addedEv ? addedEv.ts : (snapshots.length > 0 ? snapshots[0].ts : 0);

        // Each render is isolated: a failure in one (e.g. Chart.js unavailable)
        // must not swallow the rest, notably the peers list and event log.
        const safe = (fn, label) => { try { fn(); } catch (e) { console.error("timeline render failed:", label, e); } };

        safe(() => renderTimelineResult(events, snapshots, t0), "result");
        safe(() => renderTimelineMeta(events, snapshots, t0), "meta");
        if (typeof Chart !== "undefined") {
            safe(() => renderProgressChart(snapshots, events, t0), "progress-chart");
            safe(() => renderPeerSpeedChart(snapshots, t0), "peer-chart");
        } else {
            console.warn("Chart.js unavailable, skipping timeline graphs");
        }
        safe(() => renderTimelineEvents(events, t0), "events");

        // Show first snapshot peers
        if (snapshots.length > 0) {
            const mid = snapshots[Math.floor(snapshots.length / 2)];
            safe(() => renderTimelinePeers(mid, t0), "peers");
        }
    } catch (e) {
        console.error("Failed to load timeline:", e);
    }
}

function renderTimelineResult(events, snapshots, t0) {
    const el = document.getElementById("tl-result");
    const completedEv = events.find(e => e.event === "completed");
    if (!completedEv) { el.style.display = "none"; return; }

    const dlTime = completedEv.download_time || (completedEv.ts - t0);

    // Find competitors, exclude initial seeders (already at 100% in first snapshot)
    const initialSeeders = new Set();
    const seenAsLeecher = new Set();  // peers we saw with progress < 1.0
    let firstSnapParsed = false;
    for (const snap of snapshots) {
        if (!snap.peers_json || snap.peers_json === "[]") continue;
        try {
            const peers = JSON.parse(snap.peers_json);
            if (!firstSnapParsed) {
                // First snapshot with peers, mark initial seeders
                for (const p of peers) {
                    if (p.progress >= 1.0) initialSeeders.add(p.ip);
                }
                firstSnapParsed = true;
            }
            for (const p of peers) {
                if (p.progress > 0 && p.progress < 1.0) seenAsLeecher.add(p.ip);
            }
        } catch(_) {}
    }
    // Track when competitors (non-initial-seeders) finished
    let winnerTime = dlTime;
    const competitorFinish = {};
    for (const snap of snapshots) {
        if (!snap.peers_json || snap.peers_json === "[]") continue;
        try {
            const peers = JSON.parse(snap.peers_json);
            for (const p of peers) {
                if (p.progress >= 1.0 && !competitorFinish[p.ip] && !initialSeeders.has(p.ip)) {
                    // Only count peers we actually saw leeching, or appeared after race start
                    if (seenAsLeecher.has(p.ip)) {
                        competitorFinish[p.ip] = snap.ts - t0;
                    }
                }
            }
        } catch(_) {}
    }
    // Estimate position
    let position = 1;
    for (const ip in competitorFinish) {
        if (competitorFinish[ip] < dlTime) position++;
        if (competitorFinish[ip] < winnerTime) winnerTime = competitorFinish[ip];
    }
    const total = seenAsLeecher.size + 1;

    const won = position === 1;
    el.className = `tl-result ${won ? "win" : "loss"}`;
    el.style.display = "flex";
    el.innerHTML = `
        <div>
            <div class="tl-pos" style="color:${won ? '#3fb950' : '#f85149'}">${position===1?t("{n}st",{n:position}):position===2?t("{n}nd",{n:position}):position===3?t("{n}rd",{n:position}):t("{n}th",{n:position})} <span>/ ${total}</span></div>
        </div>
        <div class="tl-detail">
            ${!won ? `<div style="color:#f85149;font-weight:600">${t("Lost by {delta}", { delta: formatDuration(dlTime - winnerTime) })}</div>` : `<div style="color:#3fb950;font-weight:600">${t("Winner!")}</div>`}
            ${!won && winnerTime > 0 ? `<div style="color:var(--text-muted)">${t("Winner {factor}× faster", { factor: (dlTime/winnerTime).toFixed(1) })}</div>` : ''}
        </div>`;
}

function renderTimelineMeta(events, snapshots, t0) {
    const el = document.getElementById("tl-meta");
    const completedEv = events.find(e => e.event === "completed");
    if (!completedEv || snapshots.length === 0) { el.style.display = "none"; return; }

    const dlTime = completedEv.download_time || (completedEv.ts - t0);
    const size = completedEv.size || 0;
    const avgDL = dlTime > 0 && size > 0 ? size / dlTime : 0;
    const peakDL = Math.max(...snapshots.map(s => s.download_rate || 0));
    const finalRatio = completedEv.upload_total > 0 && completedEv.download_total > 0
        ? (completedEv.upload_total / completedEv.download_total) : 0;

    el.style.display = "grid";
    el.innerHTML = `
        <div class="tl-meta-item"><div class="tl-meta-label">${t("Size")}</div><div class="tl-meta-val">${formatBytes(size)}</div></div>
        <div class="tl-meta-item"><div class="tl-meta-label">${t("Duration")}</div><div class="tl-meta-val">${formatDuration(dlTime)}</div></div>
        <div class="tl-meta-item"><div class="tl-meta-label">${t("Avg DL")}</div><div class="tl-meta-val">${formatBytes(avgDL)}/s</div></div>
        <div class="tl-meta-item"><div class="tl-meta-label">${t("Peak DL")}</div><div class="tl-meta-val good">${formatBytes(peakDL)}/s</div></div>
        <div class="tl-meta-item"><div class="tl-meta-label">${t("Ratio")}</div><div class="tl-meta-val">${finalRatio.toFixed(2)}</div></div>
        <div class="tl-meta-item"><div class="tl-meta-label">${t("Peers max")}</div><div class="tl-meta-val">${Math.max(...snapshots.map(s => s.peers || 0))}</div></div>`;
}

function renderProgressChart(snapshots, events, t0) {
    if (_tlProgressChart) { _tlProgressChart.destroy(); _tlProgressChart = null; }
    const canvas = document.getElementById("tl-progress-chart");
    if (!canvas || snapshots.length === 0) return;

    const labels = snapshots.map(s => formatDuration(s.ts - t0));

    // Our progress
    const ourProgress = snapshots.map(s => (s.progress || 0) * 100);
    // Our DL rate
    const ourDLRate = snapshots.map(s => s.download_rate || 0);

    // Competitor progress lines (from peers_json)
    const compData = {};
    for (let i = 0; i < snapshots.length; i++) {
        const snap = snapshots[i];
        if (!snap.peers_json || snap.peers_json === "[]") continue;
        try {
            const peers = JSON.parse(snap.peers_json);
            for (const p of peers) {
                if (p.progress > 0 && p.progress < 1.0) {
                    if (!compData[p.ip]) compData[p.ip] = { data: new Array(snapshots.length).fill(null), client: p.client };
                    compData[p.ip].data[i] = p.progress * 100;
                }
                // Mark completion
                if (p.progress >= 1.0 && compData[p.ip]) {
                    compData[p.ip].data[i] = 100;
                }
            }
        } catch(_) {}
    }

    // Top 5 competitors by max progress
    const compEntries = Object.entries(compData)
        .sort((a, b) => Math.max(...(b[1].data.filter(v=>v!==null))) - Math.max(...(a[1].data.filter(v=>v!==null))))
        .slice(0, 5);

    const datasets = [
        {
            label: "Us", data: ourProgress,
            borderColor: "#58a6ff", backgroundColor: "rgba(88,166,255,0.1)",
            borderWidth: 2, fill: false, tension: 0.2, pointRadius: 0, yAxisID: "y",
        },
        {
            label: t("DL Rate"), data: ourDLRate,
            borderColor: "#3fb950", backgroundColor: "rgba(63,185,80,0.08)",
            borderWidth: 1, fill: true, tension: 0.2, pointRadius: 0, yAxisID: "y1",
        },
    ];

    compEntries.forEach(([ip, info], idx) => {
        datasets.push({
            label: incoIP(ip.split(":")[0]), data: info.data,
            borderColor: _tlPeerColors[(idx + 2) % _tlPeerColors.length],
            borderWidth: 1.5, borderDash: [4, 2], fill: false,
            tension: 0.2, pointRadius: 0, yAxisID: "y", spanGaps: true,
        });
    });

    // Event annotations as point markers on our progress line
    const eventPoints = [];
    for (const ev of events) {
        if (ev.event === "added" || ev.event === "announce") continue;
        const idx = snapshots.findIndex(s => s.ts >= ev.ts);
        if (idx >= 0) eventPoints.push({ idx, event: ev.event });
    }

    _tlProgressChart = new Chart(canvas, {
        type: "line",
        data: { labels, datasets },
        options: {
            responsive: true, maintainAspectRatio: false, animation: false,
            interaction: { mode: "index", intersect: false },
            plugins: {
                legend: { display: true, labels: { color: "#7a90a8", boxWidth: 10, font: { size: 10 } } },
                tooltip: {
                    mode: "index", intersect: false,
                    callbacks: {
                        label: function(ctx) {
                            if (ctx.dataset.yAxisID === "y1") return `DL: ${formatBytes(ctx.raw)}/s`;
                            return `${ctx.dataset.label}: ${ctx.raw !== null ? ctx.raw.toFixed(1) + "%" : "-"}`;
                        }
                    }
                },
            },
            scales: {
                x: { display: true, ticks: { color: "#7a90a8", maxTicksLimit: 6, maxRotation: 0, font: { size: 9 } }, grid: { display: false } },
                y: { display: true, min: 0, max: 100, ticks: { color: "#7a90a8", callback: v => v + "%", font: { size: 9 } }, grid: { color: "#1a2233" } },
                y1: { display: true, position: "right", min: 0, ticks: { color: "#3fb95088", callback: v => formatBytes(v) + "/s", font: { size: 9 } }, grid: { display: false } },
            },
            onClick: (evt, items) => {
                if (items.length > 0) {
                    const idx = items[0].index;
                    if (idx < snapshots.length) renderTimelinePeers(snapshots[idx], t0);
                }
            },
        },
    });
}

function renderPeerSpeedChart(snapshots, t0) {
    if (_tlPeerChart) { _tlPeerChart.destroy(); _tlPeerChart = null; }
    const canvas = document.getElementById("tl-peer-chart");
    if (!canvas || snapshots.length === 0) return;

    const labels = snapshots.map(s => formatDuration(s.ts - t0));

    // Collect all unique peers and their DL speed over time
    const peerSpeeds = {};
    for (let i = 0; i < snapshots.length; i++) {
        const snap = snapshots[i];
        if (!snap.peers_json || snap.peers_json === "[]") continue;
        try {
            const peers = JSON.parse(snap.peers_json);
            for (const p of peers) {
                const key = p.ip;
                if (!peerSpeeds[key]) peerSpeeds[key] = { data: new Array(snapshots.length).fill(0), client: p.client, maxSpeed: 0 };
                peerSpeeds[key].data[i] = p.dl_speed || 0;
                if (p.dl_speed > peerSpeeds[key].maxSpeed) peerSpeeds[key].maxSpeed = p.dl_speed;
            }
        } catch(_) {}
    }

    // Top 8 peers by max DL speed
    const topPeers = Object.entries(peerSpeeds)
        .sort((a, b) => b[1].maxSpeed - a[1].maxSpeed)
        .slice(0, 8);

    const datasets = topPeers.map(([ip, info], idx) => ({
        label: incoIP(ip.split(":")[0]),
        data: info.data,
        borderColor: _tlPeerColors[idx % _tlPeerColors.length],
        backgroundColor: _tlPeerColors[idx % _tlPeerColors.length] + "33",
        borderWidth: 1, fill: true, tension: 0.2, pointRadius: 0,
    }));

    _tlPeerChart = new Chart(canvas, {
        type: "line",
        data: { labels, datasets },
        options: {
            responsive: true, maintainAspectRatio: false, animation: false,
            interaction: { mode: "index", intersect: false },
            plugins: {
                legend: { display: true, labels: { color: "#7a90a8", boxWidth: 10, font: { size: 10 } } },
                tooltip: {
                    mode: "index", intersect: false,
                    callbacks: { label: ctx => `${ctx.dataset.label}: ${formatBytes(ctx.raw)}/s` }
                },
            },
            scales: {
                x: { display: true, ticks: { color: "#7a90a8", maxTicksLimit: 6, maxRotation: 0, font: { size: 9 } }, grid: { display: false } },
                y: { display: true, min: 0, ticks: { color: "#7a90a8", callback: v => formatBytes(v) + "/s", font: { size: 9 } }, grid: { color: "#1a2233" }, stacked: true },
            },
            onClick: (evt, items) => {
                if (items.length > 0) {
                    const idx = items[0].index;
                    if (idx < snapshots.length) renderTimelinePeers(snapshots[idx], t0);
                }
            },
        },
    });
}

function renderTimelinePeers(snapshot, t0) {
    document.getElementById("tl-peer-time").textContent = `T+${formatDuration(snapshot.ts - t0)}`;
    const tbody = document.getElementById("tl-peer-tbody");
    if (!snapshot.peers_json || snapshot.peers_json === "[]") {
        tbody.innerHTML = '<tr><td colspan="5" class="empty">' + t("No peer data") + '</td></tr>';
        return;
    }
    try {
        const peers = JSON.parse(snapshot.peers_json);
        peers.sort((a, b) => (b.dl_speed || 0) - (a.dl_speed || 0));
        tbody.innerHTML = peers.map(p => {
            const prog = p.progress >= 1.0
                ? '<span style="color:#3fb950">100%</span>'
                : `${(p.progress * 100).toFixed(0)}%`;
            return `<tr>
                <td class="mono" style="font-size:10px">${esc(incoIP(p.ip))}</td>
                <td style="font-size:10px">${esc(p.client || "?")}</td>
                <td>${formatBytes(p.dl_speed || 0)}/s</td>
                <td>${prog}</td>
                <td style="color:#3fb950;font-size:10px">${esc(p.flags || "")}</td>
            </tr>`;
        }).join("");
    } catch(_) {
        tbody.innerHTML = '<tr><td colspan="5" class="empty">' + t("Parse error") + '</td></tr>';
    }
}

function renderTimelineEvents(events, t0) {
    const countEl = document.getElementById("tl-events-count");
    countEl.textContent = `(${events.length})`;
    const container = document.getElementById("tl-events-log");

    if (events.length === 0) {
        container.innerHTML = '<div class="empty">' + t("No events") + '</div>';
        return;
    }

    const iconMap = { added: "+", first_peer: "P", first_upload: "U", completed: "",
        uploader_injected: "\u21e8", injection_hit: "\u2605", announce: "A" };
    const hlEvents = new Set(["completed"]);

    container.innerHTML = events.map(ev => {
        const tPlus = formatDuration(ev.ts - t0);
        const isHl = hlEvents.has(ev.event);
        const icon = iconMap[ev.event] || "?";
        let detail = `${ev.peers}p ${ev.swarm_seeds}s/${ev.swarm_leechers}l`;
        if (ev.event === "completed" && ev.download_time > 0) detail = `${formatDuration(ev.download_time)}`;
        if (ev.event === "uploader_injected") detail = ev.uploader + " " + t("({n} peers)", { n: ev.injected_peers });
        if (ev.event === "announce") detail = `${ev.swarm_seeds}s/${ev.swarm_leechers}l`;
        return `<div class="tl-ev-row${isHl ? " hl" : ""}">
            <span class="tl-ev-t">${tPlus}</span>
            <span style="min-width:14px;text-align:center;font-size:10px">${icon}</span>
            <span class="tl-ev-txt"><strong>${esc(ev.event.replace(/_/g," "))}</strong> <span class="d">${esc(detail)}</span></span>
        </div>`;
    }).join("");
}

function formatDate(ts) {
    if (!ts || ts <= 0) return "-";
    const d = new Date(ts * 1000);
    return d.toLocaleDateString() + " " + d.toLocaleTimeString([], {hour:"2-digit", minute:"2-digit"});
}

/// "3 d ago" from a unix timestamp.
///
/// Computed here rather than read from `active_time`: that field is a
/// deliberate 0 inherited from 3.x, whose IPC status did not carry it, and
/// changing what it means on the wire would move it for every client reading
/// it. The panel already receives added_time, which is the fact this line
/// claims to show.
function _addedAgo(ts) {
    if (!ts) return "-";
    const age = Math.max(0, Math.floor(Date.now() / 1000) - ts);
    return formatDuration(age) + " " + t("ago");
}

function formatDuration(seconds) {
    if (!seconds || seconds <= 0) return "-";
    const h = Math.floor(seconds / 3600);
    const m = Math.floor((seconds % 3600) / 60);
    const s = Math.floor(seconds % 60);
    if (h > 0) return `${h}h ${m}m ${s}s`;
    if (m > 0) return `${m}m ${s}s`;
    return `${s}s`;
}

// The server's ratio, as is. It is computed in ONE place (`row::share_ratio`,
// qBittorrent's rule: against the data held when next to nothing was
// downloaded) and that value is the one the sort, the filters, the workflows
// and the qBittorrent API use. This used to recompute total_upload / data
// held on its own, and on 02/10/2026 a cross-seed read 3.2 in the table while
// everything else saw 0.
//
// 0 for a row that carries no ratio (a torrent_added push, before the next
// page lands): a torrent that was just added has uploaded nothing.
function displayRatio(d) {
    return typeof d.ratio === "number" ? d.ratio : 0;
}

// A torrent placed beside another one's files (same folder name, files it
// shares at the same size) reads and fetches only in its own folder: a file
// put back by hand in the folder it was asked for is never seen there.
function _renderIsolated(prefix, d) {
    const row = document.getElementById(prefix + "detail-isolated-row");
    const el = document.getElementById(prefix + "detail-isolated");
    if (!row || !el) return;
    if (!d.isolated_from) {
        row.style.display = "none";
        el.textContent = "";
        return;
    }
    row.style.display = "";
    el.innerHTML = `${esc(incoPath(d.isolated_from))}`
        + `<div class="detail-error-hint">${esc(window.t("Another torrent's files are there. Files this one is missing go in its Save Path."))}</div>`;
}

// One block of a detail panel, on its own: a block that throws is logged and
// the rest of the panel is still drawn. A single try around the whole panel
// let one bad shape (peer flags as a string, a piece count read as a bitfield)
// leave every field after it empty, twice, with nothing on screen to say so.
function _detailPart(name, draw) {
    try { draw(); } catch (e) { console.error("Detail panel, " + name + ":", e); }
}

async function refreshDetail() {
    if (!selectedTorrent) return;
    try {
        const q = selectedTorrentAgent && selectedTorrentAgent !== "local"
            ? `?agent=${encodeURIComponent(selectedTorrentAgent)}` : "";
        const d = await api(`/api/race/torrents/${selectedTorrent}${q}`);

        _detailAddedTime = d.added_time || 0;
        document.getElementById("detail-name").textContent = incoName(d);
        document.getElementById("detail-state").textContent = d.state === "checking_files" ? displayState(d).label : d.state;
        document.getElementById("detail-progress").textContent = _pctText(_barProgress(d)) + "%";
        _refreshContentWhileChecking(d, _activeDetailTab, selectedTorrent, "detail-content-body", "detail-content-summary", selectedTorrentAgent, "race");
        document.getElementById("detail-size").textContent = formatBytes(d.total_size);
        document.getElementById("detail-downloaded").textContent = formatBytes(d.total_download);
        document.getElementById("detail-uploaded").textContent = formatBytes(d.total_upload);
        document.getElementById("detail-ratio").textContent = displayRatio(d).toFixed(4);
        document.getElementById("detail-path").textContent = incoPath(d.save_path);
        _detailPart("isolated", () => _renderIsolated("", d));
        document.getElementById("detail-hash").textContent = d.info_hash;
        _detailPart("pieces", () => renderPieceMap(d.pieces_have, d.pieces_avail, "detail-pieces-canvas", "detail-pieces-info", "detail-pieces-card", d.pieces_total));
        document.getElementById("detail-dl-speed").textContent = formatSpeed(d.download_rate);
        document.getElementById("detail-ul-speed").textContent = formatSpeed(d.upload_rate);
        document.getElementById("detail-limits").textContent = _limitsText(d);
        const _dsl = document.getElementById("detail-share-limits");
        if (_dsl) _dsl.textContent = _shareLimitsText(d.share_limits);
        document.getElementById("detail-avg-dl").textContent = formatSpeed(d.avg_download_rate || 0);
        document.getElementById("detail-avg-ul").textContent = formatSpeed(d.avg_upload_rate || 0);
        document.getElementById("detail-peers-count").textContent = d.num_peers;
        document.getElementById("detail-seeds-count").textContent = d.num_seeds;
        document.getElementById("detail-swarm-seeds").textContent = d.swarm_seeds || 0;
        document.getElementById("detail-swarm-leechers").textContent = d.swarm_leechers || 0;
        document.getElementById("detail-dht-seeds").textContent = _dhtEstimateText(d.dht_swarm_seeds, d.dht_swarm_saturated);
        document.getElementById("detail-dht-leechers").textContent = _dhtEstimateText(d.dht_swarm_leechers, d.dht_swarm_saturated);
        document.getElementById("detail-pieces").textContent = d.num_pieces;
        document.getElementById("detail-piece-size").textContent = formatBytes(d.piece_length);
        document.getElementById("detail-active-time").textContent = _addedAgo(d.added_time);
        document.getElementById("detail-seeding-time").textContent = formatDuration(d.seeding_time);

        // Peers table
        _detailPart("peers", () => renderPeerRows("detail-peers-table", d.peers));

        // Trackers table. Skipped while the editor is open: redrawing the
        // list someone is editing is how an edit gets lost mid-typing.
        if (trackerEditorIsOpen()) return;
        _detailPart("trackers", () => {
            const ttbody = document.getElementById("detail-trackers-tbody");
            if (d.trackers && d.trackers.length > 0) {
                ttbody.innerHTML = d.trackers.map(trackerRowHtml).join("");
            } else {
                ttbody.innerHTML = '<tr><td colspan="5" class="empty">' + t("No trackers") + '</td></tr>';
            }
        });
    } catch (e) {
        console.error("Failed to refresh detail:", e);
    }
}

// ─── Tracker editing ────────────────────────────────────
//
// The trackers table refreshes on a timer, so it holds no controls: a button
// that moves under the pointer is worse than no button. Editing happens in a
// panel that suspends the refresh while it is open, and the whole list is sent
// at once -- add, remove and rename are all "edit the text and save".
//
// One URL per line, a blank line starts a new tier, which is the convention
// qBittorrent's editor uses. Tiers are tried in order, so this is not
// decoration: flattening them would change which tracker answers first.

// Announce timings come as seconds, never absolute stamps: rendering a
// server timestamp against the browser clock shows nonsense whenever the two
// disagree. -1 means the engine has no answer (never announced, or a tracker
// it has not reached yet) and reads as a dash, which is not the same claim as
// "0 seconds ago".
// One tracker row, for the race panel and the hoard panel alike.
//
// It was written twice, identically, which is how the two panels were expected
// to stay in step. They would not have: this row now has three states and an
// estimate, and a second copy is a second chance to keep reporting "Success"
// about a tracker nobody has spoken to.
// A peer's flags, as the engine sends them: a STRING, the way qBittorrent
// writes it -- "UFS" is three flags, not one.
//
// It used to be read as an array, so `.map` threw on the first connected peer
// and took the whole panel down with it: refreshHoardDetail dies at the peer
// table, and the tracker table right below it is never drawn. The panel then
// freezes on whatever it showed when it opened, which reads as "this torrent
// has never announced" while the torrent is announcing happily.
//
// Array.from accepts both shapes, so an older daemon sending an array still
// renders.
function peerFlags(p) {
    return Array.from(p.flags || "")
        .map(f => `<span class="peer-flag ${esc(f)}">${esc(f)}</span>`)
        .join("");
}

// ─── Peer tables (race and hoard detail panels) ─────────
//
// The same column system as the torrent tables (`TABLE_COLS`): click a header
// to sort, drag it to reorder, right-click to hide, grips to resize -- all kept
// per table. The list redraws on every refresh, so the order is applied at each
// draw, not once. A number column starts biggest first (the fastest peer is
// the one people look for), a text column from A.
const _peerSort = (() => { try { return JSON.parse(localStorage.getItem("hydra_peer_sort") || "{}"); } catch (_) { return {}; } })();
const _peerLast = {};
const _peerCollator = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });
const _peerKeys = {
    ip: p => p.ip || "",
    client: p => p.client || "",
    progress: p => p.progress || 0,
    dl: p => peerRate(p, "dl"),
    ul: p => peerRate(p, "ul"),
    downloaded: p => p.total_download || 0,
    uploaded: p => p.total_upload || 0,
    flags: p => p.flags || "",
};
const _peerText = new Set(["ip", "client", "flags"]);
const PEER_TABLES = ["detail-peers-table", "h-detail-peers-table"];

function sortPeers(th) {
    const tableId = th.closest("table").id;
    const col = th.dataset.col;
    const cur = _peerSort[tableId];
    _peerSort[tableId] = cur && cur.col === col
        ? { col, asc: !cur.asc }
        : { col, asc: _peerText.has(col) };
    localStorage.setItem("hydra_peer_sort", JSON.stringify(_peerSort));
    _rerenderTable(tableId);
}

function renderPeerHeader(tableId) {
    const sort = _peerSort[tableId] || {};
    renderTableHeader(tableId, sort.col, sort.asc);
}

function renderPeerRows(tableId, peers) {
    const table = document.getElementById(tableId);
    if (!table) return;
    _peerLast[tableId] = peers || [];
    const tbody = table.querySelector("tbody");
    if (!peers || !peers.length) {
        tbody.innerHTML = `<tr><td colspan="${_visibleCols(tableId).length}" class="empty">${esc(t("No peers connected"))}</td></tr>`;
        return;
    }
    let rows = peers;
    const sort = _peerSort[tableId];
    const key = sort && _peerKeys[sort.col];
    if (key) {
        const dir = sort.asc ? 1 : -1;
        rows = peers.slice().sort((a, b) => {
            const x = key(a), y = key(b);
            const c = typeof x === "number" ? x - y : _peerCollator.compare(x, y);
            // Ties keep a fixed order (address), or equal rows -- every peer at
            // 0 B/s -- would swap places on each refresh.
            return dir * c || _peerCollator.compare(a.ip || "", b.ip || "") || (a.port || 0) - (b.port || 0);
        });
    }
    tbody.innerHTML = rows.map(p => `<tr>${renderRowCells(tableId, p)}</tr>`).join("");
}

// Peer rates. The V4 engine publishes dl_rate / ul_rate; 3.x published
// down_speed / up_speed. Both are read, so the columns are filled whichever
// answers -- they were blank on the V4 and nobody saw it, because the flags
// crash above killed the table first.
function peerRate(p, dir) {
    const v = dir === "dl"
        ? (p.dl_rate !== undefined ? p.dl_rate : p.down_speed)
        : (p.ul_rate !== undefined ? p.ul_rate : p.up_speed);
    return v || 0;
}

function trackerErrorText(message, detail = false) {
    const raw = String(message || "");
    // Classify only the message, never credentials or tokens inside an URL.
    const safe = raw.replace(/(?:https?|udp):\/\/[^\s)]+/gi, "<url>");
    const original = safe.replace(/^<url>\)?\s*:?\s*/, "");
    // Tracker responses are diagnostic evidence, not our transport errors.
    // Detail views also retain transport wording, with URL credentials removed.
    if (detail || /(?:^|\bv[46]:\s*)tracker:/i.test(original)) return t(original);
    if (/timed? out|timeout/i.test(safe)) return t("Timed out: the tracker did not respond in time.");
    if (/dns error|has no address|name or service not known/i.test(safe)) return t("DNS error: the tracker address could not be resolved.");
    if (/no route to host|network is unreachable/i.test(safe)) return t("Network unreachable: check this engine's connection.");
    if (/connection refused/i.test(safe)) return t("Connection refused by the tracker.");
    return t(original);
}

function trackerRowHtml(tr) {
    let domain = tr.url;
    try { domain = new URL(tr.url).hostname; } catch (_) {}
    const ep = (tr.endpoints && tr.endpoints[0]) || {};
    // Fall back to the old two-state reading for a daemon that predates
    // `status`: no error meant OK there, and pretending otherwise would make
    // every row of an older node say "not announced yet".
    const status = ep.status || ((ep.last_error && ep.last_error !== "Success") ? "error" : "ok");
    // Through t(): the one message Hydranos writes itself (a UDP tracker not
    // announced behind a proxy) reads in the operator's language; a tracker's
    // own words have no translation and come back unchanged.
    const rawMsg = ep.message || ep.last_error || "";
    const msg = rawMsg ? trackerErrorText(rawMsg, true) : "";
    const nextAnn = ep.next_announce !== undefined ? ep.next_announce : -1;
    const lastAnn = ep.last_announce !== undefined ? ep.last_announce : -1;
    const etaMax = ep.next_announce_eta_max !== undefined ? ep.next_announce_eta_max : -1;
    const seeds = ep.scrape_complete !== undefined ? ep.scrape_complete : -1;
    const leechers = ep.scrape_incomplete !== undefined ? ep.scrape_incomplete : -1;

    // "Not announced yet" is its own state, drawn in the muted style: it is
    // not an error -- nothing has gone wrong -- and it is not a success.
    const statusHtml =
        status === "error"
            ? `<span class="tracker-err" title="${esc(incoMsg(msg))}">${esc(incoMsg(msg).substring(0, 60) || t("error"))}</span>`
        : status === "never"
            ? `<span class="tracker-pending" title="${esc(t("Hydranos has not announced this torrent to the tracker yet. At startup the catalogue joins the announce queue in slices, so this clears on its own."))}">${esc(t("not announced yet"))}</span>`
            : `<span class="tracker-ok">${esc(incoMsg(msg) || "OK")}</span>`;

    const nextStr =
        nextAnn > 0 ? fmtCountdown(nextAnn)
        : nextAnn === 0 ? t("now")
        // No deadline and no announce: it is queued. Say roughly how long the
        // queue is rather than a dash, which reads as "never".
        : etaMax > 0 ? `~${fmtCountdown(etaMax)} ${t("max")}`
        : etaMax === 0 && status === "never" ? t("any moment")
        : "-";
    const nextTitle = (nextAnn <= 0 && etaMax >= 0)
        ? ` title="${esc(t("Estimated from the announce queue, not scheduled yet: an upper bound for the whole queue, not a time for this torrent."))}"`
        : "";

    const scrapeStr = seeds >= 0 ? `${seeds}s/${leechers}l` : "";
    // The tooltip is the announce URL, passkey included: both are masked.
    return `<tr><td class="mono" title="${esc(incoAnnounce(tr.url))}">${esc(incoTracker(domain))}</td>`
        + `<td>${statusHtml}</td>`
        + `<td class="mono">${formatAgo(lastAnn)}</td>`
        + `<td class="mono"${nextTitle}>${esc(nextStr)}</td>`
        + `<td class="mono">${scrapeStr}</td></tr>`;
}

// Seconds as the trackers table writes them: minutes and seconds under an
// hour, hours and minutes above it. An hour-long queue printed as "6012m11s"
// is a number nobody reads.
function fmtCountdown(secs) {
    if (secs < 60) return `${secs}s`;
    if (secs < 3600) return `${Math.floor(secs / 60)}m${secs % 60}s`;
    return `${Math.floor(secs / 3600)}h${String(Math.floor((secs % 3600) / 60)).padStart(2, "0")}m`;
}

function formatAgo(secs) {
    if (secs === undefined || secs === null || secs < 0) return "-";
    if (secs < 60) return secs + "s " + t("ago");
    if (secs < 3600) return Math.floor(secs / 60) + "m " + t("ago");
    if (secs < 86400) return Math.floor(secs / 3600) + "h " + t("ago");
    return Math.floor(secs / 86400) + "d " + t("ago");
}

let _trkEditHash = null;
let _trkEditEngine = null;
let _trkEditAgent = null;

function trackersToText(tiers) {
    return (tiers || []).map(tier => (tier || []).join("\n")).join("\n\n");
}

function textToTiers(text) {
    const tiers = [];
    let cur = [];
    for (const rawLine of String(text).split("\n")) {
        const line = rawLine.trim();
        if (!line) {
            if (cur.length) { tiers.push(cur); cur = []; }
            continue;
        }
        cur.push(line);
    }
    if (cur.length) tiers.push(cur);
    return tiers;
}

async function openTrackerEditor(infoHash, agent) {
    _trkEditHash = infoHash;
    _trkEditAgent = agent || "local";
    const box = document.getElementById("trk-edit-modal");
    const ta = document.getElementById("trk-edit-text");
    const out = document.getElementById("trk-edit-result");
    out.textContent = "";
    out.className = "trk-edit-msg";
    ta.value = t("Loading...");
    ta.disabled = true;
    box.style.display = "flex";
    try {
        const q = agent && agent !== "local" ? `?agent=${encodeURIComponent(agent)}` : "";
        const res = await api(`/api/torrents/${infoHash}/trackers${q}`);
        _trkEditEngine = res.engine || "";
        ta.value = trackersToText(res.trackers);
        ta.disabled = false;
        ta.focus();
        const eng = document.getElementById("trk-edit-engine");
        if (eng) eng.textContent = _trkEditEngine ? t("Engine") + ": " + _trkEditEngine : "";
        renderPeerIdState(res, "trk-peerid-state");
    } catch (e) {
        ta.value = "";
        ta.disabled = true;
        out.textContent = t("Could not read the tracker list") + ": " + e.message;
        out.className = "trk-edit-msg error";
    }
}

function closeTrackerEditor() {
    document.getElementById("trk-edit-modal").style.display = "none";
    _trkEditHash = null;
}

// The editor is open = the detail refresh must not redraw underneath it.
function trackerEditorIsOpen() {
    const box = document.getElementById("trk-edit-modal");
    return !!box && box.style.display === "flex";
}

async function saveTrackerEditor() {
    if (!_trkEditHash) return;
    const out = document.getElementById("trk-edit-result");
    const tiers = textToTiers(document.getElementById("trk-edit-text").value);
    out.className = "trk-edit-msg";
    out.textContent = t("Saving...");
    try {
        const q = _trkEditAgent && _trkEditAgent !== "local" ? `?agent=${encodeURIComponent(_trkEditAgent)}` : "";
        const res = await api(`/api/torrents/${encodeURIComponent(_trkEditHash)}/trackers${q}`, {
            method: "POST",
            body: JSON.stringify({ op: "set", tiers }),
        });
        if (res.changed === false) {
            out.textContent = t("No change to save.");
            return;
        }
        const n = (res.trackers || []).reduce((a, tr) => a + tr.length, 0);
        // Say what actually happened, including the part that is not obvious:
        // the change is live now AND written to the stored .torrent.
        out.textContent = t("Saved. Announcing to") + " " + n + " " + t("tracker(s) from the next announce, and kept across restarts.");
        closeTrackerEditor();
        if (typeof refreshDetail === "function") refreshDetail();
    } catch (e) {
        out.textContent = e.message;
        out.className = "trk-edit-msg error";
    }
}

// ─── Hoard stats ────────────────────────────────────────

function setHoardStateFilter(el, value) {
    _hoardStateFilter = value;
    _hoardCheckSub = "";
    document.querySelectorAll(".chip-state").forEach(c => c.classList.toggle("active", c === el));
    _paintCheckPills();
    // The filter is applied by the server now: refetch instead of
    // re-filtering a page that only holds the previous selection.
    fetchHoardPage(true);
}

// The halves of the Checking chip, shown beside the chips only while it is
// selected: thousands of torrents queued behind two that read the disk all
// said "Checking" alike.
function setHoardCheckSub(el, value) {
    _hoardCheckSub = value;
    _paintCheckPills();
    fetchHoardPage(true);
}
function _paintCheckPills() {
    const box = document.getElementById("hoard-check-pills");
    if (!box) return;
    box.hidden = _hoardStateFilter !== "checking_files";
    box.querySelectorAll(".chip-check").forEach(c => {
        c.classList.toggle("active", c.dataset.check === _hoardCheckSub);
    });
}

function setHoardCatFilter(el, value, negative) {
    _toggleFacet(_hoardCatInc, _hoardCatExc, value, !!negative);
    _paintChips(".chip-cat", "cat", _hoardCatInc, _hoardCatExc);
    // The filter is applied by the server now: refetch instead of
    // re-filtering a page that only holds the previous selection.
    fetchHoardPage(true);
}

function setHoardTrackerFilter(el, value, negative) {
    _toggleFacet(_hoardTrackerInc, _hoardTrackerExc, value, !!negative);
    _paintChips(".chip-tracker", "tracker", _hoardTrackerInc, _hoardTrackerExc);
    // The filter is applied by the server now: refetch instead of
    // re-filtering a page that only holds the previous selection.
    fetchHoardPage(true);
}

function setHoardTagFilter(el, value, negative) {
    _toggleFacet(_hoardTagInc, _hoardTagExc, value, !!negative);
    _paintChips(".chip-tag", "tag", _hoardTagInc, _hoardTagExc);
    // The filter is applied by the server now: refetch instead of
    // re-filtering a page that only holds the previous selection.
    fetchHoardPage(true);
}

function setHoardErrFilter(el, value, negative) {
    _toggleFacet(_hoardErrInc, _hoardErrExc, value, !!negative);
    _paintChips(".chip-err", "err", _hoardErrInc, _hoardErrExc);
    fetchHoardPage(true);
}

// What each class MEANS, in the operator's terms. The server sends stable keys
// ("dead"), never prose, so this is the only place the wording lives.
const ERR_CLASS_LABEL = {
    dead: "Dead on the tracker",
    auth: "Bad passkey",
    throttled: "Rate-limited",
    unreachable: "Tracker unreachable",
    other: "Other error",
};
const ERR_CLASS_HINT = {
    dead: "The tracker does not know this torrent any more. It will never announce again -- these are the ones to delete.",
    auth: "The tracker refused the credentials. Fixing the passkey clears every torrent on that tracker at once.",
    throttled: "A quota or a rate limit. Transient: nothing to do but wait.",
    unreachable: "DNS, routing or a timeout. The tracker is down, not the torrent.",
    other: "Not recognised as any of the above.",
};
// Worst first, so the chip that calls for a gesture is the one under the cursor.
const ERR_CLASS_ORDER = ["dead", "auth", "throttled", "unreachable", "other"];

// The client's copy of `errclass::classify`, kept in step with it by hand --
// the same arrangement the hoard filter and sort already live under, and for
// the same reason: the row carries the MESSAGE, never the class. The row shape
// is a frozen 3.x contract (see `the_key_set_matches_a_live_3x_row`), so a
// derived field cannot be added to it just to save this function.
//
// Only the page in hand is ever classified here. The chip COUNTS come from the
// server, over the whole library.
const _ERR_CLASS_RULES = [
    ["auth", ["passkey", "unauthorized", "authentication", "invalid user", " 401", " 403"]],
    ["dead", ["not registered", "unregistered", "introuvable", "not found", "has been deleted", "inactif"]],
    ["throttled", ["429", "too many requests", "peers on this torrent", "unsatisfied", "rate limit", "slow down"]],
    ["unreachable", ["timed out", "timeout", "unreachable", "dns error", "connect error", "connection refused", "no route", "client error (connect)"]],
];

function _errClassOf(msg) {
    if (!msg || !msg.trim()) return "";
    // Both stacks are in one string, as `v4: ... | v6: ...`, and they disagree
    // often enough to matter. The most actionable half decides.
    let best = "other";
    for (const part of msg.split(" | ")) {
        const s = part.toLowerCase();
        for (const [cls, needles] of _ERR_CLASS_RULES) {
            if (needles.some(n => s.includes(n))) {
                // `dead` only from what the tracker itself said in this half.
                const said = part.replace(/^v[46]: /, "").startsWith("tracker: ");
                const got = cls === "dead" && !said ? "unreachable" : cls;
                if (ERR_CLASS_ORDER.indexOf(got) < ERR_CLASS_ORDER.indexOf(best)) best = got;
                break;
            }
        }
    }
    return best;
}

// --- Tags context-menu editor (hoard-only, multi-select) ---
async function _showTagPicker(ev) {
    if (ev) ev.stopPropagation();
    const anchor = ev && ev.currentTarget;
    const hoardOnly = [..._selected.entries()].filter(([, v]) => _selMode(v) === "hoard");
    const n = _selAll ? _selCount() : hoardOnly.length;
    if (n === 0) return;
    const seq = _selSeq;
    let known = [];
    try { known = await api("/api/tags"); } catch (e) { known = []; }
    if (seq !== _selSeq) return;
    // The ticks show the first row's tags; over a filter there is no first row.
    const firstRow = _selAll ? null : _hoardAllTorrents.find(t => t.info_hash === _selHash(hoardOnly[0][1]));
    const cur = new Set((firstRow && firstRow.tags) || []);
    const esch = s => String(s).replace(/[&<>"']/g, ch => ({"&":"&amp;","<":"&lt;",">":"&gt;","\"":"&quot;","'":"&#39;"}[ch]));
    const rows = known.map(t => {
        const jsT = String(t).replace(/\\/g, "\\\\").replace(/'/g, "\\'");
        const on = cur.has(t);
        return `<div class="ctx-item" data-tag="${esch(t)}" data-on="${on ? "false" : "true"}" data-on-click="_toggleTagSelected(this.dataset.tag, this.dataset.on === 'true')">${on ? "✓ " : " "}${esch(t)}</div>`;
    }).join("");
    const label = tp(n, "Edit tags, {n} torrent", "Edit tags, {n} torrents");
    _openCtxSubmenu(
        `<div class="ctx-label">${label}</div>` +
        `<div class="ctx-separator"></div>` +
        `<div style="padding:6px 10px"><input type="text" id="ctx-new-tag" placeholder="${t("new tag + Enter")}" style="width:100%" data-on-click="event.stopPropagation()" data-on-keydown="_newTagKey(event)"></div>` +
        `<div class="ctx-separator"></div>` +
        `<div class="ctx-scroll">${rows || '<div class="ctx-item" style="opacity:.6">' + t("No tags yet") + '</div>'}</div>`, anchor);
}

async function _applyTagOp(tags, op) {
    const explicit = !_selAll;
    const hashes = [..._selected.values()].filter(v => _selMode(v) === "hoard").map(v => _selHash(v));
    const j = await _runSelection("tags", { tags, op }, t("Edit tags"));
    if (!j) return;
    if (explicit && !j.failed) {
        for (const hash of hashes) {
            const row = _hoardAllTorrents.find(x => x.info_hash === hash);
            if (!row) continue;
            const set = new Set(row.tags || []);
            if (op === "add") tags.forEach(x => set.add(x));
            else tags.forEach(x => set.delete(x));
            row.tags = [...set];
        }
        renderHoardTable();
        _renderHoardCounts();
    } else {
        fetchHoardPage(true);
    }
}

function _toggleTagSelected(tag, add) {
    _applyTagOp([tag], add ? "add" : "remove").then(() => _showTagPicker(null));
}

function _addNewTagSelected() {
    const el = document.getElementById("ctx-new-tag");
    const val = ((el && el.value) || "").trim();
    if (!val) return;
    _applyTagOp([val], "add").then(() => _showTagPicker(null));
}

function sortHoard(th) {
    const col = th.dataset.col;
    if (_hoardSortCol === col) {
        _hoardSortAsc = !_hoardSortAsc;
    } else {
        _hoardSortCol = col;
        _hoardSortAsc = true;
    }
    localStorage.setItem("hydra_hoard_sort_col", _hoardSortCol);
    localStorage.setItem("hydra_hoard_sort_asc", _hoardSortAsc ? "1" : "0");
    document.querySelectorAll("#hoard-table thead th").forEach(h => {
        h.classList.remove("sort-asc", "sort-desc");
    });
    th.classList.add(_hoardSortAsc ? "sort-asc" : "sort-desc");
    // Sorting is a server question now: the page in hand is the top 500 of the
    // PREVIOUS order, so re-sorting it locally would just reorder those 500 and
    // silently claim to have sorted the library.
    fetchHoardPage(true);
}

// Comparator for the hoard table. The tie-break used to be a localeCompare on
// the info_hash, which is the expensive path taken by nearly EVERY comparison
// as soon as the sorted column holds mostly equal values (upload_rate and
// peers are 0 on most rows): hashes are lowercase hex, so plain string order
// is the same order for free.
const _hoardCollator = new Intl.Collator();
// Columns where null means "never measured": those rows sort last in both
// directions, as the server orders them (`unmeasured_key`). Reading null as 0
// would re-sort the page the server sent and put them among the zeros.
const _HOARD_NULL_LAST = new Set(["external_links", "link_count", "links_checked_at"]);
function _hoardCmp(col, asc) {
    const nullLast = _HOARD_NULL_LAST.has(col);
    return (a, b) => {
        if (nullLast) {
            const na = typeof a[col] !== "number", nb = typeof b[col] !== "number";
            if (na !== nb) return na ? 1 : -1;
        }
        const va = a[col] ?? 0, vb = b[col] ?? 0;
        if (typeof va === "string") {
            const cmp = _hoardCollator.compare(va, vb);
            if (cmp !== 0) return asc ? cmp : -cmp;
        } else {
            const diff = asc ? va - vb : vb - va;
            if (diff !== 0) return diff;
        }
        const ha = a.info_hash || "", hb = b.info_hash || "";
        return ha < hb ? -1 : ha > hb ? 1 : 0;
    };
}

// The k best rows, in order, without ordering the other N-k. Bounded max-heap:
// heap[0] is the worst row kept so far, so a losing row is rejected in one
// comparison and the pass is O(N log k) instead of O(N log N).
//
// Why it matters: stats_snapshot re-renders the table about once a second, and
// fully sorting the hoard to paint 500 rows cost 130ms (added_time) to 360ms
// (upload_rate) at 196k torrents. That stall lands on the frame boundary,
// which is what made hover, the cursor shape and clicks lag about a second
// behind the mouse. Output is identical to the sort it replaces.
function _topKSorted(rows, k, cmp) {
    const n = rows.length;
    if (n <= k) return rows.slice().sort(cmp);
    const heap = rows.slice(0, k);
    for (let i = (k >> 1) - 1; i >= 0; i--) _heapSiftDown(heap, i, k, cmp);
    for (let i = k; i < n; i++) {
        if (cmp(rows[i], heap[0]) < 0) { heap[0] = rows[i]; _heapSiftDown(heap, 0, k, cmp); }
    }
    return heap.sort(cmp);
}

function _heapSiftDown(h, i, n, cmp) {
    for (;;) {
        const l = 2 * i + 1, r = l + 1;
        let worst = i;
        if (l < n && cmp(h[l], h[worst]) > 0) worst = l;
        if (r < n && cmp(h[r], h[worst]) > 0) worst = r;
        if (worst === i) return;
        const tmp = h[i]; h[i] = h[worst]; h[worst] = tmp;
        i = worst;
    }
}

// Totals as the SERVER counted them, over the whole library rather than over
// the page in hand. Without these the footer would report "500 / 500", because
// the client can only count what it was sent.
let _hoardServerTotal = 0;
let _hoardServerFiltered = 0;
let _hoardFacets = null;
let _hoardPageSeq = 0;
// Highest sequence number whose answer has been rendered.
let _hoardPageApplied = 0;
let _hoardPageBusy = false;

// Ask the server for the rows the current sort and filters select.
//
// The filtering and sorting happen next to the data; what comes back is already
// the page to draw. renderHoardTable() still runs its own filter and sort over
// those rows, which is a no-op on an already-filtered, already-sorted 500 -- it
// is left in place so a stale page never renders rows that no longer match.
// How long a page stays good enough for a background refresh to be skipped.
// Row figures move over SSE (stats_snapshot) and adds/removes arrive as their
// own events, so re-running a 300k scan on every poll bought nothing and kept
// the server scanning continuously.
// A list whose membership or order follows numbers that move every second
// (a state filter, or a sort on a rate) is asked for again quickly, so rows
// enter and leave when they should instead of up to 20 s late. Any other list
// only changes through add/remove events, so it can wait. The stream asks for
// a page sooner when a torrent crosses the line (_hoardJoins/_hoardLeaves).
const HOARD_REFRESH_MS = 20000;
const HOARD_REFRESH_LIVE_MS = 5000;
const _HOARD_LIVE_SORTS = new Set(["upload_rate", "download_rate", "num_peers", "ratio",
    "total_upload", "total_download", "progress", "eta", "state", "uploaded", "downloaded"]);
function _hoardRefreshMs() {
    return (_hoardEngine || _hoardStateFilter || _HOARD_LIVE_SORTS.has(_hoardSortCol))
        ? HOARD_REFRESH_LIVE_MS : HOARD_REFRESH_MS;
}
let _hoardInFlightQuery = "";
let _hoardLastFetchAt = 0;

function _hoardPageQuery() {
    const q = new URLSearchParams();
    q.set("limit", String(HOARD_RENDER_LIMIT));
    q.set("facets", "1");
    q.set("sort", _hoardSortCol);
    q.set("order", _hoardSortAsc ? "asc" : "desc");
    _hoardFilterParams(q);
    return q.toString();
}

// The list's filter parameters, and only those: the page adds its paging and
// sorting, a Ctrl+A selection keeps exactly this. One definition for both, so
// the set acted on is the set shown.
// Keep routing identifiers intact; show the names chosen by the operator.
function _locationLabel(agent) {
    return agent && agent.startsWith("local-") ? agent.slice(6) : (agent || "local");
}
let _hoardEngine = "";
let _hoardEngineList = [];
function _renderEngineTabs(engines) {
    _hoardEngineList = (engines || []).filter(e => e.role === "hoard");
    const box = document.getElementById("hoard-engine-tabs");
    if (!box) return;
    if (_hoardEngine && !_hoardEngineList.some(e => e.id === _hoardEngine)) _selectHoardEngine("");
    const choices = [{id:"", label:t("All")}, ..._hoardEngineList.map(e => ({id:e.id, label:e.id}))];
    const html = choices.map(e => `<button class="btn-small${e.id === _hoardEngine ? " btn-accent" : ""}" role="tab" aria-selected="${e.id === _hoardEngine}" data-engine="${esc(e.id)}" data-on-click="_selectHoardEngine(this.dataset.engine)">${esc(e.label)}</button>`).join(" ");
    // Compared with what was last written, not with what the page holds:
    // inline-handlers.js takes the data-on-* attributes off.
    if (box._tabsHtml !== html) { box.innerHTML = html; box._tabsHtml = html; }
    _paintHoardStrip();
}
function _selectHoardEngine(id) {
    if (id && !_hoardEngineList.some(e => e.id === id)) return;
    _hoardEngine = id;
    _clearSelection();
    closeHoardDetail();
    _hoardPageSeq++;
    _hoardPageApplied = _hoardPageSeq;
    _hoardAllTorrents = [];
    _renderEngineTabs(_hoardEngineList);
    renderHoardTable();
    fetchHoardPage(true);
}

function _hoardFilterParams(q) {
    if (_hoardEngine) q.set("local_engine", _hoardEngine);
    const search = document.getElementById("hoard-search")?.value || "";
    if (search) {
        q.set("search", search);
        if (document.getElementById("hoard-search-files")?.checked) q.set("search_files", "1");
    }
    if (_hoardCatInc.length) q.set("category", _hoardCatInc.join(","));
    if (_hoardCatExc.length) q.set("category_not", _hoardCatExc.join(","));
    if (_hoardTagInc.length) q.set("tag", _hoardTagInc.join(","));
    if (_hoardTagExc.length) q.set("tag_not", _hoardTagExc.join(","));
    if (_hoardTrackerInc.length) q.set("tracker", _hoardTrackerInc.join(","));
    if (_hoardTrackerExc.length) q.set("tracker_not", _hoardTrackerExc.join(","));
    if (_hoardErrInc.length) q.set("error_class", _hoardErrInc.join(","));
    if (_hoardErrExc.length) q.set("error_class_not", _hoardErrExc.join(","));
    if (_hoardStateFilter) {
        q.set("state", (_hoardStateFilter === "checking_files" && _hoardCheckSub) || _hoardStateFilter);
    }
    return q;
}

function _hoardFilterQuery() {
    return _hoardFilterParams(new URLSearchParams()).toString();
}

async function fetchHoardPage(force) {
    const qs = _hoardPageQuery();
    // A Ctrl+A means the filter it was typed on. Once the filter changes, it
    // would silently mean a different set: drop it instead.
    if (_selAll && _selAll.filter !== _hoardFilterQuery()) {
        _selSeq++;
        _selAll = null;
        _updateRowHighlights();
    }
    // Never ask twice for the SAME thing at once. Two entry points fire at
    // startup and both force; without this they raced each other for the
    // store and each took twice as long as one would have.
    if (_hoardPageBusy && qs === _hoardInFlightQuery) return;
    if (_hoardPageBusy && !force) return;
    // Background refreshes are rate limited; anything the user did is not.
    if (!force && Date.now() - _hoardLastFetchAt < _hoardRefreshMs()) return;

    _hoardPageBusy = true;
    _hoardInFlightQuery = qs;
    try {
        await _fetchHoardPageInner(qs);
    } finally {
        _hoardPageBusy = false;
        _hoardInFlightQuery = "";
        _hoardLastFetchAt = Date.now();
    }
}

async function _fetchHoardPageInner(qs) {
    const seq = ++_hoardPageSeq;
    let d;
    try { d = await api("/api/hoard/page?" + qs); } catch (e) { return; }
    // Drop an answer only if a NEWER one has already been applied. Comparing
    // against the latest request INSTEAD starved the list completely: the
    // request takes about a second, poll() starts another before it lands, so
    // every response found a newer one in flight and discarded itself.
    if (!d || seq <= _hoardPageApplied) return;
    _hoardPageApplied = seq;
    // The search this page answers. renderHoardTable() refilters with THIS,
    // not with what the box says now: the stats refresh redraws the table every
    // second, and filtering the previous page with half a new word showed 41
    // rows out of 500 while the real answer (85 000) was still on its way.
    _hoardAppliedSearch = (new URLSearchParams(qs).get("search") || "").toLowerCase();
    _hoardServerTotal = d.total || 0;
    _hoardServerFiltered = d.filtered || 0;
    if (d.facets) _hoardFacets = d.facets;
    const rows = Array.isArray(d.rows) ? d.rows : [];
    // The server chose these rows for the current filter. Between pages the
    // figures move over SSE; a row must not leave on its own because its rate
    // touched 0 for a tick, it leaves with the next page.
    for (const r of rows) r._pg = true;
    _hoardAllTorrents = rows;
    _hydMap = null;
    // Chips and rows in the same frame. The chips used to follow a pins round
    // trip later, and the table jumped by their change in height 35 ms after
    // the rows had landed.
    try { _renderHoardCounts(); } catch (_) {}
    _refreshHoardPins().then(() => { try { _renderHoardCounts(); } catch (_) {} });
    renderHoardTable();
    const tb = document.getElementById("hoard-tbody");
    if (tb) {
        tb.classList.remove("pending");
        // Restart the fade-in: the class has to come off for a frame first.
        tb.classList.remove("fresh"); void tb.offsetWidth; tb.classList.add("fresh");
    }
}

// Debounced, for the search box: one request per pause, not one per keystroke.
let _hoardPageTimer = null;
let _hoardAppliedSearch = "";
function scheduleHoardPage(delay) {
    // The rows on screen stop being the answer the moment the query changes:
    // dim them until the new page lands, so the wait reads as a wait.
    document.getElementById("hoard-tbody")?.classList.add("pending");
    if (_hoardPageTimer) clearTimeout(_hoardPageTimer);
    _hoardPageTimer = setTimeout(() => { _hoardPageTimer = null; fetchHoardPage(true); }, delay || 0);
}

function renderHoardTable() {
    const search = _hoardAppliedSearch;

    const filtered = _hoardAllTorrents.filter(t => _hoardMatches(t, search, null));

    // Keep the filtered set around: only HOARD_RENDER_LIMIT rows are rendered,
    // so Ctrl+A cannot read the selection universe off the DOM. Its consumers
    // (_selectAllFiltered, the bulk-filter path) read it as a set and never as
    // an order, which is what lets the sort below be a top-K.
    _hoardFiltered = filtered;
    const visible = _topKSorted(filtered, HOARD_RENDER_LIMIT, _hoardCmp(_hoardSortCol, _hoardSortAsc));
    const countEl = document.getElementById("hoard-filter-count");
    if (countEl) {
        // Counted by the server over the whole library. `filtered` here only
        // ever describes the page in hand, so reporting it would say "500 / 500"
        // on a 300k library.
        const matched = _hoardServerFiltered || filtered.length;
        const total = _hoardServerTotal || _hoardAllTorrents.length;
        if (matched > HOARD_RENDER_LIMIT)
            // No "(N total)" tail: the line has to fit beside the search box
            // and the state chips on a laptop screen, and the total is already
            // on the "All" chip.
            countEl.textContent = `${fmtInt(Math.min(visible.length, HOARD_RENDER_LIMIT))} / ${fmtInt(matched)}`;
        else
            countEl.textContent = `${fmtInt(matched)} / ${fmtInt(total)}`;
    }

    const tbody = document.getElementById("hoard-tbody");
    if (!visible.length) {
        // "None" and "not asked yet" are different answers, and saying the
        // first while the first page is still in flight reads as an empty
        // library for as long as the request takes.
        const msg = _hoardPageApplied === 0 ? t("Loading…") : t("No hoard torrents");
        tbody.innerHTML = `<tr><td colspan="${_visibleCols("hoard-table").length}" class="empty">${msg}</td></tr>`;
        return;
    }
    _patchRows(tbody, visible, "hoard", "hoard-table");
    _updateRowHighlights();
}

// The chips a facet family should draw: what the server counted, plus
// whatever is currently SELECTED.
//
// The chips used to be drawn from the server facets alone, and the facets only
// count what matches. Delete the last torrent of the tracker you were filtering
// on and its chip vanishes while the filter stays set: the list goes empty and
// the only control that could turn it off is no longer on the page. The way out
// was a browser refresh, which is the UI admitting it has no way back.
//
// Meta keys (__none__) are drawn by their own branch below and are kept out of
// this list.
// Alphabetical as a person reads it: "animes" between "ABNormal" and
// "Comics", not after every capitalised name as a bare `.sort()` puts it.
const _facetCollator = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });
function _facetKeys(counts, inc, exc, metas, seen) {
    const out = Object.keys(counts);
    for (const k of inc.concat(exc).concat(seen ? [...seen] : [])) {
        if (!metas.includes(k) && !out.includes(k)) out.push(k);
    }
    if (seen) for (const k of Object.keys(counts)) seen.add(k);
    return out.filter(k => !metas.includes(k)).sort(_facetCollator.compare);
}

// Every chip a family has shown since the page loaded. A search narrows the
// counts, and a chip whose count fell to zero used to disappear -- the facet
// rows got shorter and the whole table jumped up under the cursor. It stays,
// struck through at 0, IN ITS PLACE: the order never changes, because people
// learn where their filters are and reach for them without reading.
const _hoardSeenChips = { cat: new Set(), tracker: new Set(), tag: new Set(), err: new Set(),
                          uncat: false, notracker: false, untagged: false };

// The widest count each chip has shown since the page loaded. Faceted counts
// shrink as the filters narrow them: a chip going from "1,092,450" to "12" got
// 40 px narrower, every chip after it slid left, the row could wrap another
// way, and the chip under the cursor was no longer the one aimed at. The count
// keeps the width of its widest value (drawn invisibly by CSS from data-w), so
// a chip only ever grows, and only the first time it meets a bigger number.
const _chipCountMax = new Map();
/// A fraction 0..1 as a percentage with one decimal, never rounded UP to
/// 100.0: a torrent missing one piece in 2 000 (99.95 %) read "100.0%" and sat
/// in Downloading with no way to tell why. Rounded down, as qBittorrent does.
function _pctText(p) {
    const v = Number(p) || 0;
    if (v >= 1) return "100.0";
    return (Math.floor(Math.max(0, v) * 1000) / 10).toFixed(1);
}

// What the Progress bar shows. Under a check the bar follows the check, so it
// climbs with the pieces verified instead of sitting at the 100% the torrent
// holds; a check still waiting for the disk has verified nothing yet.
function _barProgress(t) {
    if (t.state === "checking_files") {
        if (t.check_queued) return 0;
        if (typeof t.checking_progress === "number") return t.checking_progress;
    }
    return t.progress;
}

// The Content tab shows how far a check has read each file, so while the
// torrent is under a check it is fetched again with every detail refresh, and
// once more after the check ends to go back to what the files hold.
let _contentWasChecking = false;
function _refreshContentWhileChecking(d, tab, hash, bodyId, summaryId, agent, mode) {
    const checking = d.state === "checking_files";
    const again = checking || _contentWasChecking;
    _contentWasChecking = checking;
    if (again && tab === "content" && hash) {
        loadTorrentContent(hash, bodyId, summaryId, agent, mode, true);
    }
}

function _chipCount(key, n) {
    const v = Number(n) || 0;
    const prev = _chipCountMax.get(key);
    if (prev === undefined || v > prev) _chipCountMax.set(key, v);
    return `<span class="chip-count" data-w="${fmtInt(_chipCountMax.get(key))}">${fmtInt(n)}</span>`;
}

document.querySelectorAll(".facet-group .facet-label").forEach(button => {
    const key = "hydra_fold_" + button.parentElement.id;
    function setFolded(folded) {
        button.setAttribute("aria-expanded", String(!folded));
    }
    setFolded(localStorage.getItem(key) === "1");
    button.addEventListener("click", () => {
        const folded = button.getAttribute("aria-expanded") === "true";
        setFolded(folded);
        localStorage.setItem(key, folded ? "1" : "0");
    });
});

/// Fold the facet families away on a phone.
///
/// They come to two screens of chips before the first torrent. The state lives
/// on the container class, and the button always carries the number of active
/// filters: a folded panel must never be able to hide that something is
/// filtering the list -- that is the dead end `resetHoardFilters` exists for.
function toggleHoardFacets() {
    const box = document.getElementById("hoard-facets");
    if (!box) return;
    box.classList.toggle("open");
    _syncHoardFacetsToggle();
}

function _syncHoardFacetsToggle() {
    const btn = document.getElementById("hoard-facets-toggle");
    const box = document.getElementById("hoard-facets");
    if (!btn || !box) return;
    const n = _hoardActiveFilters();
    const open = box.classList.contains("open");
    // `t` comes from i18n.js. This runs inside the facet render, so if the
    // shorthand is not up yet a throw here would take the whole facet panel
    // down with it -- the label is worth less than the chips.
    const label = (typeof t === "function") ? t("Filters") : "Filters";
    btn.textContent = (open ? "\u25BE " : "\u25B8 ") + label + (n ? " (" + n + ")" : "");
    btn.classList.toggle("has-filters", n > 0);
}

/// How many filters are narrowing the list right now, search included.
function _hoardActiveFilters() {
    return _hoardCatInc.length + _hoardCatExc.length
        + _hoardTagInc.length + _hoardTagExc.length
        + _hoardTrackerInc.length + _hoardTrackerExc.length
        + _hoardErrInc.length + _hoardErrExc.length
        + (_hoardStateFilter ? 1 : 0)
        + ((document.getElementById("hoard-search")?.value || "") ? 1 : 0);
}

/// Every filter family at once, search and state included.
///
/// Deliberately the whole set rather than "clear the chips": half a reset
/// leaves the list still narrowed by the part it did not touch, which is the
/// same dead end with fewer suspects.
function resetHoardFilters() {
    _hoardCatInc = []; _hoardCatExc = [];
    _hoardTagInc = []; _hoardTagExc = [];
    _hoardTrackerInc = []; _hoardTrackerExc = [];
    _hoardErrInc = []; _hoardErrExc = [];
    _hoardStateFilter = "";
    _hoardCheckSub = "";
    _paintCheckPills();
    const box = document.getElementById("hoard-search");
    if (box) box.value = "";
    const files = document.getElementById("hoard-search-files");
    if (files) files.checked = false;
    document.querySelectorAll(".chip-state").forEach(c => {
        c.classList.toggle("active", c.dataset.state === "");
    });
    _paintChips(".chip-cat", "cat", _hoardCatInc, _hoardCatExc);
    _paintChips(".chip-tag", "tag", _hoardTagInc, _hoardTagExc);
    _paintChips(".chip-tracker", "tracker", _hoardTrackerInc, _hoardTrackerExc);
    _paintChips(".chip-err", "err", _hoardErrInc, _hoardErrExc);
    fetchHoardPage(true);
}

// Recompute state/cat chip counts. Called only when the torrent list mutates
// (30s backstop fetch, torrent_added/removed), not on each stats snapshot.
function _renderHoardCounts() {
    if (!_hoardAllTorrents) return;
    // Without server facets there is nothing honest to put on the chips.
    if (!_hoardFacets) return;
    // Faceted: every group is counted with the OTHER groups applied, never its
    // own. Selecting a category makes each tracker report what it holds inside
    // that category, while the tracker list itself stays whole and switchable.
    // Counted by the server, over the WHOLE library. This page holds 500 rows,
    // so counting them here would label every chip with a number bounded by the
    // page size -- "All 500" on a 300k library, and category chips that appear
    // and vanish depending on which rows the sort happened to bring back.
    const F = _hoardFacets;
    const stateCounts = F ? (F.state || {}) : {};
    const nAll = F ? (F.all || 0) : 0;
    const nActive = F ? (F.active || 0) : 0;
    const nTrackerErr = F ? (F.tracker_error || 0) : 0;
    const nTorrentErr = F ? (F.torrent_error || 0) : 0;
    const nPinned = F ? (F.pinned || 0) : 0;
    document.querySelector(".chip-state[data-state='']").innerHTML = `${t("All")} ${_chipCount("state:", nAll)}`;
    // Seed only is a seeder that never downloads the rest: it still serves
    // what it holds, so the Seeding chip covers it too.
    const nSeeding = (stateCounts["seeding"] || 0) + (stateCounts["seed_only"] || 0);
    document.querySelector(".chip-state[data-state='seeding']").innerHTML = `${t("Seeding")} ${_chipCount("state:seeding", nSeeding)}`;
    document.querySelector(".chip-state[data-state='__active__']").innerHTML = `${t("Actively Seeding")} ${_chipCount("state:__active__", nActive)}`;
    document.querySelector(".chip-state[data-state='downloading']").innerHTML = `${t("Downloading")} ${_chipCount("state:downloading", stateCounts["downloading"] || 0)}`;
    document.querySelector(".chip-state[data-state='__pinned__']").innerHTML = `${t("Forced")} ${_chipCount("state:__pinned__", nPinned)}`;
    // Stopped is the user's doing, Queued is a scheduler's. Both are halted,
    // and telling them apart is the whole point of the two chips.
    document.querySelector(".chip-state[data-state='stopped']").innerHTML = `${t("Stopped")} ${_chipCount("state:stopped", stateCounts["stopped"] || 0)}`;
    document.querySelector(".chip-state[data-state='queued']").innerHTML = `${t("Queued")} ${_chipCount("state:queued", stateCounts["queued"] || 0)}`;
    document.querySelector(".chip-state[data-state='checking_files']").innerHTML = `${t("Checking")} ${_chipCount("state:checking_files", stateCounts["checking_files"] || 0)}`;
    {
        // Counted by the server like the chip: the waiting ones of the whole
        // library, not of this page.
        const nChecking = stateCounts["checking_files"] || 0;
        const nWaiting = Math.min(F.check_waiting || 0, nChecking);
        const pill = v => document.querySelector(`.chip-check[data-check='${v}']`);
        if (pill("")) pill("").innerHTML = `${t("All")} ${_chipCount("check:", nChecking)}`;
        if (pill("__check_reading__")) pill("__check_reading__").innerHTML = `${t("Reading")} ${_chipCount("check:reading", nChecking - nWaiting)}`;
        if (pill("__check_waiting__")) pill("__check_waiting__").innerHTML = `${t("Waiting")} ${_chipCount("check:waiting", nWaiting)}`;
    }
    document.querySelector(".chip-state[data-state='__tracker_err__']").innerHTML = `${t("Tracker Error")} ${_chipCount("state:__tracker_err__", nTrackerErr)}`;
    document.querySelector(".chip-state[data-state='__error__']").innerHTML = `${t("Error")} ${_chipCount("state:__error__", nTorrentErr)}`;

    const resetBtn = document.getElementById("hoard-reset-filters");
    if (resetBtn) {
        const n = _hoardActiveFilters();
        resetBtn.style.display = n ? "" : "none";
        resetBtn.textContent = tp(n, "Reset {n} filter", "Reset {n} filters");
    }
    // Same refresh for the fold-away button: its label carries the active
    // count, and this is the one place that runs whenever a facet changes.
    _syncHoardFacetsToggle();

    const catCounts = F ? (F.category || {}) : {};
    const cats = _facetKeys(catCounts, _hoardCatInc, _hoardCatExc, ["__none__"], _hoardSeenChips.cat);
    const nUncat = F ? (F.uncategorized || 0) : 0;
    const container = document.getElementById("hoard-cat-chips");
    if (container) {
        let html = cats.map(c =>
            `<button class="chip chip-cat${(catCounts[c] || 0) ? "" : " chip-orphan"}${_hoardCatInc.includes(c) ? " active" : ""}${_hoardCatExc.includes(c) ? " excluded" : ""}" data-cat="${esc(c)}" data-on-click="setHoardCatFilter(this,this.dataset.cat)" data-on-contextmenu="setHoardCatFilter(this,this.dataset.cat,true);return false" title="${t("Click to include, right-click to exclude")}">${esc(incoCat(c))} ${_chipCount("cat:" + c, catCounts[c] || 0)}</button>`
        ).join("");
        // Meta-filter: only meaningful when at least one real category exists and
        // some torrents lack one (e.g. after a category was deleted).
        if (cats.length > 0 && nUncat > 0) _hoardSeenChips.uncat = true;
        if (_hoardSeenChips.uncat || (cats.length > 0 && nUncat > 0) || _hoardCatInc.includes("__none__") || _hoardCatExc.includes("__none__")) {
            html = `<button class="chip chip-cat chip-none${nUncat ? "" : " chip-orphan"}${_hoardCatInc.includes("__none__") ? " active" : ""}${_hoardCatExc.includes("__none__") ? " excluded" : ""}" data-cat="__none__" style="font-style:italic;opacity:.85" data-on-click="setHoardCatFilter(this,'__none__')" data-on-contextmenu="setHoardCatFilter(this,'__none__',true);return false" title="${t("Click to include, right-click to exclude")}">${t("Uncategorized")} ${_chipCount("cat:__none__", nUncat)}</button>` + html;
        }
        container.innerHTML = html;
    }

    const trkCounts = F ? (F.tracker || {}) : {};
    const trks = _facetKeys(trkCounts, _hoardTrackerInc, _hoardTrackerExc, ["__none__"], _hoardSeenChips.tracker);
    const nNoTracker = F ? (F.no_tracker || 0) : 0;
    const trkContainer = document.getElementById("hoard-tracker-chips");
    if (trkContainer) {
        let trkHtml = trks.map(h =>
            `<button class="chip chip-tracker${(trkCounts[h] || 0) ? "" : " chip-orphan"}${_hoardTrackerInc.includes(h) ? " active" : ""}${_hoardTrackerExc.includes(h) ? " excluded" : ""}" data-tracker="${esc(h)}" data-on-click="setHoardTrackerFilter(this,this.dataset.tracker)" data-on-contextmenu="setHoardTrackerFilter(this,this.dataset.tracker,true);return false" title="${t("Click to include, right-click to exclude")}">${esc(incoTracker(h))} ${_chipCount("tracker:" + h, trkCounts[h] || 0)}</button>`
        ).join("");
        // First in the row, like Uncategorized and Untagged: a torrent with no
        // tracker at all was in no facet and matched by no filter, so the only
        // way to reach one was to already know its name.
        if (nNoTracker > 0) _hoardSeenChips.notracker = true;
        if (_hoardSeenChips.notracker || nNoTracker > 0 || _hoardTrackerInc.includes("__none__") || _hoardTrackerExc.includes("__none__")) {
            trkHtml = `<button class="chip chip-tracker chip-none${nNoTracker ? "" : " chip-orphan"}${_hoardTrackerInc.includes("__none__") ? " active" : ""}${_hoardTrackerExc.includes("__none__") ? " excluded" : ""}" data-tracker="__none__" style="font-style:italic;opacity:.85" data-on-click="setHoardTrackerFilter(this,'__none__')" data-on-contextmenu="setHoardTrackerFilter(this,'__none__',true);return false" title="${t("Click to include, right-click to exclude")}">${t("No tracker")} ${_chipCount("tracker:__none__", nNoTracker)}</button>` + trkHtml;
        }
        trkContainer.innerHTML = trkHtml;
    }

    // Tracker-error classes. Drawn only while something is in error: an empty
    // label with nothing under it is what the three families above already look
    // like on a healthy library, and it reads as broken.
    const errCounts = F ? (F.error_class || {}) : {};
    const errGroup = document.getElementById("facet-errors");
    const errContainer = document.getElementById("hoard-err-chips");
    const errSel = _hoardErrInc.concat(_hoardErrExc);
    for (const k of Object.keys(errCounts)) if (errCounts[k] > 0) _hoardSeenChips.err.add(k);
    const errKeys = ERR_CLASS_ORDER.filter(k => errCounts[k] > 0 || errSel.includes(k) || _hoardSeenChips.err.has(k))
        .concat([..._hoardSeenChips.err].filter(k => !ERR_CLASS_ORDER.includes(k)))
        .concat(errSel.filter(k => !ERR_CLASS_ORDER.includes(k) && !errCounts[k]));
    if (errContainer && errGroup) {
        errGroup.style.display = errKeys.length ? "" : "none";
        errContainer.innerHTML = errKeys.map(k => {
            const label = t(ERR_CLASS_LABEL[k] || k);
            const hint = t(ERR_CLASS_HINT[k] || "");
            return `<button class="chip chip-err chip-err-${esc(k)}${(errCounts[k] || 0) ? "" : " chip-orphan"}${_hoardErrInc.includes(k) ? " active" : ""}${_hoardErrExc.includes(k) ? " excluded" : ""}" data-err="${esc(k)}" data-on-click="setHoardErrFilter(this,this.dataset.err)" data-on-contextmenu="setHoardErrFilter(this,this.dataset.err,true);return false" title="${esc(hint)}">${esc(label)} ${_chipCount("err:" + k, errCounts[k] || 0)}</button>`;
        }).join("");
    }

    const tagCounts = F ? (F.tag || {}) : {};
    const tagNames = _facetKeys(tagCounts, _hoardTagInc, _hoardTagExc, ["__none__"], _hoardSeenChips.tag);
    const nUntagged = F ? (F.untagged || 0) : 0;
    const tagContainer = document.getElementById("hoard-tag-chips");
    if (tagContainer) {
        let html = tagNames.map(tg =>
            `<button class="chip chip-tag${(tagCounts[tg] || 0) ? "" : " chip-orphan"}${_hoardTagInc.includes(tg) ? " active" : ""}${_hoardTagExc.includes(tg) ? " excluded" : ""}" data-tag="${esc(tg)}" data-on-click="setHoardTagFilter(this,this.dataset.tag)" data-on-contextmenu="setHoardTagFilter(this,this.dataset.tag,true);return false" title="${t("Click to include, right-click to exclude")}">${esc(tg)} ${_chipCount("tag:" + tg, tagCounts[tg] || 0)}</button>`
        ).join("");
        // Untagged meta-filter: only when tags are actually in use.
        if (tagNames.length > 0 && nUntagged > 0) _hoardSeenChips.untagged = true;
        if (_hoardSeenChips.untagged || (tagNames.length > 0 && nUntagged > 0) || _hoardTagInc.includes("__none__") || _hoardTagExc.includes("__none__")) {
            html = `<button class="chip chip-tag chip-none${nUntagged ? "" : " chip-orphan"}${_hoardTagInc.includes("__none__") ? " active" : ""}${_hoardTagExc.includes("__none__") ? " excluded" : ""}" data-tag="__none__" style="font-style:italic;opacity:.85" data-on-click="setHoardTagFilter(this,'__none__')" data-on-contextmenu="setHoardTagFilter(this,'__none__',true);return false" title="${t("Click to include, right-click to exclude")}">${t("Untagged")} ${_chipCount("tag:__none__", nUntagged)}</button>` + html;
        }
        tagContainer.innerHTML = html;
    }

    document.querySelectorAll("#hoard-table thead th").forEach(h => {
        if (h.dataset.col === _hoardSortCol) h.classList.add(_hoardSortAsc ? "sort-asc" : "sort-desc");
    });
}

// The Hoard strip's figures for the engines the tabs select: one engine, or
// every hoard engine on "All". Counters add up. Ratio, Announced and Avg Share
// do not: each is rebuilt from the parts every engine publishes (bytes up over
// bytes down, announced over held, the sum of the shares over how many there
// are), never by adding or averaging the engines' percentages. A figure an
// engine does not publish (an older daemon) makes the whole cell a dash.
function _hoardStripFigures(engines, selected) {
    const shown = (engines || []).filter(e => e.role === "hoard" && (!selected || e.id === selected));
    if (!shown.length) return null;
    const sum = get => {
        let n = 0;
        for (const e of shown) {
            const v = get(e);
            if (typeof v !== "number") return null;
            n += v;
        }
        return n;
    };
    const up = sum(e => e.figures?.ratio_uploaded), base = sum(e => e.figures?.ratio_base);
    const shareN = sum(e => e.figures?.share_count), shareSum = sum(e => e.figures?.share_sum);
    return {
        total: sum(e => e.torrents),
        uploading: sum(e => e.stats?.uploading),
        downloading: sum(e => e.stats?.states?.downloading),
        upload_rate: sum(e => e.stats?.upload_rate),
        ratio: up != null && base > 0 ? up / base : null,
        ratio_uploaded: up, ratio_base: base,
        peers: sum(e => e.figures?.unseeded_peers),
        swarm: sum(e => e.figures?.swarm_leechers) || 0,
        with_peers: sum(e => e.stats?.with_peers),
        announced: sum(e => e.figures?.announced),
        avg_share: shareN > 0 ? shareSum / shareN : null,
        grabbed: sum(e => e.figures?.grabbed),
    };
}

function _paintHoardStrip() {
    const d = _hoardStripFigures(_hoardEngineList, _hoardEngine);
    if (d) _paintEngineStrip("hoard", d);
}

// The strip of figures at the top of Race and Hoard: the same cells in the same
// order, fed from one shape. One figure per cell; the share of the swarm and
// the announce count go in a small line and the tooltip, so the big figure
// stays a number that can be compared across polls. A figure the server does
// not know yet is a dash, never a zero.
// An engine's all-time ratio: a dash before the first count, two decimals,
// and two significant digits under 0.01 so a real ratio never reads 0.00.
function _fmtRatio(v) {
    if (v == null) return "-";
    const r = Number(v);
    return r === 0 || r >= 0.01 ? r.toFixed(2) : r.toPrecision(2);
}

function _paintEngineStrip(pfx, d) {
    const set = (cell, html, title) => {
        const el = document.getElementById(pfx + "-st-" + cell);
        if (!el) return;
        el.innerHTML = html;
        el.parentElement.title = title || "";
    };
    const num = v => (v == null ? "-" : fmtInt(v));
    set("total", num(d.total));
    set("up", num(d.uploading));
    set("down", num(d.downloading));
    set("ul", d.upload_rate == null ? "-" : formatSpeed(d.upload_rate));
    const ratioText = _fmtRatio(d.ratio);
    const ratioTitle = d.ratio_uploaded != null && d.ratio_base != null
        ? t("{up} uploaded over {base} downloaded, all time",
            { up: formatBytes(d.ratio_uploaded), base: formatBytes(d.ratio_base) })
        : t("Uploaded / downloaded, all time");
    set("ratio", ratioText, ratioTitle);
    const swarm = d.swarm || 0, peers = d.peers ?? 0;
    let peerText = t("{n} peers", { n: fmtInt(peers) });
    if (swarm > 0) {
        peerText = t("{n}/{swarm} peers ({pct}%)", { n: fmtInt(peers), swarm: formatCount(swarm), pct: (peers / swarm * 100).toFixed(1) });
    }
    set("peers", d.peers == null ? "-" : fmtInt(peers) + (swarm > 0 ? ` <small>/ ${esc(formatCount(swarm))}</small>` : ""), peerText);
    set("withpeers", num(d.with_peers), t("Torrents with at least one connected peer"));
    const total = d.total || 0, announced = d.announced ?? total;
    const annPct = total ? Math.round(announced / total * 100) : 100;
    // An explicit null is a count the server did not give, and an engine that
    // holds nothing has nothing to announce: a dash, not "all".
    if (d.announced === null || d.total === 0) set("ann", "-");
    else set("ann",
        annPct + "&nbsp;%" + (annPct < 100 ? ` <small>${fmtInt(announced)} / ${fmtInt(total)}</small>` : ""),
        annPct >= 100 ? t("all announced") : t("{done}/{total} announced ({pct}%)", { done: fmtInt(announced), total: fmtInt(total), pct: annPct }));
    set("grabbed", num(d.grabbed), t("Torrents added since the daemon started"));
    set("share", d.avg_share == null ? "-" : (d.avg_share * 100).toFixed(1) + "&nbsp;%",
        t("Our ratio spread over the other seeds in the swarm, averaged over the seeding torrents"));
}

// Called on tab activation, hash change, or page load. Not polled: the engine
// cards of the status frame keep the tabs and the strip of figures live.
async function updateHoardStats() {
    try {
        // A tab opened before the first status frame: ask for the cards once.
        if (!_hoardEngineList.length) _renderEngineTabs(await api("/api/engines"));
        // The stream does not carry the rows: opening the tab is what asks for
        // the first page.
        fetchHoardPage();
    } catch (e) {
        console.error("Failed to update hoard stats:", e);
    }
}

// The side panel can be folded to the right edge with its arrow. While folded,
// clicking a row selects it but does not open the panel: only the arrow does.
// Kept across reloads, since it is a layout preference.

function _hoardDetailSetWidth(px) {
    const w = Math.max(360, Math.min(px, window.innerWidth - 80));
    document.documentElement.style.setProperty("--hoard-detail-w", w + "px");
    try { localStorage.setItem("hoardDetailWidth", String(Math.round(w))); } catch (e) {}
}

(function _initHoardDetailResize() {
    try {
        const saved = parseInt(localStorage.getItem("hoardDetailWidth") || "", 10);
        if (saved > 0) _hoardDetailSetWidth(saved);
    } catch (e) {}
    const handle = document.getElementById("hoard-detail-resizer");
    if (!handle) return;
    handle.addEventListener("pointerdown", ev => {
        ev.preventDefault();
        handle.setPointerCapture(ev.pointerId);
        handle.classList.add("dragging");
        const move = e => _hoardDetailSetWidth(window.innerWidth - e.clientX);
        const up = () => {
            handle.classList.remove("dragging");
            handle.removeEventListener("pointermove", move);
            handle.removeEventListener("pointerup", up);
            handle.removeEventListener("pointercancel", up);
            handle.removeEventListener("lostpointercapture", up);
        };
        handle.addEventListener("pointermove", move);
        handle.addEventListener("pointerup", up);
        handle.addEventListener("pointercancel", up);
        handle.addEventListener("lostpointercapture", up);
    });
})();

// The arrow and handle are shared by the Race and Hoard panels but sit outside
// both tabs, so they show only on a tab that has a torrent selected.
function _syncHoardDetailChrome() {
    const onTab = id => document.getElementById(id)?.classList.contains("active");
    const hasSelection = (onTab("tab-race") && !!selectedTorrent) ||
        (onTab("tab-hoard") && !!selectedHoardTorrent);
    const toggle = document.getElementById("hoard-detail-toggle");
    const resizer = document.getElementById("hoard-detail-resizer");
    toggle.style.display = hasSelection ? "" : "none";
    toggle.classList.toggle("collapsed", _hoardDetailCollapsed);
    toggle.innerHTML = _hoardDetailCollapsed ? "&lsaquo;" : "&rsaquo;";
    resizer.style.display = hasSelection && !_hoardDetailCollapsed ? "" : "none";
}

function toggleHoardDetailCollapsed() {
    _hoardDetailCollapsed = !_hoardDetailCollapsed;
    try { localStorage.setItem("hoardDetailCollapsed", _hoardDetailCollapsed ? "1" : "0"); } catch (e) {}
    if (_hoardDetailCollapsed) {
        if (hoardDetailTimer) clearInterval(hoardDetailTimer);
        if (detailRefreshTimer) clearInterval(detailRefreshTimer);
        document.getElementById("hoard-detail-panel").style.display = "none";
        document.getElementById("torrent-detail").style.display = "none";
        _syncHoardDetailChrome();
    } else {
        if (document.getElementById("tab-race").classList.contains("active") && selectedTorrent) {
            showDetail(selectedTorrent, selectedTorrentAgent);
        } else if (document.getElementById("tab-hoard").classList.contains("active") && selectedHoardTorrent) {
            showHoardDetail(selectedHoardTorrent, selectedHoardTorrentAgent);
        }
    }
}

async function showHoardDetail(infoHash, agent) {
    selectedHoardTorrent = infoHash;
    selectedHoardTorrentAgent = agent || "local";
    if (hoardDetailTimer) clearInterval(hoardDetailTimer);
    _syncHoardDetailChrome();
    if (_hoardDetailCollapsed) return;
    loadPeerIdState(infoHash, "h-detail-peerid-state", selectedHoardTorrentAgent);
    switchHoardDetailTab("info");
    document.getElementById("hoard-detail-panel").style.display = "block";
    await refreshHoardDetail();
    if (_hoardDetailCollapsed || selectedHoardTorrent !== infoHash) return;
    hoardDetailTimer = setInterval(refreshHoardDetail, 3000);
}

function closeHoardDetail() {
    selectedHoardTorrent = null;
    selectedHoardTorrentAgent = "local";
    if (hoardDetailTimer) clearInterval(hoardDetailTimer);
    _syncHoardDetailChrome();
    const panel = document.getElementById("hoard-detail-panel");
    if (panel.style.display === "none") return;
    panel.classList.add("closing");
    panel.addEventListener("animationend", () => {
        panel.style.display = "none";
        panel.classList.remove("closing");
    }, { once: true });
}

// ─── Multi-selection + Context menu ─────────────────────

// hash -> {mode, agent}. The node matters: the same hash can be held by this
// node and by an agent at once, and an action has to reach the one clicked.
const _selected = new Map();

// A Ctrl+A is kept as the FILTER it was typed on, plus the rows the operator
// then took out -- never as the hashes it matches. The daemon resolves it with
// the function that answers the list (selection.rs), so a million-torrent
// selection costs the page one number instead of 43 MB each way. Null when the
// selection is rows picked by hand, which live in `_selected`.
let _selAll = null;   // { filter, view, count, exclude: Map<selKey, item> }

// Moves with every change of the selection, and when a menu shows its count: a
// Ctrl+A whose answer comes after that is dropped, the later gesture wins.
let _selSeq = 0;

function _selCount() {
    return _selAll ? Math.max(0, _selAll.count - _selAll.exclude.size) : _selected.size;
}
function _clearSelection() {
    _selSeq++;
    _selAll = null;
    _selected.clear();
}
function _isKeySelected(key, row) {
    if (_selAll) return (!row || row.dataset.mode === "hoard") && !_selAll.exclude.has(key);
    return _selected.has(key);
}
// What every selection action sends: the rows, or the filter and its exceptions
// with the count the operator saw (the daemon refuses a filter that grew). That
// is the count without the exceptions, which the daemon leaves out of its own.
function _selectionPayload() {
    if (_selAll) {
        return { filter: _selAll.filter, view: _selAll.view, exclude: [..._selAll.exclude.values()], expect: _selCount() };
    }
    return { items: [..._selected.values()].map(v => ({ hash: _selHash(v), agent: _selAgent(v), mode: _selMode(v) || "" })) };
}

function _selMode(v) { return (v && v.mode !== undefined) ? v.mode : v; }
// _isLocalAgent mirrors isLocalAgentName on the server: this node answers to
// the bare "local" and to every "local-" name. The list rows carry their real
// agent since 3.146.0 -- local-race, local-hoard, local-<id> -- and every place
// that used to compare against the literal "local" would otherwise treat its
// own torrents as somebody else's: live stats skipped, removals ignored, a
// per-row action dialled at an agent that was never registered.
function _isLocalAgent(name) {
    if (!name) return true;
    return name === "local" || name.indexOf("local-") === 0;
}
function _selAgent(v) { return (v && v.agent) ? v.agent : "local"; }
function _selHash(v) { return (v && v.hash) ? v.hash : v; }

// Key of a selection entry: the row, never the hash on its own.
function _selKeyOf(hash, agent) { return _agentKey(agent) + "|" + hash; }
function _rowSelKey(row) { return _selKeyOf(row.dataset.hash, row.dataset.agent); }
function _selEntry(row) {
    return { hash: row.dataset.hash, mode: row.dataset.mode, agent: row.dataset.agent || "local" };
}
let _anchorHash = null;      // last click without shift (range start point)
let _hoardFiltered = [];     // last filtered hoard set (see renderHoardTable)

// Pinned ("force download") hashes. Held client-side rather than carried on
// every row: the list streams over SSE at six figures of torrents, and pins are
// a few hundred at most, so a per-row boolean would cost the hot path far more
// than this set costs to fetch.
let _hoardPinned = new Set();

async function _refreshHoardPins() {
    try {
        const r = await api("/api/hoard/pinned");
        _hoardPinned = new Set((r && r.pinned) || []);
    } catch (e) {
        console.warn("Failed to load pins", e);
    }
}

// One definition of what each filter group means, shared by the table and the
// chip counts so the two can never drift. `skip` names a group to ignore, which
// is what makes the counts faceted: a group must not shrink its own numbers, or
// picking one tracker would zero every other tracker and trap you there.
const _SEARCH_SEP = /[\s._-]+/;

// Mirror of the search block of `get_engine_page` in api.rs -- the two MUST
// agree. The server decides which rows of the library come back; this decides
// which of those survive the live SSE mutations between two fetches. A row the
// server matched and this rejected would be fetched and then hidden, which
// reads as a search that finds nothing while the counter says it found some.
function _searchMatches(t, search) {
    const q = (search || "").trim().toLowerCase();
    if (!q) return true;
    const hash = (t.info_hash || "").toLowerCase();
    // A pasted hash matches even when the torrent has a name.
    if (q.length >= 6 && /^[0-9a-f]+$/.test(q) && hash.includes(q)) return true;
    // Separators in the name and in the query both collapse to spaces, so
    // "demo music" and "demo.music" both find "demo_03_music.bin". Terms are
    // ANDed and order does not matter.
    const hay = [t.name || hash, t.category, t.tracker_host, ...(t.tags || [])].join(" ").toLowerCase().split(_SEARCH_SEP).join(" ");
    return q.split(_SEARCH_SEP).filter(Boolean).every(tok => hay.includes(tok));
}

// ── Nodes: this Hydranos's engines, and the other nodes in the fleet ──────────
//
// Two levels, because that is the model: a NODE is a whole Hydranos, an ENGINE is
// a session inside one. The old page called both "agent", which is why nobody
// could say what either word meant.
//
// Every value below comes off the network and is escaped: a node name is chosen
// by whoever owns that node, and a version string is whatever it chose to send.

async function updateNodes() {
    // The local engines first: this is the one place that says what this Hydranos
    // actually hosts. /api/status only ever names race and hoard.
    try {
        const engines = await api("/api/engines");
        const tb = document.getElementById("local-engines-tbody");
        if (tb) {
            tb.innerHTML = (!engines || !engines.length)
                ? `<tr><td colspan="8" class="empty">${t("No engine")}</td></tr>`
                : engines.map(e => {
                    // race and hoard come from the [race] and [hoard] sections
                    // every install has, not from a block that can be dropped.
                    const removable = e.id !== "race" && e.id !== "hoard";
                    return `<tr>
                     <td><strong>${esc(e.id)}</strong></td>
                     <td>${esc(e.role)}</td>
                     <td>${e.network === "i2p" ? "-" : (e.listen_port || "-")}</td>
                     <td>${esc(e.network === "i2p" ? "I2P SAM · " + e.i2p_sam : (_ifaceName(e.bind_interface) || "any"))}</td>
                     <td>${e.network === "i2p" ? "-" : (e.enable_ipv6 ? "yes" : "no")}</td>
                     <td>${e.listening
                        ? `<span class="sev sev-green"></span><span class="sev-label">listening</span>`
                        : `<span class="sev sev-red"></span><span class="sev-label">not listening</span>`}</td>
                     <td>${e.torrents ?? 0}</td>
                     <td>${removable ? `<button class="btn-small" data-id="${esc(e.id)}" data-on-click="removeEngine(this.dataset.id)">${t("Remove")}</button>` : ""}</td>
                   </tr>`;
                  }).join("");
        }
    } catch (e) { /* the fleet list below is still worth showing */ }

    try {
        const nodes = await api("/api/nodes");
        const tb = document.getElementById("nodes-tbody");
        if (!tb) return;
        if (!nodes || !nodes.length) {
            tb.innerHTML = `<tr><td colspan="7" class="empty">${t("No other node")}</td></tr>`;
            return;
        }
        tb.innerHTML = nodes.map(n => {
            const h = n.health || {};
            // A node that is down says WHY. "offline" alone cannot tell a wrong
            // key from a wrong address, and those need opposite fixes.
            const status = h.online
                ? `<span class="sev sev-green"></span><span class="sev-label">online</span>`
                : `<span class="sev sev-red"></span><span class="sev-label">${esc(h.error || "offline")}</span>`;
            const open = h.online
                ? `<button class="btn-small" data-name="${esc(n.name)}" data-on-click="openNode(this.dataset.name)">${t("Open")}</button>`
                : "";
            return `<tr>
                <td><strong>${esc(n.name)}</strong></td>
                <td class="sr-desc">${esc(n.url)}${n.fingerprint ? `<br><span title="${t("Certificate (SHA-256)")}">${t("Certificate (SHA-256)")}: <code>${esc(n.fingerprint)}</code></span>` : ""}</td>
                <td>${esc(h.version || "-")}</td>
                <td>${esc((h.engines || []).join(", ") || "-")}</td>
                <td>${h.torrents ?? 0}</td>
                <td>${status}</td>
                <td>${open} <button class="btn-small" data-name="${esc(n.name)}" data-url="${esc(n.url)}" data-on-click="editNode(this.dataset.name, this.dataset.url)">${t("Edit")}</button> <button class="btn-small" data-name="${esc(n.name)}" data-on-click="rotateNodeKey(this.dataset.name)"${h.online ? "" : " disabled"}>${t("Rotate key")}</button> <button class="btn-small" data-name="${esc(n.name)}" data-on-click="removeNode(this.dataset.name)">Remove</button></td>
            </tr>`;
        }).join("");
    } catch (e) {
        console.error("nodes:", e);
    }
}

async function showEngineForm() {
    const f = document.getElementById("engine-form");
    if (f) f.style.display = "";
    const r = document.getElementById("en-result");
    if (r) { r.textContent = ""; r.className = "result-msg"; }
    // Greyed with the reason where the platform cannot pin an engine to an
    // interface: the daemon refuses the key there (Linux only).
    if (!_netState) { try { _netState = await api("/api/network/mode"); } catch (e) { /* the field stays as it is */ } }
    const i = document.getElementById("en-iface");
    if (i && !_bindIfaceOK()) {
        i.value = "";
        i.disabled = true;
        i.placeholder = t("Linux only");
        i.title = _bindIfaceWhy();
    }
}

// What the daemon answers as the interface of an engine whose way out cannot be
// read in the config file (NO_WAY_OUT, config.rs). Sent back as is, it leaves
// the file alone; shown, it is said in words.
const _NO_WAY_OUT = "unreadable/key";
function _ifaceName(name) {
    return name === _NO_WAY_OUT ? t("Unreadable in the config file: off the network") : name;
}

// Whether `bind_interface` can be applied on this host (`/api/network/mode`).
function _bindIfaceOK() {
    return !(_netState && _netState.bind_interface && _netState.bind_interface.supported === false);
}
function _bindIfaceWhy() {
    return t("Pinning an engine to an interface is Linux-only: on this platform its peer connections would leave by the default route. Run your VPN client system-wide instead.");
}
function hideEngineForm() {
    const f = document.getElementById("engine-form");
    if (f) f.style.display = "none";
}

/// Declare one more engine on this node.
///
/// The daemon refuses a port another engine already holds. It is worth saying
/// why: an engine that shared a socket with another used to be accepted in
/// silence, and the network tab would still have shown the port that was asked
/// for rather than the one actually bound.
function toggleEngineI2P() {
    const i2p = document.getElementById("en-network")?.value === "i2p";
    document.getElementById("en-sam-field").style.display = i2p ? "" : "none";
    document.getElementById("en-iface-field").style.display = i2p ? "none" : "";
}

async function saveEngine() {
    const r = document.getElementById("en-result");
    const body = {
        id: (document.getElementById("en-id")?.value || "").trim(),
        role: document.getElementById("en-role")?.value || "hoard",
        listen_port: parseInt(document.getElementById("en-port")?.value || "0", 10),
        bind_interface: document.getElementById("en-network")?.value === "i2p" ? "" : (document.getElementById("en-iface")?.value || "").trim(),
    };
    if (document.getElementById("en-network")?.value === "i2p") {
        body.i2p_sam = (document.getElementById("en-sam")?.value || "").trim();
        if (!body.i2p_sam) {
            r.textContent = t("I2P SAM endpoint is required");
            r.className = "result-msg error";
            return;
        }
    }
    try {
        const res = await api("/api/engines", { method: "POST", body: JSON.stringify(body) });
        hideEngineForm();
        if (res && res.restart_required) {
            const b = document.getElementById("engine-restart-banner");
            if (b) b.style.display = "flex";
        }
        await updateNodes();
    } catch (e) {
        r.textContent = String(e.message || e);
        r.className = "result-msg error";
    }
}

async function removeEngine(id) {
    if (!await hydraConfirm(t("Remove engine {id}? Its data stays on disk.", { id }))) return;
    try {
        const res = await api("/api/engines/" + encodeURIComponent(id), { method: "DELETE" });
        if (res && res.restart_required) {
            const b = document.getElementById("engine-restart-banner");
            if (b) b.style.display = "flex";
        }
    } catch (e) {
        hydraNotify(String(e.message || e));
    }
    await updateNodes();
}

/// Mint an enrolment token and show the one line that spends it.
///
/// The command is built server-side from the Host header, so it points back at
/// the address the operator actually reached this Hydranos on -- this process
/// cannot know which of its addresses a third machine resolves.
async function enrolNode() {
    const card = document.getElementById("enrol-card");
    const pre = document.getElementById("enrol-cmd");
    const res = document.getElementById("enrol-result");
    if (card) card.style.display = "";
    if (res) { res.textContent = ""; res.className = "result-msg"; }
    if (pre) pre.textContent = t("Requesting a token...");
    try {
        const d = await api("/api/nodes/enrol", { method: "POST" });
        if (pre) pre.textContent = d.command;
    } catch (e) {
        if (pre) pre.textContent = "";
        if (res) { res.textContent = String(e.message || e); res.className = "result-msg error"; }
    }
}

function copyEnrol() {
    const pre = document.getElementById("enrol-cmd");
    const res = document.getElementById("enrol-result");
    if (!pre || !pre.textContent) return;
    // navigator.clipboard needs a secure context, which a LAN http:// page is
    // not. The textarea fallback is what actually works here.
    const ta = document.createElement("textarea");
    ta.value = pre.textContent;
    document.body.appendChild(ta);
    ta.select();
    try { document.execCommand("copy"); } catch (_) {}
    document.body.removeChild(ta);
    if (res) { res.textContent = t("Copied."); res.className = "result-msg success"; }
}

// The node the form is editing, or null when it declares a new one. An edit
// is a PATCH on the old name: re-adding under a new name would leave the old
// row behind, and every move still waiting on it would fail.
let _nodeEditing = null;

function showNodeForm() {
    const f = document.getElementById("node-form");
    if (f) f.style.display = "";
    const r = document.getElementById("nd-result");
    if (r) { r.textContent = ""; r.className = "result-msg"; }
    _nodeEditing = null;
    const b = document.getElementById("nd-save");
    if (b) b.textContent = t("Add");
    const k = document.getElementById("nd-key");
    if (k) k.placeholder = "";
}

function editNode(name, url) {
    showNodeForm();
    _nodeEditing = name;
    document.getElementById("nd-name").value = name;
    document.getElementById("nd-url").value = url;
    const k = document.getElementById("nd-key");
    k.value = "";
    // The stored key is never sent back to a browser: empty keeps it.
    k.placeholder = t("unchanged");
    document.getElementById("nd-save").textContent = t("Save");
}

/// Rotate a node's API key. The node mints the new key and drops the old
/// one only once this Hydranos has confirmed it, so the fleet never loses
/// the node. Whatever else used the old key (the node's own browser tab, an
/// *arr) needs the new one: it is shown once, here.
async function rotateNodeKey(name) {
    if (!await hydraConfirm(t("Rotate the API key of {name}?", { name }),
        t("The node gets a new key and refuses the old one. This Hydranos keeps working with it; anything else using the old key (the node's own page, an *arr) must be given the new one."))) return;
    try {
        const r = await api("/api/nodes/" + encodeURIComponent(name) + "/rotate-key", { method: "POST" });
        await hydraPrompt(t("New API key of {name}", { name }), t("Shown once. Copy it for the clients of this node that used the old key."), r.api_key, t("Done"));
    } catch (e) {
        hydraNotify(String(e.message || e));
    }
    await updateNodes();
}
function hideNodeForm() {
    const f = document.getElementById("node-form");
    if (f) f.style.display = "none";
}

function _nodeFormValues() {
    return {
        name: (document.getElementById("nd-name")?.value || "").trim(),
        url: (document.getElementById("nd-url")?.value || "").trim(),
        api_key: (document.getElementById("nd-key")?.value || "").trim(),
    };
}

/// Probe without saving, so a typo is visible before it becomes a row.
async function testNode() {
    const v = _nodeFormValues();
    const r = document.getElementById("nd-result");
    if (!v.url) { r.textContent = t("URL is required"); r.className = "result-msg error"; return; }
    r.textContent = t("Testing..."); r.className = "result-msg";
    try {
        const h = await api("/api/nodes/test", { method: "POST", body: JSON.stringify(v) });
        if (h.online) {
            r.textContent = `Hydranos ${h.version}, ${(h.engines || []).join(", ")}, ${h.torrents} torrents`;
            r.className = "result-msg success";
        } else {
            r.textContent = h.error || t("unreachable");
            r.className = "result-msg error";
        }
    } catch (e) {
        r.textContent = String(e.message || e);
        r.className = "result-msg error";
    }
}

async function saveNode() {
    const v = _nodeFormValues();
    const r = document.getElementById("nd-result");
    try {
        if (_nodeEditing) {
            const body = { name: v.name, url: v.url };
            if (v.api_key) body.api_key = v.api_key;
            await api("/api/nodes/" + encodeURIComponent(_nodeEditing), { method: "PATCH", body: JSON.stringify(body) });
            _nodeEditing = null;
        } else {
            await api("/api/nodes", { method: "POST", body: JSON.stringify(v) });
        }
        hideNodeForm();
        await updateNodes();
    } catch (e) {
        r.textContent = String(e.message || e);
        r.className = "result-msg error";
    }
}

async function removeNode(name) {
    if (!await hydraConfirm(t("Remove node {name}? Its own data is untouched.", { name }))) return;
    try {
        await api("/api/nodes/" + encodeURIComponent(name), { method: "DELETE" });
    } catch (e) {
        hydraNotify(String(e.message || e));
    }
    await updateNodes();
}

/// Open a node's own front, already authenticated.
///
/// A real navigation to the remote ORIGIN, not an iframe or a proxied prefix:
/// the front asks for absolute paths, which under a prefix this Hydranos would
/// answer itself. The server answers with a redirect carrying the remote key in
/// the fragment, which no server ever sees.
async function openNode(name) {
    // The session cookie authenticates the navigation. Re-checked here, not
    // trusted from page load: it may have lapsed since. One local round trip
    // stays inside the click's transient user activation.
    await ensureSession(true);
    window.open("/node/" + encodeURIComponent(name) + "/open", "_blank", "noopener");
}

function _hoardMatches(t, search, skip) {
    const agent = !t.agent || t.agent === "local" ? "local-hoard" : t.agent;
    if (_hoardEngine && agent !== "local-" + _hoardEngine) return false;
    // Paged rows can match an internal file path unavailable in the SSE payload.
    if (!t._pg && skip !== "search" && search && !_searchMatches(t, search)) return false;
    if (skip !== "cat") {
        const cv = t.category || "__none__";
        if (_hoardCatInc.length && !_hoardCatInc.includes(cv)) return false;
        if (_hoardCatExc.includes(cv)) return false;
    }
    if (skip !== "tracker") {
        // "__none__", like the category line above: the server sends the
        // trackerless rows back, and comparing them against an empty string
        // here would drop every one of them on the way to the table.
        const tv = t.tracker_host || "__none__";
        if (_hoardTrackerInc.length && !_hoardTrackerInc.includes(tv)) return false;
        if (_hoardTrackerExc.includes(tv)) return false;
    }
    if (skip !== "tag") {
        const tags = t.tags || [];
        const has = v => v === "__none__" ? tags.length === 0 : tags.includes(v);
        if (_hoardTagInc.length && !_hoardTagInc.some(has)) return false;
        if (_hoardTagExc.some(has)) return false;
    }
    if (skip !== "err") {
        const ev = _errClassOf(t.tracker_error_msg || "");
        if (_hoardErrInc.length && !_hoardErrInc.includes(ev)) return false;
        if (ev && _hoardErrExc.includes(ev)) return false;
    }
    if (skip !== "state") {
        const s = _hoardStateFilter;
        // Seed only serves what it holds, so it counts as seeding here too,
        // matching the server's filter and the chip count.
        const seeding = t.state === "seeding" || t.state === "seed_only";
        if (s === "__active__") { if (!(seeding && (t._pg || t.upload_rate > 0))) return false; }
        else if (s === "seeding") { if (!seeding) return false; }
        else if (s === "__tracker_err__") { if (!t.tracker_error) return false; }
        else if (s === "__error__") { if (!t.torrent_error) return false; }
        else if (s === "__pinned__") { if (!_hoardPinned.has(t.info_hash)) return false; }
        else if (s && t.state !== s) return false;
        else if (s === "checking_files" && _hoardCheckSub === "__check_reading__" && t.check_queued) return false;
        else if (s === "checking_files" && _hoardCheckSub === "__check_waiting__" && !t.check_queued) return false;
    }
    return true;
}

// Pin or unpin the selection. Hoard-only, and the API refuses a complete
// torrent (409) since a pin only buys a download slot.
async function _pinSelected(on) {
    _hideCtxMenu();
    const j = await _runSelection(on ? "pin" : "unpin", {}, on ? t("Force download") : t("Stop forcing"));
    if (!j) return;
    await _refreshHoardPins();
    renderHoardTable();
    _renderHoardCounts();
}

// ── Selection actions ─────────────────────────────────────────────────────
//
// Every action on the selection is ONE request to the daemon, which resolves
// the selection (rows, or a filter and its exceptions) and runs the action as
// a background job, torrent by torrent through the same route this page used
// to call once per row. The page only follows the job.

// Start `action` on the selection (or on `selection` when given) and wait for
// it. Returns the finished job, or null if it never started. The progress
// panel below follows it on the way.
//
// An action that asks something first takes `_selectionPayload()` BEFORE it
// asks and hands it over here: the selection can change under an open dialog,
// and the answer was about the one it named.
async function _runSelection(action, params, label, selection) {
    const body = { selection: selection || _selectionPayload(), params: params || {} };
    for (;;) {
        let r, j = null;
        try {
            r = await fetch(`/api/selection/${action}`, {
                method: "POST",
                headers: { "X-Api-Key": API_KEY, "Content-Type": "application/json" },
                body: JSON.stringify(body),
            });
            try { j = await r.json(); } catch (_) { j = null; }
        } catch (err) {
            hydraNotify(label || action, err.message || String(err));
            return null;
        }
        // The filter matches more than the operator was told: ask again with
        // the new number rather than act on torrents nobody confirmed.
        if (r.status === 409 && j && j.reason === "grew") {
            const ok = await hydraConfirm(t("The filter now matches {n} torrents, not {m}. Apply to all {n}?",
                { n: fmtInt(j.count), m: fmtInt(j.expected) }));
            if (!ok) return null;
            const sel = body.selection;
            sel.expect = j.count;
            // The filter's own count holds the rows taken out as well.
            if (_selAll && _selAll.filter === sel.filter && _selAll.view === sel.view) {
                _selAll.count = j.count + (sel.exclude || []).length;
                _syncSelectAllButtons();
            }
            continue;
        }
        if (!r.ok || !j || !j.job) {
            hydraNotify(label || action, (j && j.error) || ("HTTP " + r.status));
            return null;
        }
        return _bulkRun(j.job, label || action, j.total);
    }
}

// ── Selection job progress panel ──────────────────────────────────────────
//
// One panel per selection job, built on the `modal-overlay` pattern. It shows
// itself, centred, only if the job is still running BULK_SHOW_AFTER_MS after
// launch: the trigger is TIME, not the number of torrents, because the cost per
// torrent is what varies (stopping 500 is instant, rechecking 3 large ones
// takes minutes). "Minimize" docks it as a card in the bottom-right corner so
// the page stays usable; a click on the card centres it again. A finished
// panel stays, with its counts per outcome and the errors, until it is closed.
//
// The job ids live in localStorage until the panel is closed, so a reload
// re-attaches to whatever the daemon is still running (it keeps a finished
// job for an hour).
const BULK_SHOW_AFTER_MS = 400;
const BULK_STORE_KEY = "hydra_bulk_jobs";
const _bulkPanels = new Map(); // job id -> panel

// Outcome key (the job's `tally`) -> how to say it. `loud` outcomes open the
// panel even when the job finished before it had a reason to show: the
// operator has something to read or to do again ("127 refused (cooldown)" has
// to be pressed again in a minute, which silence would hide).
const _BULK_OUTCOMES = [
    { key: "ok", say: "{n} done" },
    { key: "moving", say: "{n} moving in the background" },
    { key: "sent", say: "{n} sent to agents" },
    { key: "complete", say: "{n} already complete" },
    { key: "unchanged", say: "{n} already so" },
    { key: "in_flight", say: "{n} already announcing" },
    { key: "queued", say: "{n} queued" },
    { key: "waiting_node", say: "{n} sent; the local copy goes once the node holds it (Jobs)" },
    { key: "cooldown", say: "{n} refused (cooldown)", tone: "warn", loud: true },
    { key: "skipped", say: "{n} not applicable", loud: true },
    { key: "not_here", say: "{n} not on this node", loud: true },
    { key: "needs_consent", say: "{n} waiting for your answer", tone: "warn", loud: true },
    { key: "left_in_place", say: "{n} left in place (hardlinks)", tone: "warn", loud: true },
    { key: "failed", say: "{n} failed", tone: "bad", loud: true },
];

function _bulkSave() {
    const list = [];
    for (const p of _bulkPanels.values()) list.push({ id: p.id, label: p.label, docked: !!p.docked });
    try { localStorage.setItem(BULK_STORE_KEY, JSON.stringify(list)); } catch (_) { /* private mode */ }
}

function _bulkNoteworthy(j) {
    if (!j) return true;
    if (j.failed || j.cancelled) return true;
    const tally = j.tally || {};
    return Object.keys(tally).some(k => {
        if (!tally[k]) return false;
        const o = _BULK_OUTCOMES.find(x => x.key === k);
        return !o || !!o.loud;
    });
}

// Follow a launched job until it ends. Resolves to the finished job, or to
// null when the daemon no longer knows it (a restart forgets its jobs).
async function _bulkRun(id, label, total) {
    const p = {
        id, label, shown: false, docked: false, note: "", lost: false, cancelling: false,
        job: { id, total: total || 0, done: 0, tally: {}, failed: 0, errors: [], finished: false, elapsed_ms: 0 },
        showAt: Date.now() + BULK_SHOW_AFTER_MS,
    };
    _bulkPanels.set(id, p);
    _bulkSave();
    const j = await _bulkFollow(p);
    if (!p.shown) {
        // Finished before it was worth a panel: say nothing unless there is
        // something to read.
        if (_bulkNoteworthy(j)) _bulkShow(p, false);
        else _bulkForget(p);
    }
    if (!j) return null;
    j._panel = p;
    return j;
}

async function _bulkFollow(p) {
    // The first polls are close together so that a quick job is seen to end
    // quickly, and one lands on BULK_SHOW_AFTER_MS: that is the poll that
    // decides whether the panel shows.
    const steps = [100, 150, 150];
    let i = 0, misses = 0;
    for (;;) {
        const delay = i < steps.length ? steps[i] : Math.min(1000, Math.round(150 * Math.pow(1.5, i - steps.length + 1)));
        i++;
        await new Promise(res => setTimeout(res, delay));
        let j;
        try {
            j = await api(`/api/selection/jobs/${encodeURIComponent(p.id)}`);
            misses = 0;
        } catch (e) {
            if (/\(404\)$/.test(e.message || "") || ++misses >= 5) {
                p.lost = true;
                p.job = Object.assign({}, p.job, { finished: true });
                _bulkRender(p);
                return null;
            }
            continue;
        }
        p.job = j;
        if (!p.shown && !j.finished && p.showAt && Date.now() >= p.showAt) _bulkShow(p, false);
        else if (p.shown) _bulkRender(p);
        if (j.finished) return j;
    }
}

function _bulkShow(p, docked) {
    p.shown = true;
    p.closed = false;
    if (!_bulkPanels.has(p.id)) _bulkPanels.set(p.id, p);
    if (!p.box) {
        p.box = document.createElement("div");
        p.box.addEventListener("click", e => _bulkClick(p, e));
    }
    _bulkPlace(p, !!docked);
}

// Centre the panel, or dock it. Only one panel is centred at a time: centring
// one docks the other.
function _bulkPlace(p, docked) {
    if (!docked) {
        for (const o of _bulkPanels.values()) if (o !== p && o.shown && !o.docked) _bulkPlace(o, true);
    }
    p.docked = docked;
    p.shape = "";
    // The deadline passed while the card was open in the middle: closing it the
    // instant it is minimized would skip the dock, so the delay restarts here.
    if (docked && p.autoCloseAt && Date.now() >= p.autoCloseAt && _bulkQuiet(p)) _bulkArmAutoClose(p);
    if (docked) {
        let dock = document.getElementById("bulk-dock");
        if (!dock) {
            dock = document.createElement("div");
            dock.id = "bulk-dock";
            dock.className = "bulk-dock";
            document.body.appendChild(dock);
        }
        dock.appendChild(p.box);
        if (p.overlay) { p.overlay.remove(); p.overlay = null; }
        p.box.className = "bulk-card";
        p.box.title = t("Click to expand");
    } else {
        if (!p.overlay) {
            p.overlay = document.createElement("div");
            p.overlay.className = "modal-overlay bulk-overlay";
            // A click beside the panel docks it: nothing is lost, the job runs on.
            p.overlay.addEventListener("click", e => { if (e.target === p.overlay) _bulkPlace(p, true); });
            document.body.appendChild(p.overlay);
        }
        p.overlay.appendChild(p.box);
        p.box.className = "modal-box bulk-box";
        p.box.title = "";
        _bulkDropEmptyDock();
    }
    _bulkRender(p);
    _bulkSave();
}

function _bulkDropEmptyDock() {
    const dock = document.getElementById("bulk-dock");
    if (dock && !dock.children.length) dock.remove();
}

function _bulkForget(p) {
    _bulkPanels.delete(p.id);
    _bulkSave();
}

function _bulkClose(p) {
    p.shown = false;
    p.closed = true;
    clearTimeout(p.autoCloseTimer);
    if (p.overlay) { p.overlay.remove(); p.overlay = null; }
    if (p.box) p.box.remove();
    _bulkDropEmptyDock();
    _bulkForget(p);
}

async function _bulkCancel(p) {
    if (p.cancelling || (p.job && p.job.finished)) return;
    p.cancelling = true;
    _bulkRender(p);
    try {
        await api(`/api/selection/jobs/${encodeURIComponent(p.id)}/cancel`, { method: "POST" });
    } catch (e) {
        p.cancelling = false;
        _bulkRender(p);
        hydraNotify(p.label, e.message || String(e));
    }
}

function _bulkClick(p, e) {
    const b = e.target.closest("[data-bulk]");
    const act = b ? b.dataset.bulk : (p.docked ? "centre" : null);
    if (!act) return;
    // The page's own click handler would read a click here as "elsewhere" and
    // drop the selection.
    e.stopPropagation();
    if (act === "dock") _bulkPlace(p, true);
    else if (act === "centre") _bulkPlace(p, false);
    else if (act === "close") _bulkClose(p);
    else if (act === "cancel") _bulkCancel(p);
}

// "1 790 done · 23 failed": one count per outcome, never a single total.
function _bulkOutcomesHTML(j) {
    const tally = Object.assign({}, j.tally || {});
    if (j.failed && !tally.failed) tally.failed = j.failed;
    const parts = [];
    const seen = new Set();
    for (const o of _BULK_OUTCOMES) {
        seen.add(o.key);
        const n = tally[o.key];
        if (!n) continue;
        const say = o.key === "ok" && j.action === "reannounce" ? "{n} reannounced" : o.say;
        parts.push(`<span class="bulk-o${o.tone ? " bulk-o-" + o.tone : ""}">${esc(t(say, { n: fmtInt(n) }))}</span>`);
    }
    // An outcome this page has no words for yet is still counted, by its name.
    for (const k of Object.keys(tally)) {
        if (seen.has(k) || !tally[k]) continue;
        parts.push(`<span class="bulk-o">${esc(k.replace(/_/g, " "))}: ${fmtInt(tally[k])}</span>`);
    }
    if (!parts.length && j.finished) parts.push(`<span class="bulk-o">${esc(t("nothing to do"))}</span>`);
    return parts.join('<span class="bulk-sep"> · </span>');
}

// A card for a job that ended cleanly has nothing left to say once it has been
// glanced at, and piling up until someone clicks x buries the ones that need
// attention. The delay is long enough to read the outcome.
const JOB_DONE_AUTOCLOSE_MS = 30000;

// Close a docked card JOB_DONE_AUTOCLOSE_MS after this browser first saw its job
// finished with nothing to read: not failed, cancelled, lost, noted, or in an
// outcome the operator must act on (_bulkNoteworthy). The deadline lives on the
// panel itself, so the polls and re-renders never restart it, and it fires once. A card not docked when the
// deadline passes is closed as soon as it is docked.
//
// The conditions are checked again when the timer fires: the caller of a bulk
// run adds its note (_bulkNote) after the last render that armed it, and a card
// that now carries something to read must stay.
function _bulkQuiet(p) {
    // noteActs, not note: a note that only reports a success (see _bulkNote)
    // leaves nothing to do, so it does not keep the card.
    return !(p.lost || p.closed || p.noteActs || _bulkNoteworthy(p.job));
}

function _bulkArmAutoClose(p) {
    p.autoCloseAt = Date.now() + JOB_DONE_AUTOCLOSE_MS;
    clearTimeout(p.autoCloseTimer);
    p.autoCloseTimer = setTimeout(() => { if (p.docked && _bulkQuiet(p)) _bulkClose(p); }, JOB_DONE_AUTOCLOSE_MS);
}

function _bulkAutoClose(p, running) {
    if (running || !_bulkQuiet(p)) return false;
    if (!p.autoCloseAt) {
        _bulkArmAutoClose(p);
    } else if (p.docked && Date.now() >= p.autoCloseAt) {
        _bulkClose(p);
        return true;
    }
    return false;
}

function _bulkRender(p) {
    if (!p.box || !p.shown) return;
    const j = p.job || {};
    const total = j.total || 0, done = j.done || 0;
    const running = !j.finished;
    const pct = total ? Math.min(100, Math.floor(done * 100 / total)) : (running ? 0 : 100);
    const stateKey = p.lost ? "lost" : !running ? (j.cancelled ? "cancelled" : "finished") : p.cancelling ? "cancelling" : "running";
    const stateText = {
        lost: t("Lost"), cancelled: t("Cancelled"), finished: t("Finished"),
        cancelling: t("Cancelling..."), running: t("Running"),
    }[stateKey];
    if (_bulkAutoClose(p, running)) return;
    const count = `${fmtInt(done)} / ${fmtInt(total)}`;
    let timing = "";
    const ms = j.elapsed_ms || 0;
    if (running && done > 0 && done < total && ms >= 1500) {
        timing = t("about {d} left", { d: formatDuration((total - done) * ms / done / 1000) });
    } else if (!running && !p.lost) {
        timing = t("took {d}", { d: formatDuration(Math.max(1, Math.round(ms / 1000))) });
    }
    const fillCls = "progress-fill" + (running ? " downloading" : (j.failed ? " bulk-fill-bad" : ""));
    const errors = j.errors || [];
    // What changes on every poll is patched in place, so the bar slides
    // instead of being redrawn; the rest is rebuilt only when it changes.
    const shape = [p.docked, stateKey, errors.length, p.note].join("|");
    if (p.shape === shape) {
        const fill = p.box.querySelector(".progress-fill");
        if (fill) { fill.className = fillCls; fill.style.width = pct + "%"; }
        const c = p.box.querySelector(".bulk-count-n");
        if (c) c.textContent = count;
        const tm = p.box.querySelector(".bulk-count-t");
        if (tm) tm.textContent = pct + "%" + (timing ? " · " + timing : "");
        const out = p.box.querySelector(".bulk-outcomes");
        if (out) out.innerHTML = _bulkOutcomesHTML(j);
        return;
    }
    p.shape = shape;
    const label = esc(p.label || j.action || "");
    if (p.docked) {
        p.box.innerHTML =
            `<div class="bulk-card-head">` +
                `<span class="bulk-card-title">${label}</span>` +
                `<span class="bulk-state bulk-state-${stateKey}">${esc(stateText)}</span>` +
                (running ? "" : `<button class="bulk-card-x" data-bulk="close" title="${esc(t("Close"))}">×</button>`) +
            `</div>` +
            `<div class="progress-bar"><div class="${fillCls}" style="width:${pct}%"></div></div>` +
            `<div class="bulk-count"><span class="bulk-count-n">${count}</span><span class="bulk-count-t">${pct}%${timing ? " · " + esc(timing) : ""}</span></div>` +
            `<div class="bulk-outcomes">${_bulkOutcomesHTML(j)}</div>`;
        return;
    }
    let errHTML = "";
    if (errors.length) {
        const more = (j.failed || 0) - errors.length;
        errHTML = `<div class="bulk-errors">${errors.map(e => `<div>${esc(e)}</div>`).join("")}` +
            (more > 0 ? `<div class="bulk-errors-more">${esc(t("{n} more not listed", { n: fmtInt(more) }))}</div>` : "") +
            `</div>`;
    }
    const lost = p.lost
        ? `<p class="modal-desc">${esc(t("The daemon no longer knows this job (it restarted?), so its outcome cannot be shown."))}</p>`
        : "";
    const note = p.note ? `<p class="bulk-note">${esc(p.note)}</p>` : "";
    const buttons = running
        ? `<button class="btn-modal btn-keep" data-bulk="dock">${esc(t("Minimize"))}</button>` +
          `<button class="btn-modal btn-cancel" data-bulk="cancel"${p.cancelling ? " disabled" : ""}>${esc(p.cancelling ? t("Cancelling...") : t("Cancel"))}</button>`
        : `<button class="btn-modal btn-cancel" data-bulk="dock">${esc(t("Minimize"))}</button>` +
          `<button class="btn-modal btn-keep" data-bulk="close">${esc(t("Close"))}</button>`;
    p.box.innerHTML =
        `<div class="bulk-head"><h3>${label}</h3><span class="bulk-state bulk-state-${stateKey}">${esc(stateText)}</span></div>` +
        `<div class="progress-bar bulk-bar"><div class="${fillCls}" style="width:${pct}%"></div></div>` +
        `<div class="bulk-count"><span class="bulk-count-n">${count}</span><span class="bulk-count-t">${pct}%${timing ? " · " + esc(timing) : ""}</span></div>` +
        `<div class="bulk-outcomes">${_bulkOutcomesHTML(j)}</div>` +
        lost + errHTML + note +
        `<div class="modal-actions bulk-actions">${buttons}</div>`;
}

// Add what the caller has to say about a finished job ("the files did not
// move", "follow them in Jobs") to its panel, opening the panel if the job was
// too quick to have one. `j` may be a job the caller merged from two runs: its
// counts replace the panel's.
//
// `opts.info` marks a note that only reports a success and asks for nothing
// (Moved, Sent, Seeding...). Anything unmarked is taken to need a gesture
// (follow it in Jobs, a warning, a question) and keeps the card open.
function _bulkNote(j, note, opts) {
    const p = j && j._panel;
    if (!p || p.closed) return;
    p.job = Object.assign({}, j, { _panel: undefined });
    if (note) {
        p.note = note;
        p.noteActs = !(opts && opts.info);
    }
    // Something to read now: no automatic close for this card.
    if (!_bulkQuiet(p)) {
        clearTimeout(p.autoCloseTimer);
        p.autoCloseAt = 0;
    }
    if (p.shown) _bulkRender(p);
    else if (note || _bulkNoteworthy(p.job)) _bulkShow(p, false);
}

// After a reload: put back the panels of the jobs the daemon still knows.
async function _bulkRestore() {
    let saved = [];
    try { saved = JSON.parse(localStorage.getItem(BULK_STORE_KEY) || "[]") || []; } catch (_) { saved = []; }
    if (!Array.isArray(saved) || !saved.length || !API_KEY) return;
    for (const s of saved) {
        if (!s || !s.id || _bulkPanels.has(s.id)) continue;
        let j = null;
        try {
            const r = await fetch(`/api/selection/jobs/${encodeURIComponent(s.id)}`, { headers: { "X-Api-Key": API_KEY } });
            if (r.ok) j = await r.json();
        } catch (_) { j = null; }
        if (!j || !j.id) continue;
        const p = { id: s.id, label: s.label || j.action, shown: false, docked: false, note: "", lost: false, cancelling: false, job: j };
        _bulkPanels.set(p.id, p);
        _bulkShow(p, !!s.docked);
        if (!j.finished) _bulkFollow(p);
    }
    // Jobs the daemon forgot (restart, or finished over an hour ago) go.
    _bulkSave();
}

document.addEventListener("keydown", e => {
    if (e.key !== "Escape") return;
    // A question asked over the panel answers Escape first.
    const dlg = document.getElementById("hydra-modal");
    if (dlg && dlg.style.display !== "none") return;
    for (const p of _bulkPanels.values()) if (p.shown && !p.docked) _bulkPlace(p, true);
});

// Ctrl+A selects everything the current filters match -- not just the rows on
// screen. With 100k torrents the table renders a capped slice, so selecting
// "all" off the DOM would silently mean "the first 500", which is exactly the
// bulk-action trap this avoids.
async function _selectAllFiltered() {
    // Only the COUNT comes back: the daemon resolves the filter itself when an
    // action runs, with the function that answers this very page.
    const filter = _hoardFilterQuery();
    const seq = ++_selSeq;
    let count = null;
    try {
        const d = await api("/api/hoard/page?" + (filter ? filter + "&" : "") + "limit=1");
        if (d && typeof d.filtered === "number") count = d.filtered;
    } catch (e) { count = null; }
    if (seq !== _selSeq) return;
    if (count === null) {
        hydraNotify(t("Could not count the torrents this filter matches."));
        return;
    }
    if (!count || filter !== _hoardFilterQuery()) return;
    // An open menu says how many it acts on, and that was the selection before.
    _hideCtxMenu();
    _clearSelection();
    _selAll = { filter: filter, view: "hoard", count: count, exclude: new Map() };
    _anchorHash = null;
    _updateRowHighlights();
    _flashSelectionCount(_selCount());
}

// The highlight only shows on rendered rows, so say out loud how many are
// actually selected -- otherwise "89k selected" looks like "500 selected".
function _flashSelectionCount(n) {
    const el = document.getElementById("hoard-filter-count");
    if (!el) return;
    const prev = el.textContent;
    el.textContent = t("{n} selected", { n: fmtInt(n) });
    el.style.fontWeight = "bold";
    clearTimeout(_flashSelectionCount._t);
    _flashSelectionCount._t = setTimeout(() => {
        el.style.fontWeight = "";
        if (el.textContent === `${n} selected`) el.textContent = prev;
    }, 2500);
}

document.addEventListener("keydown", e => {
    if (e.key !== "a" && e.key !== "A") return;
    if (!(e.ctrlKey || e.metaKey) || e.altKey) return;
    // Never steal Ctrl+A from a text field.
    const t = e.target;
    if (t && (t.tagName === "INPUT" || t.tagName === "TEXTAREA" || t.isContentEditable)) return;
    // Only meaningful while a torrent list is the visible table.
    const hoard = document.getElementById("hoard-tbody");
    if (hoard && hoard.offsetParent) {
        e.preventDefault();
        _selectAllFiltered();
        return;
    }
    const race = document.getElementById("race-tbody");
    if (race && race.offsetParent) {
        e.preventDefault();
        _selectAllRace();
    }
});

// Race is served whole and filtered in the page (renderRaceTable), so its
// Ctrl+A is the rows the search box matches, picked as rows -- no filter for
// the daemon to resolve, unlike hoard.
function _selectAllRace() {
    const query = (document.getElementById("race-search")?.value || "").trim().toLowerCase();
    const torrents = _raceTorrents || [];
    const matched = query ? torrents.filter(t => _searchMatches(t, query)) : torrents;
    if (!matched.length) return;
    _hideCtxMenu();
    _clearSelection();
    for (const t of matched) {
        const agent = t.agent || "local";
        _selected.set(_selKeyOf(t.info_hash, agent), { hash: t.info_hash, mode: "race", agent: agent });
    }
    _anchorHash = null;
    _updateRowHighlights();
}

// The button beside the filter count: Ctrl+A for a phone, which has none.
// Nothing selected, it selects what Ctrl+A would on that list; something
// selected, it clears the selection, the only other way being a click on
// empty space or Escape, neither of which a phone offers either.
function toggleSelectAll(view) {
    if (_selCount() > 0) {
        // The document's click handler stops at this button now, so the
        // actions menu it used to close is closed here.
        _hideCtxMenu();
        _clearSelection();
        _anchorHash = null;
        _updateRowHighlights();
        return;
    }
    if (view === "hoard") _selectAllFiltered();
    else _selectAllRace();
}

// Its label follows the selection: called by every highlight refresh, which
// is what every selection change ends with.
function _syncSelectAllButtons() {
    const n = _selCount();
    for (const id of ["race-select-all", "hoard-select-all"]) {
        const b = document.getElementById(id);
        if (!b) continue;
        b.textContent = n > 0 ? t("Clear selection ({n})", { n: fmtInt(n) }) : t("Select all");
    }
    for (const id of ["race-sel-actions", "hoard-sel-actions"]) {
        const b = document.getElementById(id);
        if (b) b.style.display = n > 0 ? "" : "none";
    }
}

// The Actions button: the menu a right-click on a row opens, under the button.
// iOS Safari fires no contextmenu on a long press, so without it a phone could
// select but never act. The click must not reach the document, whose click
// handler closes the menu it just opened.
function openSelectionActions(e, btn) {
    e.stopPropagation();
    if (_selCount() === 0) return;
    const r = btn.getBoundingClientRect();
    _showCtxMenu(r.left, r.bottom + 4);
}
// end of the select-all button

function handleRowClick(e, hash, mode) {
    const row = e.target.closest(".t-row");
    const key = row ? _rowSelKey(row) : _selKeyOf(hash, "local");
    const entry = row ? _selEntry(row) : { hash: hash, mode: mode, agent: "local" };
    if (e.shiftKey && _anchorHash) {
        // Range selection: all .t-row between the anchor and the clicked row
        const rows = [...document.querySelectorAll(".t-row")];
        const aIdx = rows.findIndex(r => _rowSelKey(r) === _anchorHash);
        const bIdx = rows.findIndex(r => _rowSelKey(r) === key);
        if (aIdx !== -1 && bIdx !== -1) {
            const lo = Math.min(aIdx, bIdx);
            const hi = Math.max(aIdx, bIdx);
            // Keep only the range selection (like Windows Explorer)
            _clearSelection();
            for (let i = lo; i <= hi; i++) {
                _selected.set(_rowSelKey(rows[i]), _selEntry(rows[i]));
            }
        }
        _updateRowHighlights();
        return;
    }
    if (e.ctrlKey || e.metaKey) {
        _selSeq++;
        if (_selAll) {
            // Over a Ctrl+A, a Ctrl+click takes a row out, or puts it back.
            if (_selAll.exclude.has(key)) _selAll.exclude.delete(key);
            else _selAll.exclude.set(key, { hash: entry.hash, agent: entry.agent, mode: entry.mode || "" });
        } else if (_selected.has(key)) _selected.delete(key);
        else _selected.set(key, entry);
        _anchorHash = key;
        _updateRowHighlights();
        return;
    }
    _clearSelection();
    _selected.set(key, entry);
    _anchorHash = key;
    _updateRowHighlights();
    requestAnimationFrame(() => {
        if (mode === "race") showDetail(hash, entry.agent);
        else showHoardDetail(hash, entry.agent);
    });
}

function handleRowContextMenu(e, hash, mode) {
    e.preventDefault();
    const row = e.target.closest(".t-row");
    const key = row ? _rowSelKey(row) : _selKeyOf(hash, "local");
    if (!_isKeySelected(key, row)) {
        _clearSelection();
        _selected.set(key, row ? _selEntry(row) : { hash: hash, mode: mode, agent: "local" });
        _updateRowHighlights();
    }
    _showCtxMenu(e.clientX, e.clientY);
}

function _updateRowHighlights() {
    document.querySelectorAll(".t-row").forEach(row => {
        row.classList.toggle("row-selected", _isKeySelected(_rowSelKey(row), row));
    });
    _syncSelectAllButtons();
}

function _showCtxMenu(x, y) {
    const menu = document.getElementById("ctx-menu");
    _selSeq++;
    const count = _selCount();
    // Over a filter, the rows are not in the page: offer every action and let
    // the daemon skip what does not apply to a given torrent.
    const bulk = !!_selAll;
    for (const id of ["ctx-copy-passkey", "ctx-edit-announce"]) {
        const item = document.getElementById(id);
        if (item) item.style.display = (id === "ctx-edit-announce" ? count > 0 : !bulk && count === 1) ? "" : "none";
    }
    document.getElementById("ctx-label").textContent =
        tp(count, "{n} torrent selected", "{n} torrents selected");
    // Changing category works on both engines now: the category carries the
    // engine its torrents belong in, so setting one on a race torrent is how
    // it is handed to the hoard, and moving the files is a background job
    // either way. It used to be hoard-only, and the item was hidden here.
    const anyHoard = bulk || [..._selected.entries()].some(([, v]) => _selMode(v) === "hoard");
    const catItem = document.getElementById("ctx-change-category");
    if (catItem) catItem.style.display = "";
    const catMoveItem = document.getElementById("ctx-change-category-move");
    if (catMoveItem) catMoveItem.style.display = "";
    const rcItem = document.getElementById("ctx-recheck");
    if (rcItem) rcItem.style.display = anyHoard ? "" : "none";
    const tgItem = document.getElementById("ctx-edit-tags");
    if (tgItem) tgItem.style.display = anyHoard ? "" : "none";
    // Force download applies to incomplete hoard torrents only: a pin buys a
    // download slot, so it says nothing about one that has finished.
    const hoardSel = [..._selected.values()].filter(v => _selMode(v) === "hoard").map(v => _selHash(v));
    const incomplete = hoardSel.filter(h => {
        const row = _hoardAllTorrents.find(x => x.info_hash === h);
        return row && (row.progress || 0) < 1;
    });
    const pinItem = document.getElementById("ctx-pin");
    const unpinItem = document.getElementById("ctx-unpin");
    if (pinItem) pinItem.style.display = bulk || incomplete.some(h => !_hoardPinned.has(h)) ? "" : "none";
    if (unpinItem) unpinItem.style.display = bulk || hoardSel.some(h => _hoardPinned.has(h)) ? "" : "none";
    // Offer whichever of Pause/Resume the selection can actually act on. A
    // mixed selection gets both.
    const intents = [..._selected.values()].map(v => _isUserPaused(_selHash(v)));
    const anyPaused = bulk || intents.some(v => v === true || v === null);
    const anyRunning = bulk || intents.some(v => v === false || v === null);
    const pItem = document.getElementById("ctx-pause");
    if (pItem) pItem.style.display = anyRunning ? "" : "none";
    const rItem = document.getElementById("ctx-resume");
    if (rItem) rItem.style.display = anyPaused ? "" : "none";
    _refreshOrderMarks();
    _applyCtxGroups();
    _hideCtxSubmenu();

    menu.style.left = x + "px";
    menu.style.top = y + "px";
    menu.style.display = "block";
    _clampCtxMenuToViewport();

    // Refresh in the background, then re-apply: the first open of a session
    // would otherwise decide on an empty list and hide the Agent group until
    // the menu was opened a second time.
    _refreshCtxNodes().then(() => {
        if (document.getElementById("ctx-menu").style.display === "block") {
            _applyCtxGroups();
            _clampCtxMenuToViewport();
        }
    });
}

// _applyCtxGroups decides which groups the current selection can act on.
function _applyCtxGroups() {
    // The Agent group only exists when there is somewhere to send a torrent.
    // On a single-engine install it is not greyed out, it is absent: an action
    // that can never apply is noise in a menu this size.
    //
    // "Somewhere" now includes this machine's other engines. One agent is one
    // engine, so sending a torrent from local-hoard to local-vpn7 is a real
    // move -- it changes which tunnel that torrent seeds through -- and it was
    // the whole point of adding engines. This used to filter on kind and hid
    // the group entirely on a node with no remote agent, which is every node
    // that runs several engines and nothing else.
    // Shown as soon as one node is declared. It used to be decided from
    // `/api/agents`, whose entries carry no `name`, so the test was against an
    // always-empty list and the group's fate had nothing to do with the fleet.
    // Or as soon as this node has a second engine -- every default install
    // has two (race and hoard). 4.3 required a declared node, so the only UI
    // way to move a torrent between local engines was hidden on most setups.
    const showNodes = (_ctxNodes || []).length > 0 || _ctxLocalEngines > 1;
    const nodeGrp = document.getElementById("ctx-grp-node");
    const nodeSep = document.getElementById("ctx-sep-node");
    if (nodeGrp) nodeGrp.style.display = showNodes ? "" : "none";
    if (nodeSep) nodeSep.style.display = showNodes ? "" : "none";

    // A group whose every item is hidden must hide its heading too, or the
    // menu shows a title introducing nothing.
    document.querySelectorAll("#ctx-menu .ctx-group").forEach(grp => {
        if (grp.id === "ctx-grp-node") return; // decided above
        const anyVisible = [...grp.querySelectorAll(".ctx-item")]
            .some(it => it.style.display !== "none");
        grp.style.display = anyVisible ? "" : "none";
    });
}

// Known nodes, cached so opening the menu stays synchronous.
async function _refreshCtxNodes() {
    try {
        const engines = await api("/api/engines");
        if (Array.isArray(engines)) _ctxLocalEngines = engines.length;
    } catch (e) { /* keep the previous count */ }
    try {
        const list = await api("/api/nodes");
        if (Array.isArray(list)) _ctxNodes = list;
    } catch (e) {
        // Leave the previous list in place: a failed poll is not evidence that
        // the fleet went away, and blanking it would make the menu flicker.
    }
}

// The ENGINES a selection can be sent to, grouped by the node that hosts them.
//
// A torrent always lives in an engine; the node only says where that engine
// runs. Offering "a node" was the wrong shape -- it left the daemon to guess
// which engine, and a category can only name a MODE, never the third engine of
// a multi-tunnel host.
//
// Replaces the agent picker, which was dead twice over: it read `/api/agents`,
// whose entries carry no `name`, so the list filtered itself empty and always
// said "no other agent to send to"; and it posted to `/api/jobs/move-remote`,
// which refuses every request. Neither failure showed.
async function _showEnginePicker(ev, then) {
    if (ev) ev.stopPropagation();
    const anchor = ev && ev.currentTarget;
    if (_selCount() === 0) return;

    let nodes = [], locals = [];
    try { nodes = await api("/api/nodes"); } catch (e) { nodes = []; }
    try { locals = await api("/api/engines"); } catch (e) { locals = []; }

    const esc = s => String(s).replace(/[&<>"\']/g, ch =>
        ({"&":"&amp;","<":"&lt;",">":"&gt;","\"":"&quot;","\'":"&#39;"}[ch]));

    let items = "";

    // This node's own engines come first, and they are the common case: moving
    // hoard to a VPN-bound engine to change which tunnel a torrent seeds from
    // costs nothing, because both engines read the same files.
    //
    // DUPLICATE to an engine here points a second engine at the SAME files, in
    // seed mode: the daemon refuses it until the source copy is complete.
    // Over a filter the rows are not in the page: treat it as this node's, and
    // the daemon skips any copy that turns out to live elsewhere.
    const sources = new Set([..._selected.values()].map(v => _selAgent(v)));
    // Local destinations only make sense for a selection that is HERE. Moving a
    // remote row to a local engine would act on this node's own copy -- which
    // may be a different torrent, or none at all. Bringing one back is a handoff
    // in the other direction, and the far side would have to push it.
    const allHere = [..._selected.values()].every(v => {
        const a = _selAgent(v);
        return a === "local" || a.startsWith("local-");
    });
    // Where the selection sits, when it agrees on one place.
    const only = sources.size === 1 ? [...sources][0] : "";
    // The node is the longest declared name the agent starts with: a node
    // called "nas-2" was split at its first hyphen and looked up as "nas".
    const _nodeOf = a => (nodes || []).map(n => String(n.name))
        .filter(n => a.startsWith(n + "-")).sort((x, y) => y.length - x.length)[0] || "";
    const fromNode = (!allHere && only) ? _nodeOf(only) : "";
    const fromEngine = fromNode ? only.slice(fromNode.length + 1)
        : (only.startsWith("local-") ? only.slice(6) : "");

    const localTargets = (locals || []).filter(e => !sources.has("local-" + e.id));
    if (localTargets.length) {
        items += `<div class="ctx-label">${t("This node")}</div>`;
        for (const e of localTargets) {
            if (!allHere) {
                // The selection lives elsewhere: bringing it here is a pull, the
                // exact mirror of a handoff. The metainfo comes over HTTP, the
                // data over BitTorrent, and only the direction of the dial
                // differs -- easier, in fact, since the far side's address IS
                // the node URL and needs no working out.
                if (!fromNode) continue;
                items += `<div class="ctx-item" data-n="${esc(fromNode)}" data-fe="${esc(fromEngine)}" data-e="${esc(e.id)}" data-on-click="_fetchFromNode(this.dataset.n, this.dataset.fe, this.dataset.e)">local-${esc(e.id)} <span class="sr-desc">(${t("bring it here")})</span></div>`;
            } else if (then === "remove") {
                items += `<div class="ctx-item" data-e="${esc(e.id)}" data-on-click="_moveToLocalEngine(this.dataset.e)">local-${esc(e.id)} <span class="sr-desc">(${t("here, no copy")})</span></div>`;
            } else {
                // Seed the same files from a second engine: its own peer_id,
                // its own port, its own tunnel. Nothing is copied on disk --
                // both engines are pointed at the same payload -- so what this
                // buys is a second identity in the swarm, which is what pays
                // when the tunnel saturates before the leechers do.
                items += `<div class="ctx-item" data-e="${esc(e.id)}" data-on-click="_copyToLocalEngine(this.dataset.e)">local-${esc(e.id)} <span class="sr-desc">(${t("same files, second identity")})</span></div>`;
            }
        }
    }
    for (const n of nodes) {
        const h = n.health || {};
        items += `<div class="ctx-label">${esc(n.name)}</div>`;
        if (!h.online) {
            // Named and refused rather than hidden: "why is it not in the list"
            // is the question hiding it would create.
            items += `<div class="ctx-item ctx-disabled">${t("offline")}</div>`;
            continue;
        }
        const engines = h.engines || [];
        if (!engines.length) {
            items += `<div class="ctx-item ctx-disabled">${t("no engine")}</div>`;
            continue;
        }
        for (const e of engines) {
            // Not the engine it already sits on.
            if (sources.has(n.name + "-" + e)) continue;
            if (!allHere && n.name === fromNode) {
                // Its own node's other engines: that node's local move, relayed.
                // Nothing crosses the wire -- its engines share its filesystem
                // exactly as ours do, and pulling the payload here to push it
                // back would be absurd.
                if (then !== "remove") continue;
                items += `<div class="ctx-item" data-n="${esc(n.name)}" data-e="${esc(e)}" data-on-click="_moveOnNode(this.dataset.n, this.dataset.e)">${esc(n.name)}-${esc(e)} <span class="sr-desc">(${t("there, no copy")})</span></div>`;
            } else if (allHere) {
                items += `<div class="ctx-item" data-n="${esc(n.name)}" data-e="${esc(e)}" data-then="${esc(then)}" data-on-click="_sendToEngineSelected(this.dataset.n, this.dataset.e, this.dataset.then)">${esc(n.name)}-${esc(e)}</div>`;
            }
        }
    }
    if (!items) items = `<div class="ctx-label">${t("Nowhere else to send it.")}</div>`;

    const verb = then === "remove" ? t("Move to engine") : t("Duplicate to engine");
    const label = verb + ": " + tp(_selCount(), "{n} torrent", "{n} torrents");
    _openCtxSubmenu(
        `<div class="ctx-label">${label}</div>` +
        `<div class="ctx-separator"></div>` +
        `<div class="ctx-scroll">${items}</div>`, anchor);
}

/// Bring a remote torrent here.
///
/// The mirror of a handoff: this node adds the torrent and is told the far side
/// holds the data. Nothing is relayed through the API -- the bytes arrive over
/// BitTorrent, hash-checked piece by piece like any other transfer.
async function _fetchFromNode(nodeName, fromEngine, engine) {
    _hideCtxMenu();
    const j = await _runSelection("node-fetch", { node: nodeName, from_engine: fromEngine, engine: engine }, t("Bring here"));
    if (!j) return;
    const ok = (j.tally && j.tally.ok) || 0;
    // Failures and their errors are on the progress panel already.
    _bulkNote(j, j.failed ? "" : t("Fetching {ok} into \"{target}\" from \"{node}\".", { ok: ok, target: "local-" + engine, node: nodeName }), { info: true });
    fetchHoardPage(true);
}

/// Move a torrent between two engines of the node that already holds it.
async function _moveOnNode(nodeName, engine) {
    _hideCtxMenu();
    const j = await _runSelection("node-move", { node: nodeName, engine: engine }, t("Move to engine"));
    if (!j) return;
    const ok = (j.tally && j.tally.ok) || 0;
    _bulkNote(j, j.failed ? "" : t("Moved {ok} to \"{target}\". The files did not move.", { ok: ok, target: nodeName + "-" + engine }), { info: true });
    fetchHoardPage(true);
}

/// Seed the selection from a second engine of this node.
///
/// No transfer and no second copy on disk. The daemon adds it in seed mode,
/// because the data is there and already verified.
async function _copyToLocalEngine(engine) {
    _hideCtxMenu();
    const j = await _runSelection("copy", { engine: engine }, t("Duplicate to engine"));
    if (!j) return;
    const ok = (j.tally && j.tally.ok) || 0;
    _bulkNote(j, j.failed ? "" : t("Seeding {ok} more from \"{target}\". Same files, second identity in the swarm.", { ok: ok, target: "local-" + engine }), { info: true });
    fetchHoardPage(true);
    updateRaceTorrents();
}

/// Move the selection to another engine of THIS node.
///
/// Instant and lossless: nothing is transferred, the files do not move, only
/// ownership changes. Separate from the handoff on purpose -- sending the same
/// request over the network would copy bytes that are already in the right
/// place.
async function _moveToLocalEngine(engine) {
    _hideCtxMenu();
    const j = await _runSelection("move-engine", { engine: engine }, t("Move to engine"));
    if (!j) return;
    const ok = (j.tally && j.tally.ok) || 0;
    _bulkNote(j, j.failed ? "" : t("Moved {ok} to \"{target}\". The files did not move.", { ok: ok, target: "local-" + engine }), { info: true });
    _scheduleHoardRender();
    fetchHoardPage(true);
}

/// `then` is "keep" to duplicate and "remove" to move.
///
/// A move cannot delete anything now: the target receives the metainfo long
/// before the bytes. The daemon waits for the far side to report complete and
/// only then drops the local copy, and it fails safe -- a timeout or a restart
/// leaves both copies, which is a duplicate to clean up rather than data gone.
async function _sendToEngineSelected(nodeName, engine, then) {
    _hideCtxMenu();
    // The daemon reads each torrent's category from its store: the far side
    // routes by category, and one it does not know would land it in the wrong tier.
    const j = await _runSelection("handoff", { node: nodeName, engine: engine || undefined, then: then }, t("Send to engine"));
    if (!j) return;
    const sent = (j.tally && j.tally.ok) || 0;
    const target = nodeName + "-" + engine;
    if (j.failed) {
        _bulkNote(j, "");
    } else if (then === "remove") {
        _bulkNote(j, t("Sent {ok} to \"{target}\". The local copy goes once the far side reports complete.",
            { ok: sent, target: target }), { info: true });
    } else {
        _bulkNote(j, t("Sent {ok} to \"{target}\". They fetch the data from here; this node keeps its copy.",
            { ok: sent, target: target }), { info: true });
    }
}

// Re-position the ctx-menu so it fits inside the viewport. Called on
// initial open and after any innerHTML swap (e.g. switching to the
// category picker which is taller than the actions view).
function _clampCtxMenuToViewport() {
    const menu = document.getElementById("ctx-menu");
    requestAnimationFrame(() => {
        const r = menu.getBoundingClientRect();
        const margin = 8;
        const vw = window.innerWidth;
        const vh = window.innerHeight;
        if (r.right > vw - margin) {
            menu.style.left = Math.max(margin, vw - r.width - margin) + "px";
        }
        if (r.bottom > vh - margin) {
            menu.style.top = Math.max(margin, vh - r.height - margin) + "px";
        }
        if (r.left < margin) menu.style.left = margin + "px";
        if (r.top < margin) menu.style.top = margin + "px";
    });
}

function _hideCtxMenu() {
    _passkeyChoices = [];
    document.getElementById("ctx-menu").style.display = "none";
    _hideCtxSubmenu();
}

function _hideCtxSubmenu() {
    const sub = document.getElementById("ctx-submenu");
    if (sub) sub.style.display = "none";
    _ctxSubAnchor = null;
}

// _openCtxSubmenu shows a second panel BESIDE the first, rather than replacing
// its contents.
//
// Swapping the menu in place cost the reader their bearings: the actions they
// came from vanished, and getting back needed a "Back" row that exists only
// because of the swap. A cascading panel keeps the parent on screen, so the
// choice being made stays visibly attached to the action that opened it.
// The row the open submenu belongs to. Kept so a submenu that re-renders
// itself (adding a tag re-opens the tag panel) stays where it was.
let _ctxNodes = [];
let _ctxLocalEngines = 0;
let _ctxSubAnchor = null;

function _openCtxSubmenu(html, anchor) {
    const main = document.getElementById("ctx-menu");
    const sub = document.getElementById("ctx-submenu");
    if (!main || !sub) return;
    if (anchor) _ctxSubAnchor = anchor;
    sub.innerHTML = html;
    // Measure before showing: the panel's size decides which side it opens on,
    // and a visible reflow would flash it in the wrong place first.
    sub.style.visibility = "hidden";
    sub.style.display = "block";
    sub.style.left = "0px";
    sub.style.top = "0px";
    requestAnimationFrame(() => {
        const m = main.getBoundingClientRect();
        const r = sub.getBoundingClientRect();
        const margin = 8;
        // Sit against the parent's right edge, overlapping its border by a
        // pixel so the two panels read as one object.
        let left = m.right - 1;
        if (left + r.width > window.innerWidth - margin) {
            left = m.left - r.width + 1;   // no room on the right: open left
        }
        if (left < margin) left = margin;
        // Line the panel up with the row that opened it, the way a cascading
        // menu does: aligning on the parent's top edge puts the panel nowhere
        // near the item clicked once the menu is tall. The 4px lifts it by the
        // panel's own vertical padding so the two rows read level.
        const a = _ctxSubAnchor;
        let top = m.top;
        if (a && document.contains(a)) {
            top = a.getBoundingClientRect().top - 4;
        }
        if (top < margin) top = margin;
        if (top + r.height > window.innerHeight - margin) {
            top = Math.max(margin, window.innerHeight - r.height - margin);
        }
        sub.style.left = left + "px";
        sub.style.top = top + "px";
        sub.style.visibility = "";
    });
}

// Only explicit credential parameters or a key adjacent to /announce qualify.
// Never guess a passkey from an arbitrary path or show it in a menu label.
function _announcePasskey(raw) {
    try {
        const url = new URL(raw);
        for (const name of ["passkey", "authkey", "torrent_pass", "key", "auth"]) {
            const value = url.searchParams.get(name);
            if (value) return value;
        }
        const parts = url.pathname.split("/").filter(Boolean).map(decodeURIComponent);
        const i = parts.findIndex(p => /^announce(?:\.php)?$/i.test(p));
        if (i < 0) return null;
        for (const value of [parts[i + 1], parts[i - 1]]) {
            if (value && /^[a-zA-Z0-9_-]{16,}$/.test(value)) return value;
        }
    } catch (_) {}
    return null;
}

let _announceSelection = null;
function _editAnnounceSelected() {
    if (!_selAll && _selected.size === 1) {
        const entry = [..._selected.values()][0];
        _hideCtxMenu();
        openTrackerEditor(_selHash(entry), _selAgent(entry));
        return;
    }
    if (_selCount() === 0) return;
    _announceSelection = _selectionPayload();
    _hideCtxMenu();
    document.getElementById("announce-bulk-count").textContent = tp(_selCount(), "{n} torrent selected", "{n} torrents selected");
    document.getElementById("announce-bulk-from").value = "";
    document.getElementById("announce-bulk-to").value = "";
    document.getElementById("announce-bulk-error").textContent = "";
    document.getElementById("announce-bulk-modal").style.display = "flex";
}
function closeBulkAnnounce() {
    document.getElementById("announce-bulk-modal").style.display = "none";
    _announceSelection = null;
}
async function saveBulkAnnounce() {
    if (!_announceSelection) return;
    const from = document.getElementById("announce-bulk-from").value.trim();
    const to = document.getElementById("announce-bulk-to").value.trim();
    try {
        for (const raw of [from, to]) {
            const url = new URL(raw);
            if (!["http:", "https:", "udp:"].includes(url.protocol) || !url.hostname) throw new Error();
        }
    } catch (_) {
        document.getElementById("announce-bulk-error").textContent = t("Enter two valid announce URLs.");
        return;
    }
    const selection = _announceSelection;
    closeBulkAnnounce();
    await _runSelection("replace-announce", { from, to }, t("Replace announce URL"), selection);
}

let _passkeyChoices = [];
async function _showPasskeyPicker(ev) {
    if (ev) ev.stopPropagation();
    if (_selAll || _selected.size !== 1) return;
    const entry = [..._selected.values()][0];
    const anchor = ev && ev.currentTarget;
    const hash = _selHash(entry), agent = _selAgent(entry);
    _passkeyChoices = [];
    try {
        const q = agent && agent !== "local" ? `?agent=${encodeURIComponent(agent)}` : "";
        const res = await api(`/api/torrents/${hash}/trackers${q}`);
        // A late response must not reopen a dismissed menu or target another row.
        if (document.getElementById("ctx-menu").style.display === "none" ||
            _selAll || _selected.size !== 1 || [..._selected.values()][0] !== entry) return;
        _passkeyChoices = [...new Set((res.trackers || []).flat())].map(raw => {
            try { return { host: new URL(raw).host, key: _announcePasskey(raw) }; }
            catch (_) { return null; }
        }).filter(v => v && v.key);
        const html = _passkeyChoices.map((v, i) =>
            `<div class="ctx-item" data-index="${i}" data-on-click="_copyPasskeyChoice(Number(this.dataset.index))">${esc(v.host)} (${i + 1})</div>`).join("");
        _openCtxSubmenu(html || `<div class="ctx-label">${esc(t("No passkey found in the announce URLs."))}</div>`, anchor);
    } catch (_) {
        _hideCtxMenu();
        hydraNotify(t("Could not read the tracker list"));
    }
}

async function _copyPasskeyChoice(index) {
    const choice = _passkeyChoices[index];
    if (!choice) return;
    try {
        if (window.isSecureContext && navigator.clipboard) {
            await navigator.clipboard.writeText(choice.key);
        } else {
            const input = document.createElement("textarea");
            input.value = choice.key;
            input.style.position = "fixed";
            input.style.opacity = "0";
            document.body.appendChild(input);
            try {
                input.select();
                if (!document.execCommand("copy")) throw new Error("copy failed");
            } finally { input.remove(); }
        }
        _hideCtxMenu();
        hydraNotify(t("Passkey copied."));
    } catch (_) {
        _hideCtxMenu();
        hydraNotify(t("Could not copy the passkey."));
    } finally { _passkeyChoices = []; }
}

async function _showCategoryPicker(ev, move) {
    if (ev) ev.stopPropagation();
    const anchor = ev && ev.currentTarget;
    if (_selCount() === 0) return;
    let cats = [];
    try {
        cats = await api("/api/categories");
    } catch (err) {
        console.error("Failed to load categories", err);
        return;
    }
    const esc = s => String(s).replace(/[&<>"\']/g, ch =>
        ({"&":"&amp;","<":"&lt;",">":"&gt;","\"":"&quot;","\'":"&#39;"}[ch]));
    const items = cats.map(c => {
        const safeName = esc(c.name);
        const safePath = esc(c.save_path || "");
        return `<div class="ctx-item" data-name="${safeName}" data-move="${move ? "true" : "false"}" data-on-click="_changeCategorySelected(this.dataset.name, this.dataset.move === 'true')" title="${esc(safePath)}">${safeName}</div>`;
    }).join("");
    const verb = move ? t("Move to category") : t("Set category (no move)");
    const label = verb + ": " + tp(_selCount(), "{n} torrent", "{n} torrents");
    // Clearing the label had no control at all in 4.3. Only without a move:
    // "no category" names no save path to move to.
    const none = move ? "" :
        `<div class="ctx-item" data-on-click="_changeCategorySelected('', false)"><i>${t("No category")}</i></div>`;
    _openCtxSubmenu(
        `<div class="ctx-label">${label}</div>` +
        `<div class="ctx-separator"></div>` +
        `<div class="ctx-scroll">${none}${items}</div>`, anchor);
}

// _runMoveSelection runs a selection action that may move data (`category`,
// `location`) and asks, once for all of them, about the torrents whose move
// would break hardlinks. Resolves to the first job with the second run's
// outcomes merged into its counts (still carrying the progress panel to note
// on), or null when the selection could not start.
async function _runMoveSelection(action, params, label, selection) {
    const j = await _runSelection(action, params, label, selection);
    if (!j) return null;
    const tally = Object.assign({}, j.tally || {});
    let failed = j.failed || 0;
    const errors = [...(j.errors || [])];
    let panel = j._panel;

    // Torrents whose files are hardlinked elsewhere are not failures but a
    // question, asked once for all of them. The first run's panel is open on
    // "{n} waiting for your answer" while it is asked.
    const consent = j.consent || { items: [] };
    if (consent.items && consent.items.length) {
        const question = tp(consent.items.length,
            "{n} torrent cannot move without breaking hardlinks.",
            "{n} torrents cannot move without breaking hardlinks.", { n: consent.items.length })
            + "\n\n"
            + t("{files} file(s), {size}, are hardlinked elsewhere (usually the Sonarr or Radarr library). The target is on another filesystem, so copying them leaves a second full copy on disk.",
                { files: consent.files, size: formatBytes(consent.bytes) })
            + "\n\n" + t("Move them anyway?");
        const waiting = tally.needs_consent || 0;
        delete tally.needs_consent;
        if (await hydraConfirm(question)) {
            // The second run gets its own panel, which ends up showing both.
            if (panel && panel.shown) _bulkClose(panel);
            const again = await _runSelection(action, Object.assign({}, params, { allow_breaking_hardlinks: true }),
                label, { items: consent.items });
            if (again) {
                for (const [k, v] of Object.entries(again.tally || {})) tally[k] = (tally[k] || 0) + v;
                failed += again.failed || 0;
                errors.push(...(again.errors || []));
                panel = again._panel;
            } else if (waiting) {
                tally.left_in_place = waiting;
            }
        } else if (waiting) {
            tally.left_in_place = waiting;
        }
    }
    return Object.assign({}, j, { tally, failed, errors, _panel: panel });
}

async function _changeCategorySelected(catName, move) {
    _hideCtxMenu();
    const label = move ? t("Move to category") : t("Set category (no move)");
    // The daemon addresses each torrent on the engine that holds it and works
    // out the rest: relabel, hand over to the other engine, or move the payload.
    const params = { category: catName, move_files: !!move, allow_breaking_hardlinks: false };
    const j = await _runMoveSelection("category", params, label);
    if (!j) return;
    const moving = (j.tally && j.tally.moving) || 0;
    const graduating = (j.tally && j.tally.graduating) || 0;
    // Failures and their errors are on the progress panel already.
    if (moving > 0 || graduating > 0) {
        // A move runs in the background and can take hours, so say so rather
        // than leaving the row looking like nothing happened. A change of
        // engine (a graduation) stops the torrent while its data is copied;
        // 4.3 said it kept seeding in both cases.
        const parts = [];
        if (moving > 0) parts.push(tp(moving,
            "Moving {n} torrent to \"{cat}\" in the background. It keeps seeding while its data is copied; follow it in Jobs.",
            "Moving {n} torrents to \"{cat}\" in the background. They keep seeding while their data is copied; follow them in Jobs.",
            { n: moving, cat: catName }));
        if (graduating > 0) parts.push(tp(graduating,
            "Moving {n} torrent to \"{cat}\", which runs in another engine: it stops seeding while its data is copied, then carries on there as it was. Follow it in Jobs.",
            "Moving {n} torrents to \"{cat}\", which runs in another engine: they stop seeding while their data is copied, then carry on there as they were. Follow them in Jobs.",
            { n: graduating, cat: catName }));
        _bulkNote(j, parts.join(" "));
    } else {
        _bulkNote(j, "");
    }
    // A row whose payload is being moved keeps its category until the move
    // has finished, so the page is refetched rather than repainted.
    fetchHoardPage(true);
    updateRaceTorrents();
}

// Move the selection's data to a folder the operator types, category left as
// it is: a category per destination folder is what this saves (GitHub #4).
async function _setLocationSelected() {
    _hideCtxMenu();
    const count = _selCount();
    if (count === 0) return;
    const selection = _selectionPayload();
    // One torrent: start from where it is now, the usual edit being a folder
    // next to it. Several: they need not share a folder, so nothing to offer.
    let current = "";
    if (!_selAll && count === 1) {
        const v = [..._selected.values()][0];
        const h = _selHash(v);
        const rows = _selMode(v) === "race" ? _raceTorrents : _hoardAllTorrents;
        const row = (rows || []).find(x => x.info_hash === h);
        if (row) current = row.save_path || "";
    }
    const label = t("Set location");
    const location = await hydraPrompt(
        label + ": " + tp(count, "{n} torrent", "{n} torrents"),
        t("Absolute path of the folder to move the data to. The category does not change. A torrent with several files keeps its own folder inside this one."),
        current, t("Move"));
    if (location === null) return;
    const target = location.trim();
    if (!target || target === current.replace(/\/+$/, "")) return;
    const j = await _runMoveSelection("location", { location: target, allow_breaking_hardlinks: false }, label, selection);
    if (!j) return;
    const moving = (j.tally && j.tally.moving) || 0;
    if (moving > 0) {
        _bulkNote(j, tp(moving,
            "Moving {n} torrent to \"{path}\" in the background. It keeps seeding while its data is copied; follow it in Jobs.",
            "Moving {n} torrents to \"{path}\" in the background. They keep seeding while their data is copied; follow them in Jobs.",
            { n: moving, path: target }));
    } else {
        _bulkNote(j, "");
    }
    fetchHoardPage(true);
    updateRaceTorrents();
}

// ── Speed limits ──────────────────────────────────────────────────────────
//
// A torrent's own caps, in KiB/s here (bytes/s on the wire and in the qBit
// shim). The engine's cap sits above them and the narrower one binds, so the
// detail panel says which.

// "↑ 100 KiB/s · ↓ unlimited", from a detail payload (bytes/s, 0 = none).
function _limitsText(d) {
    const one = (own, engine) => {
        if (own > 0 && (!engine || own <= engine)) return formatSpeed(own);
        if (engine > 0) return formatSpeed(engine) + " (" + t("engine") + ")";
        return t("unlimited");
    };
    return "↑ " + one(d.upload_limit || 0, d.engine_upload_limit || 0) +
        " · ↓ " + one(d.download_limit || 0, d.engine_download_limit || 0);
}

// Two KiB/s fields, upload and download. Resolves to {up, down} -- each the
// text typed, "" meaning "leave as it is" -- or null when cancelled.
function _hydraPromptLimits(title, body, up, down) {
    const shown = hydraDialog(title, body, [
        { label: t("Apply"), value: true, kind: "keep" },
        { label: t("Cancel"), value: false, kind: "cancel" },
    ]);
    const field = (label, value) => {
        const wrap = document.createElement("label");
        wrap.style.cssText = "display:block;margin-top:10px";
        wrap.textContent = label;
        const input = document.createElement("input");
        input.type = "number";
        input.min = "0";
        input.step = "1";
        input.value = value;
        input.style.cssText = "display:block;width:100%;box-sizing:border-box;margin-top:4px;font-family:monospace";
        input.addEventListener("keydown", e => { if (e.key === "Enter") { e.preventDefault(); _hydraModalClose(true); } });
        wrap.appendChild(input);
        document.getElementById("hydra-modal-body").appendChild(wrap);
        return input;
    };
    const u = field(t("Upload limit (KiB/s)"), up);
    const d = field(t("Download limit (KiB/s)"), down);
    u.focus();
    u.select();
    return shown.then(v => v === true ? { up: u.value.trim(), down: d.value.trim() } : null);
}

// ── Download order ────────────────────────────────────────────────────────
//
// Sequential and first/last piece first are ticked when every selected
// torrent has them on; a click sets the opposite on the whole selection. The
// state is read from the daemon when the menu opens: the list rows do not
// carry it, and a selection over a filter (or a large one) is not read at
// all -- it shows unticked, and a click turns the setting on.
const _ORDER_MARK_MAX = 50;
const _orderMarks = { sequential: false, first_last_piece: false, seed_only: false };
let _orderMarksReq = 0;

async function _refreshOrderMarks() {
    const req = ++_orderMarksReq;
    const paint = () => {
        const s = document.getElementById("ctx-seq-dl-mark");
        const f = document.getElementById("ctx-first-last-mark");
        if (s) s.textContent = _orderMarks.sequential ? "✓" : "";
        if (f) f.textContent = _orderMarks.first_last_piece ? "✓" : "";
        const so = document.getElementById("ctx-seed-only-mark");
        if (so) so.textContent = _orderMarks.seed_only ? "✓" : "";
    };
    _orderMarks.sequential = false;
    _orderMarks.first_last_piece = false;
    _orderMarks.seed_only = false;
    paint();
    const count = _selCount();
    if (_selAll || count === 0 || count > _ORDER_MARK_MAX) return;
    const hashes = [..._selected.values()].map(v => _selHash(v));
    let seq = true, fl = true, so = true;
    for (const h of hashes) {
        try {
            const r = await api(`/api/torrents/${encodeURIComponent(h)}/download-order`);
            const c = (r.copies || [])[0];
            if (!c) { seq = fl = so = false; break; }
            seq = seq && !!c.sequential;
            fl = fl && !!c.first_last_piece;
            const o = await api(`/api/torrents/${encodeURIComponent(h)}/seed-only`);
            so = so && !!((o.copies || [])[0] || {}).seed_only;
        } catch (_) { seq = fl = so = false; break; } // a remote row: unticked
        if (!seq && !fl && !so) break;
    }
    if (req !== _orderMarksReq) return;
    _orderMarks.sequential = seq;
    _orderMarks.first_last_piece = fl;
    _orderMarks.seed_only = so;
    paint();
}

// Seed only: ticked when every selected torrent has it; a click sets the
// opposite on the whole selection. The torrent keeps serving what it holds and
// never downloads the rest, so it stays incomplete by choice.
async function _toggleSeedOnlySelected() {
    _hideCtxMenu();
    if (_selCount() === 0) return;
    const on = !_orderMarks.seed_only;
    const j = await _runSelection("seed_only", { seed_only: on }, t("Seed only (never download)"));
    if (j) _bulkNote(j, "");
}

async function _toggleOrderSelected(key) {
    _hideCtxMenu();
    if (_selCount() === 0) return;
    const on = !_orderMarks[key];
    const label = key === "sequential" ? t("Sequential download") : t("First/last piece first");
    const j = await _runSelection("download_order", { [key]: on }, label);
    if (j) _bulkNote(j, "");
}

async function _limitRateSelected() {
    _hideCtxMenu();
    const count = _selCount();
    if (count === 0) return;
    const selection = _selectionPayload();
    // One torrent: start from its current caps. Several: they need not share
    // one, so the fields start empty, which leaves each torrent's as it is.
    let up = "", down = "";
    if (!_selAll && count === 1) {
        const h = _selHash([..._selected.values()][0]);
        try {
            const r = await api(`/api/torrents/${encodeURIComponent(h)}/limits`);
            const c = (r.copies || [])[0];
            if (c) { up = String(c.up_kib); down = String(c.down_kib); }
        } catch (_) { /* a remote row: start empty */ }
    }
    const label = t("Limit rate");
    const v = await _hydraPromptLimits(
        label + ": " + tp(count, "{n} torrent", "{n} torrents"),
        t("This torrent's own cap, in KiB/s. 0 = no cap of its own (the engine's still applies). Leave a field empty to keep its current value."),
        up, down);
    if (v === null) return;
    const num = s => (s === "" ? null : Math.max(0, Math.floor(Number(s))));
    const params = {};
    if (v.up !== "" && Number.isFinite(Number(v.up))) params.up_kib = num(v.up);
    if (v.down !== "" && Number.isFinite(Number(v.down))) params.down_kib = num(v.down);
    if (!("up_kib" in params) && !("down_kib" in params)) return;
    const j = await _runSelection("limits", params, label, selection);
    if (j) _bulkNote(j, "");
}

// ── Share limits ──────────────────────────────────────────────────────────
//
// qBittorrent's: a ratio and two times in minutes, past any of which the
// engine's share_limit_action applies. A torrent's own value: -2 = its
// engine's, -1 = none. The detail panel shows what is in force.

// "ratio 2 · 1440 min · inactive: none (stop)", from `share_limits` of a
// detail payload. Empty when it has none (an older node).
function _shareLimitsText(s) {
    if (!s || !s.effective) return "";
    const e = s.effective;
    const own = (v) => (v === -2 ? " (" + t("engine") + ")" : "");
    const parts = [];
    parts.push(t("ratio") + " " + (e.ratio >= 0 ? String(e.ratio) : t("none")) + own(s.ratio_limit));
    parts.push(t("seeding") + " " + (e.seeding_time >= 0 ? e.seeding_time + " min" : t("none")) + own(s.seeding_time_limit));
    parts.push(t("inactive") + " " + (e.inactive_seeding_time >= 0 ? e.inactive_seeding_time + " min" : t("none")) + own(s.inactive_seeding_time_limit));
    const any = e.ratio >= 0 || e.seeding_time >= 0 || e.inactive_seeding_time >= 0;
    return parts.join(" · ") + (any ? " → " + t(s.action || "stop") : "");
}

async function _shareLimitsSelected() {
    _hideCtxMenu();
    const count = _selCount();
    if (count === 0) return;
    const selection = _selectionPayload();
    let cur = { ratio_limit: "", seeding_time_limit: "", inactive_seeding_time_limit: "" };
    if (!_selAll && count === 1) {
        const h = _selHash([..._selected.values()][0]);
        try {
            const r = await api(`/api/torrents/${encodeURIComponent(h)}/share-limits`);
            const c = (r.copies || [])[0];
            if (c) cur = { ratio_limit: String(c.ratio_limit), seeding_time_limit: String(c.seeding_time_limit), inactive_seeding_time_limit: String(c.inactive_seeding_time_limit) };
        } catch (_) { /* a remote row: start empty */ }
    }
    const label = t("Share limits");
    const shown = hydraDialog(label + ": " + tp(count, "{n} torrent", "{n} torrents"),
        t("This torrent's own limits. -2 = its engine's, -1 = no limit. Times in minutes. Leave a field empty to keep its current value. A seed still owing its tracker's minimum seeding time is never stopped or removed."), [
        { label: t("Apply"), value: true, kind: "keep" },
        { label: t("Cancel"), value: false, kind: "cancel" },
    ]);
    const field = (lbl, value, step) => {
        const wrap = document.createElement("label");
        wrap.style.cssText = "display:block;margin-top:10px";
        wrap.textContent = lbl;
        const input = document.createElement("input");
        input.type = "number";
        input.min = "-2";
        input.step = step;
        input.value = value;
        input.style.cssText = "display:block;width:100%;box-sizing:border-box;margin-top:4px;font-family:monospace";
        input.addEventListener("keydown", e => { if (e.key === "Enter") { e.preventDefault(); _hydraModalClose(true); } });
        wrap.appendChild(input);
        document.getElementById("hydra-modal-body").appendChild(wrap);
        return input;
    };
    const r = field(t("Ratio limit"), cur.ratio_limit, "0.01");
    const s = field(t("Seeding time limit (minutes)"), cur.seeding_time_limit, "1");
    const i = field(t("Inactive seeding time limit (minutes)"), cur.inactive_seeding_time_limit, "1");
    r.focus();
    r.select();
    if ((await shown) !== true) return;
    const params = {};
    const read = (input, key, int) => {
        const v = input.value.trim();
        if (v === "" || !Number.isFinite(Number(v))) return;
        params[key] = int ? Math.trunc(Number(v)) : Number(v);
    };
    read(r, "ratio_limit", false);
    read(s, "seeding_time_limit", true);
    read(i, "inactive_seeding_time_limit", true);
    if (Object.keys(params).length === 0) return;
    const j = await _runSelection("share_limits", params, label, selection);
    if (j) _bulkNote(j, "");
}

document.addEventListener("click", e => {
    if (!e.target.closest("#ctx-menu") && !e.target.closest("#ctx-submenu")) _hideCtxMenu();
});

document.addEventListener("keydown", e => {
    if (e.key === "Escape") {
        _hideCtxMenu();
        _clearSelection();
        _updateRowHighlights();
        closeDetail();
        closeHoardDetail();
    }
});

document.addEventListener("click", e => {
    // ⚠ A target no longer in the page was replaced by its own click handler
    // -- a peer-table header redraws the header it sits in when it sorts -- so
    // `closest` finds no panel above it and the click read as "outside",
    // closing the panel the operator was sorting. Where it was, it is gone;
    // it was not outside.
    if (!e.target.isConnected ||
        e.target.closest(".t-row") ||
        e.target.closest("#torrent-detail") ||
        e.target.closest("#hoard-detail-panel") ||
        e.target.closest("#hoard-detail-toggle") ||
        e.target.closest("#hoard-detail-resizer") ||
        e.target.closest(".col-menu") ||
        e.target.closest("#ctx-menu") ||
        e.target.closest("#ctx-submenu") ||
        e.target.closest(".modal-overlay") ||
        e.target.closest("#bulk-dock") ||
        // Select all / Actions: a click that makes or acts on the selection
        // is not a click in empty space.
        e.target.closest(".btn-select-all")) return;
    _hideCtxMenu();
    _clearSelection();
    _updateRowHighlights();
    closeDetail();
    closeHoardDetail();
});

// Reannounce every selected torrent, and say what actually happened to each.
//
// The scheduler refuses a bump inside its sixty-second cooldown, and again
// while an announce for that hash is already in flight. Until 4.28.0 the route
// answered ok regardless and this loop read nothing back, so pressing
// Reannounce over a big selection could be a total no-op that looked like a
// success -- which is exactly how 540 `invalid passkey` rows survived a bulk
// reannounce on 2026-09-12. Reading the outcome is the point.
async function _reannounceSelected() {
    _hideCtxMenu();
    if (!_selCount()) return;
    // The progress panel says what happened to each, and opens on its own
    // for a refusal: "412 reannounced, 127 refused (cooldown)" is a different
    // instruction from "539 reannounced".
    await _runSelection("reannounce", {}, t("Reannounce"));
}

// Recheck = hash-check the torrent data on disk (engine verify), resuming
// from the verified state. Hoard-only: there is no race verify endpoint,
// and the ctx item is hidden unless the selection has hoard rows. The hoard
// verify route already forwards to the owning agent for remote torrents.
// Whether the user paused this torrent: true, false, or null when we cannot
// tell (only the hoard list is held in memory). The engine is authoritative —
// this just decides which menu entries are worth offering.
// What the row should say. "Stopped" is the user's own decision; "Queued" is a
// scheduler holding the torrent back, which is normal and temporary. Keeping
// them apart is the whole point of the intent flag, same split qBittorrent 5
// makes, so the words already mean what people expect.
function displayState(t) {
    // Broken wins over every other label: a torrent whose data cannot be read
    // is not merely stopped, and that is the one thing worth seeing at a glance.
    if (t.state === "error") {
        return {
            label: window.t("error"),
            cls: "state-error",
            title: t.torrent_error_msg || window.t("Its data could not be read"),
        };
    }
    // A check outranks the stop: the disk is being read, stopped or not, and the
    // row goes back to what it was by itself when the check ends. The figure is
    // how far the check has got, not `progress` (what the torrent holds).
    if (t.state === "checking_files" && t.check_queued) {
        // Behind other checks of the same disk: nothing read yet, and the
        // figure would only say 0 %.
        return {
            label: window.t("Waiting for check"),
            cls: "state-queued",
            title: window.t("Waiting for its turn on the disk: another check is reading it"),
        };
    }
    if (t.state === "checking_files") {
        const cp = typeof t.checking_progress === "number" ? t.checking_progress : null;
        const label = cp === null
            ? window.t("Checking")
            : window.t("Checking {pct}%", { pct: _pctText(cp) });
        return { label, cls: "state-checking", title: label };
    }
    if (t.user_paused || t.state === "stopped") {
        return { label: window.t("stopped"), cls: "state-paused", title: window.t("Stopped by you, survives a restart") };
    }
    if (t.state === "queued") {
        return { label: window.t("queued"), cls: "state-queued", title: window.t("Waiting for a slot") };
    }
    // Incomplete by choice: it serves what it holds and asks for nothing.
    if (t.state === "seed_only") {
        return {
            label: window.t("seed only"),
            cls: "state-active",
            title: window.t("Seed only: serves what it holds, never downloads the rest"),
        };
    }
    return {
        label: window.t(t.state),
        cls: t.state === "seeding" ? "state-active" : "state-checking",
        title: window.t(t.state),
    };
}

function _isUserPaused(hash) {
    const t = _hoardAllTorrents.find(x => x.info_hash === hash);
    // The state is the fresher signal: the list snapshot carries it on every
    // refresh, while user_paused only rides along with a full list fetch.
    //
    // A row under a check, queued or reading, is neither: paused underneath
    // it still has a check to call off, and only Stop does that. Answering
    // "paused" left such a row with Start alone and no way to cancel it.
    if (t && t.state === "checking_files") return null;
    return t ? (!!t.user_paused || t.state === "stopped") : null;
}

// Reflect a stop/start in the browser's copy right away, so the context menu
// offers the opposite action on the next right-click instead of waiting for
// the 30s list refresh to catch up.
function _markLocallyStopped(hashes, stopped) {
    const set = new Set(hashes);
    for (const t of _hoardAllTorrents) {
        if (!set.has(t.info_hash)) continue;
        t.user_paused = stopped;
        t.state = stopped ? "stopped" : "queued";
    }
    renderHoardTable();
    _renderHoardCounts();
}

// Stop or start the selection. This writes the user's intent: it outlives a
// restart and no scheduler will undo it.
//
// A Ctrl+A travels as its FILTER, and the daemon resolves it (selection.rs).
//
// ⚠⚠ It did once before, and on 2026-09-16 a start aimed at 70k torrents of one tracker
// started all 293k: the endpoint had no `filter` field, serde dropped
// it, and the empty hash list left behind meant the whole engine. What changed
// is the daemon side, not the idea: every body refuses a key it does not know,
// an empty selection is a refusal, the filter is resolved by the function that
// answers the list, and it carries the count the operator confirmed -- a
// filter that grew since is refused with the new number, and asked again.
const BULK_CONFIRM_THRESHOLD = 500;

async function _pauseSelected(paused) {
    _hideCtxMenu();
    const action = paused ? "stop" : "start";
    const n = _selCount();
    const selection = _selectionPayload();
    const explicit = !_selAll;
    const hoard = [..._selected.values()].filter(v => _selMode(v) === "hoard").map(v => _selHash(v));

    // Confirm anything big enough to be hard to undo.
    if (n > BULK_CONFIRM_THRESHOLD) {
        if (!await hydraConfirm(action === "stop"
            ? t("Stop {n} torrents?", { n: fmtInt(n) })
            : t("Start {n} torrents?", { n: fmtInt(n) }))) return;
    }
    const j = await _runSelection(action, {}, paused ? t("Stop") : t("Start"), selection);
    if (!j) return;
    // Rows repaint from what the daemon confirmed: a clean run marks the rows
    // in hand, anything else refetches rather than claim a state it may not have.
    if (explicit && !j.failed) _markLocallyStopped(hoard, paused);
    else fetchHoardPage(true);
    updateHoardStats();
}

// `_currentHoardFilter()` lived here until 2026-09-16 and fed a filter to an
// endpoint that silently dropped it. The filter is back, built by
// `_hoardFilterParams` -- the same function that builds the page's query -- and
// sent to `/api/selection/*`, which refuses what it does not understand.

async function _recheckSelected() {
    _hideCtxMenu();
    const j = await _runSelection("recheck", {}, t("Recheck"));
    if (!j) return;
    updateHoardStats();
}

// Download the selection: its .torrent files as a zip, its hashes, or a CSV.
//
// A real form POST into a hidden iframe, not fetch(): the browser writes a
// form's answer to disk as it streams, where fetch() would hold the whole
// zip -- tens of GB on a Ctrl+A over a large library -- in memory first.
async function _exportSelected(format) {
    _hideCtxMenu();
    if (!_selCount()) return;
    const selection = _selectionPayload();
    let strip = false;
    if (format === "zip") {
        const choice = await hydraDialog(
            t("Download .torrent files"),
            t("A private tracker's .torrent carries your passkey in its announce URL: whoever gets the file can announce as you.\n\nRemoving the trackers leaves the info hash unchanged."),
            [
                { label: t("Keep trackers"), value: "keep", kind: "keep" },
                { label: t("Remove trackers"), value: "strip", kind: "keep" },
                { label: t("Cancel"), value: null, kind: "cancel" },
            ]);
        if (!choice) return;
        strip = choice === "strip";
    }
    const form = document.createElement("form");
    form.method = "POST";
    // A form cannot set a header; the session cookie authenticates it.
    await ensureSession(true);
    form.action = "/api/torrents/export";
    form.target = "hydra-dl";
    form.style.display = "none";
    const field = (name, value) => {
        const i = document.createElement("input");
        i.type = "hidden";
        i.name = name;
        i.value = value;
        form.appendChild(i);
    };
    field("format", format);
    field("selection", JSON.stringify(selection));
    if (strip) field("strip_trackers", "1");
    document.body.appendChild(form);
    form.submit();
    form.remove();
}

// The settings page's jump links, and the close button of the enrolment card.
function scrollToSection(id) {
    const el = document.getElementById(id);
    if (el) el.scrollIntoView({ behavior: "smooth" });
}

function hideEnrolCard() {
    const el = document.getElementById("enrol-card");
    if (el) el.style.display = "none";
}

function _newTagKey(event) {
    if (event.key === "Enter") { event.preventDefault(); _addNewTagSelected(); }
}

// The tracker editor of the torrent whose detail panel is open, in the race
// list or in the hoard. Named, so a button can ask for it without the page
// having to read a variable out of a handler.
function _editTrackersOfOpenTorrent(which) {
    if (which === "hoard") openTrackerEditor(selectedHoardTorrent, selectedHoardTorrentAgent);
    else openTrackerEditor(selectedTorrent, selectedTorrentAgent);
}

// A download never loads into the iframe; a refusal does. Show it rather than
// let the click do nothing.
function _exportLoaded(frame) {
    let text = "";
    try { text = (frame.contentDocument && frame.contentDocument.body && frame.contentDocument.body.textContent) || ""; }
    catch (e) { return; }
    if (!text.trim()) return;
    let msg = text.trim();
    try { msg = JSON.parse(msg).error || msg; } catch (e) { /* not JSON: show as is */ }
    hydraNotify(t("Export failed"), msg);
}
{
    const dl = document.getElementById("hydra-dl");
    if (dl) dl.addEventListener("load", () => _exportLoaded(dl));
}

async function _removeSelected(deleteFiles) {
    _hideCtxMenu();
    const n = _selCount();
    const selection = _selectionPayload();
    const hashes = new Set([..._selected.values()].map(v => _selHash(v)));
    // Deleted files do not come back: that is asked from the first torrent on.
    if (deleteFiles || n > BULK_CONFIRM_THRESHOLD) {
        if (!await hydraConfirm(deleteFiles
            ? tp(n, "Remove {n} torrent and delete its files?", "Remove {n} torrents and delete their files?", { n: fmtInt(n) })
            : t("Remove {n} torrents?", { n: fmtInt(n) }), undefined, t("Remove"), true)) return;
    }
    const j = await _runSelection("remove", { delete_files: !!deleteFiles },
        deleteFiles ? t("Remove + delete files") : t("Remove torrent"), selection);
    _clearSelection();
    _updateRowHighlights();
    if (!j) return;
    if (hashes.has(selectedTorrent)) closeDetail();
    if (hashes.has(selectedHoardTorrent)) closeHoardDetail();
    fetchHoardPage(true);
    updateRaceTorrents();
    updateHoardStats();
    updateOverview();
}

async function refreshHoardDetail() {
    if (!selectedHoardTorrent) return;
    try {
        const q = selectedHoardTorrentAgent && selectedHoardTorrentAgent !== "local"
            ? `?agent=${encodeURIComponent(selectedHoardTorrentAgent)}` : "";
        const d = await api(`/api/hoard/torrents/${selectedHoardTorrent}${q}`);

        document.getElementById("h-detail-name").textContent = incoName(d);
        document.getElementById("h-detail-state").textContent = d.state === "checking_files" ? displayState(d).label : d.state;
        // Say why it broke, and what to do about it. Nothing clears this on its
        // own: the serve path is suspended, so no read will ever retry.
        const hErr = document.getElementById("h-detail-error");
        if (hErr) {
            if (d.state === "error" || d.torrent_error) {
                hErr.style.display = "";
                hErr.innerHTML = `<strong>${esc(window.t("This torrent cannot read its data"))}</strong>`
                    + `<div class="detail-error-msg">${esc(d.torrent_error_msg || window.t("unknown error"))}</div>`
                    + `<div class="detail-error-hint">${esc(window.t("Restore the files, then recheck to bring it back"))}</div>`;
            } else {
                hErr.style.display = "none";
                hErr.innerHTML = "";
            }
        }
        document.getElementById("h-detail-progress").textContent = _pctText(_barProgress(d)) + "%";
        _refreshContentWhileChecking(d, _activeHoardDetailTab, selectedHoardTorrent, "h-detail-content-body", "h-detail-content-summary", selectedHoardTorrentAgent, "hoard");
        document.getElementById("h-detail-size").textContent = formatBytes(d.total_size);
        document.getElementById("h-detail-downloaded").textContent = formatBytes(d.total_download);
        document.getElementById("h-detail-uploaded").textContent = formatBytes(d.total_upload);
        document.getElementById("h-detail-ratio").textContent = displayRatio(d).toFixed(4);
        document.getElementById("h-detail-path").textContent = incoPath(d.save_path);
        _detailPart("isolated", () => _renderIsolated("h-", d));
        document.getElementById("h-detail-hash").textContent = d.info_hash;
        _detailPart("pieces", () => renderPieceMap(d.pieces_have, d.pieces_avail, "h-detail-pieces-canvas", "h-detail-pieces-info", "h-detail-pieces-card", d.pieces_total));
        document.getElementById("h-detail-dl-speed").textContent = formatSpeed(d.download_rate);
        document.getElementById("h-detail-ul-speed").textContent = formatSpeed(d.upload_rate);
        document.getElementById("h-detail-limits").textContent = _limitsText(d);
        const _hsl = document.getElementById("h-detail-share-limits");
        if (_hsl) _hsl.textContent = _shareLimitsText(d.share_limits);
        document.getElementById("h-detail-avg-ul").textContent = formatSpeed(d.avg_upload_rate || 0);
        document.getElementById("h-detail-peers-count").textContent = d.num_peers;
        document.getElementById("h-detail-seeds-count").textContent = d.num_seeds;
        document.getElementById("h-detail-pieces").textContent = d.num_pieces;
        document.getElementById("h-detail-piece-size").textContent = formatBytes(d.piece_length);
        document.getElementById("h-detail-active-time").textContent = _addedAgo(d.added_time);
        document.getElementById("h-detail-seeding-time").textContent = formatDuration(d.seeding_time);

        _detailPart("peers", () => renderPeerRows("h-detail-peers-table", d.peers));

        // Same freeze as the race panel: never redraw a list being edited.
        if (trackerEditorIsOpen()) return;
        _detailPart("trackers", () => {
            const ttbody = document.getElementById("h-detail-trackers-tbody");
            if (d.trackers && d.trackers.length > 0) {
                ttbody.innerHTML = d.trackers.map(trackerRowHtml).join("");
            } else {
                ttbody.innerHTML = '<tr><td colspan="5" class="empty">' + t("No trackers") + '</td></tr>';
            }
        });
    } catch (e) {
        console.error("Failed to refresh hoard detail:", e);
    }
}

// A SEEDBOX peer badge and a single-torrent Remove dialog used to sit here.
// Nothing called either: no peer carries `is_seedbox`, and removal goes
// through the context menu's Remove group, which runs as a selection job.

// ─── Add torrent ────────────────────────────────────────

// Bencode decoder. Strings stay raw (Uint8Array) so we can decode them as
// UTF-8 only where they are meant to be text; `pieces` is binary.
function _bdecode(buf) {
    let i = 0;
    const dec = new TextDecoder("utf-8");
    function readInt(stop) {
        const j = buf.indexOf(stop, i);
        if (j < 0) throw new Error("truncated");
        const n = parseInt(dec.decode(buf.subarray(i, j)), 10);
        i = j + 1;
        return n;
    }
    function parse() {
        const c = buf[i];
        if (c === undefined) throw new Error("truncated");
        if (c === 0x69) { i++; return readInt(0x65); }            // i<n>e
        if (c === 0x6c) {                                          // l...e
            i++;
            const a = [];
            while (buf[i] !== 0x65) a.push(parse());
            i++;
            return a;
        }
        if (c === 0x64) {                                          // d...e
            i++;
            const o = {};
            while (buf[i] !== 0x65) {
                const k = parse();
                o[k instanceof Uint8Array ? dec.decode(k) : String(k)] = parse();
            }
            i++;
            return o;
        }
        const len = readInt(0x3a);                                 // <len>:<bytes>
        if (!(len >= 0)) throw new Error("bad string length");
        const out = buf.subarray(i, i + len);
        i += len;
        return out;
    }
    return parse();
}

function _btext(v) {
    if (v instanceof Uint8Array) { try { return new TextDecoder("utf-8").decode(v); } catch (_) { return ""; } }
    return v == null ? "" : String(v);
}

// Pull the human-readable summary out of a raw .torrent buffer.
function _torrentSummary(bytes) {
    const t = _bdecode(bytes);
    const info = t && t.info;
    if (!info) throw new Error(window.t("no info dictionary"));
    const name = _btext(info["name.utf-8"] || info.name);
    let files;
    if (Array.isArray(info.files)) {
        files = info.files.map(f => ({
            path: (f["path.utf-8"] || f.path || []).map(_btext).join("/"),
            length: f.length || 0,
        }));
    } else {
        files = [{ path: name, length: info.length || 0 }];
    }
    const trackers = [];
    const addTr = u => { const v = _btext(u); if (v && trackers.indexOf(v) < 0) trackers.push(v); };
    if (t.announce) addTr(t.announce);
    if (Array.isArray(t["announce-list"])) t["announce-list"].forEach(tier => (tier || []).forEach(addTr));
    return {
        name,
        files,
        total: files.reduce((a, f) => a + f.length, 0),
        trackers,
        pieceLength: info["piece length"] || 0,
        pieceCount: info.pieces instanceof Uint8Array ? Math.floor(info.pieces.length / 20) : 0,
        isPrivate: info.private === 1,
        comment: _btext(t.comment),
        createdBy: _btext(t["created by"]),
    };
}

const _PREVIEW_MAX_ROWS = 400;

function _previewCardHTML(fileName, sum) {
    const rows = sum.files.slice(0, _PREVIEW_MAX_ROWS).map(f =>
        `<div class="tp-file"><span class="tp-file-path">${esc(f.path)}</span><span class="tp-file-size">${formatBytes(f.length)}</span></div>`
    ).join("");
    const hidden = sum.files.length - _PREVIEW_MAX_ROWS;
    const more = hidden > 0 ? `<div class="tp-more">${tp(hidden, "and {n} more file", "and {n} more files")}</div>` : "";
    const meta = [
        tp(sum.files.length, "{n} file", "{n} files"),
        formatBytes(sum.total),
        sum.pieceLength ? t("{size} pieces ({n})", { size: formatBytes(sum.pieceLength), n: sum.pieceCount }) : "",
        sum.isPrivate ? t("private") : "",
    ].filter(Boolean).join(" · ");
    const trackers = sum.trackers.length
        ? `<div class="tp-trackers">${sum.trackers.slice(0, 8).map(u => esc(incoAnnounce(u))).join("<br>")}` +
          (sum.trackers.length > 8 ? "<br>" + t("and {n} more", { n: sum.trackers.length - 8 }) : "") + `</div>`
        : `<div class="tp-trackers">${t("no tracker (DHT only)")}</div>`;
    return `<details class="tp-card" open>
        <summary><span class="tp-name">${esc(sum.name || fileName)}</span><span class="tp-meta">${meta}</span></summary>
        <div class="tp-files">${rows}${more}</div>
        ${trackers}
    </details>`;
}

function _previewErrorHTML(fileName, msg) {
    return `<div class="tp-card tp-card-error"><span class="tp-name">${esc(fileName)}</span>` +
        `<span class="tp-meta">${t("not a readable .torrent, {err}", { err: esc(msg) })}</span></div>`;
}

function _previewEnabled() {
    return localStorage.getItem("hydra_add_preview") !== "0";
}

async function renderTorrentPreview() {
    const box = document.getElementById("torrent-preview");
    const input = document.getElementById("torrent-upload");
    if (!box || !input) return;
    const col = document.querySelector(".add-preview-col");
    const files = Array.from(input.files || []);
    if (!_previewEnabled()) {
        if (col) col.style.display = "none";
        box.innerHTML = "";
        return;
    }
    if (col) col.style.display = "";
    if (files.length === 0) {
        box.innerHTML = `<div class="tp-empty">Pick one or more .torrent files above to see what is inside them.` +
            ` They are read in your browser and nothing is sent until you press Add Torrent.</div>`;
        return;
    }
    box.innerHTML = `<div class="tp-head">Reading ${files.length} file${files.length > 1 ? "s" : ""}…</div>`;
    const cards = [];
    for (const f of files) {
        try {
            const buf = new Uint8Array(await f.arrayBuffer());
            cards.push(_previewCardHTML(f.name, _torrentSummary(buf)));
        } catch (err) {
            cards.push(_previewErrorHTML(f.name, err.message || String(err)));
        }
    }
    // The selection may have changed while we were reading.
    if (Array.from(input.files || []).length !== files.length) return;
    const head = files.length > 1 ? `<div class="tp-head">${files.length} torrents selected</div>` : "";
    box.innerHTML = head + cards.join("");
}

(function initTorrentPreview() {
    const input = document.getElementById("torrent-upload");
    const toggle = document.getElementById("torrent-preview-enabled");
    if (!input || !toggle) return;
    toggle.checked = _previewEnabled();
    toggle.addEventListener("change", () => {
        localStorage.setItem("hydra_add_preview", toggle.checked ? "1" : "0");
        renderTorrentPreview();
    });
    input.addEventListener("change", renderTorrentPreview);
    renderTorrentPreview();
})();


// The two per-add overrides of the Add form. They start on the daemon's own
// defaults so the form states what is going to happen instead of guessing it.
(async function initAddOptions() {
    const sub = document.getElementById("add-create-subfolder");
    const skip = document.getElementById("add-skip-recheck");
    if (!sub || !skip) return;
    try {
        const d = await api("/api/torrents/add-defaults");
        sub.checked = !!d.create_subfolder;
        skip.checked = !!d.skip_recheck;
        sub.dataset.ready = "1";
    } catch (_) {
        // Defaults unknown: send nothing rather than a guess (see below).
    }
})();

// A checkbox only overrides the daemon once the form knows what the daemon
// default is. Before that, sending its unchecked state would silently turn the
// setting off for that add.
function _addOverrides() {
    const sub = document.getElementById("add-create-subfolder");
    const skip = document.getElementById("add-skip-recheck");
    const paused = document.getElementById("add-start-paused");
    return {
        create_subfolder: (sub && sub.dataset.ready) ? sub.checked : undefined,
        skip_recheck: !!(skip && skip.checked),
        // Listed, with its trackers, announcing to none of them. Unlike the
        // other two this is not a daemon default to override: an unchecked box
        // means "start it", which is what an add has always done.
        start_paused: !!(paused && paused.checked),
    };
}

// A file drop only prepares the Add form. The explicit submit owns all uploads.
let _addEnginesRequest = 0;
let _addEngineFolders = new Map();
function _addDefaultFolder() {
    // Category placement stays on the server, including remote-node folders.
    if (document.getElementById("torrent-category").value) return "";
    return _addEngineFolders.get(document.getElementById("torrent-engine").value) || "";
}
function refreshAddFolder() {
    const input = document.getElementById("save-path");
    const folder = _addDefaultFolder();
    input.placeholder = folder || t("Optional with a category; otherwise enter a path");
    input.required = !folder && !document.getElementById("torrent-category").value;
    const engine = document.getElementById("torrent-engine").value;
    const configured = _addEngineFolders.get(engine) || "";
    document.getElementById("add-engine-folder-actions").hidden = !engine;
    document.getElementById("add-engine-folder-save").textContent = engine ? t("Set as default for {engine}", {engine}) : "";
    document.getElementById("add-engine-folder-clear").textContent = engine ? t("Clear {engine} default", {engine}) : "";
    document.getElementById("add-default-folder").textContent = engine && configured ? t("{engine} default folder: {path}", {engine, path: configured}) : "";
}
async function saveAddEngineFolder(clear = false) {
    const engine = document.getElementById("torrent-engine").value;
    const folder = document.getElementById("save-path").value.trim();
    if (!engine || (!clear && !folder)) {
        hydraNotify(t("Choose an engine and enter its default folder first."));
        return;
    }
    try {
        const result = await api(`/api/engines/${encodeURIComponent(engine)}/default-save-path`, {
            method: "POST", headers: {"Content-Type": "application/json"},
            body: JSON.stringify({default_save_path: clear ? "" : folder}),
        });
        _addEngineFolders.set(engine, result.default_save_path);
        // Once saved, this is a default rather than a manual override.
        const input = document.getElementById("save-path");
        if (!clear && document.getElementById("torrent-engine").value === engine && input.value.trim() === folder) input.value = "";
        refreshAddFolder();
        hydraNotify(t("Saved."));
    } catch (e) { hydraNotify(t("Error: {msg}", {msg: e.message})); }
}
document.getElementById("torrent-engine").addEventListener("change", refreshAddFolder);
async function refreshAddEngines() {
    const select = document.getElementById("torrent-engine");
    const request = ++_addEnginesRequest;
    select.disabled = true;
    try {
        const engines = await api("/api/engines");
        if (request !== _addEnginesRequest) return;
        const selected = select.value;
        _addEngineFolders = new Map(engines.map(e => [e.id, e.default_save_path || ""]));
        select.innerHTML = `<option value="">${esc(t("From category"))}</option>` +
            engines.map(e => `<option value="${esc(e.id)}">${esc(e.id)} (${esc(e.role)})</option>`).join("");
        select.value = engines.some(e => e.id === selected) ? selected : "";
        document.getElementById("add-engine-error").textContent = engines.length ? "" : t("No engine available.");
        select.disabled = false;
        refreshAddFolder();
    } catch (_) {
        if (request !== _addEnginesRequest) return;
        select.value = "";
        _addEngineFolders.clear();
        refreshAddFolder();
        document.getElementById("add-engine-error").textContent = t("Could not load engines. Reopen Add Torrent to retry.");
    }
}

function _torrentDropFiles(transfer) {
    const files = Array.from(transfer.files || []);
    return files.length && files.every(f => /\.torrent$/i.test(f.name)) ? files : null;
}

let _torrentDropBusy = false;
async function prepareTorrentDrop(transfer) {
    if (_torrentDropBusy || document.getElementById("add-btn").disabled) return;
    const files = _torrentDropFiles(transfer);
    if (!files) {
        hydraNotify(t("Drop only .torrent files."));
        return;
    }
    _torrentDropBusy = true;
    try {
        const input = document.getElementById("torrent-upload");
        if ((input.files.length || document.getElementById("torrent-path").value || document.getElementById("magnet-uri").value) &&
            !await hydraConfirm(t("Replace the pending torrent selection?"))) return;
        const selected = new DataTransfer();
        for (const file of files) selected.items.add(file);
        input.files = selected.files;
        document.getElementById("torrent-path").value = "";
        document.getElementById("magnet-uri").value = "";
        document.getElementById("torrent-engine").value = "";
        refreshAddFolder();
        document.getElementById("add-result").style.display = "none";
        renderTorrentPreview();
        activateTab("add");
        document.getElementById("torrent-engine").focus();
    } finally { _torrentDropBusy = false; }
}

(function initTorrentDrop() {
    let depth = 0;
    const isFiles = e => Array.from(e.dataTransfer?.types || []).includes("Files");
    const clear = () => { depth = 0; document.body.classList.remove("torrent-dragging"); };
    document.addEventListener("dragenter", e => {
        if (!isFiles(e)) return;
        e.preventDefault();
        depth++;
        document.body.classList.add("torrent-dragging");
    }, true);
    document.addEventListener("dragover", e => {
        if (!isFiles(e)) return;
        e.preventDefault();
        e.stopPropagation();
        e.dataTransfer.dropEffect = "copy";
    }, true);
    document.addEventListener("dragleave", e => {
        if (depth && --depth === 0) clear();
    }, true);
    document.addEventListener("drop", e => {
        clear();
        if (!isFiles(e)) return;
        e.preventDefault();
        e.stopPropagation();
        void prepareTorrentDrop(e.dataTransfer);
    }, true);
    window.addEventListener("blur", clear);
    document.addEventListener("dragend", clear, true);
})();

let _addMsgTimer = null;
document.getElementById("add-torrent-form").addEventListener("submit", async (e) => {
    e.preventDefault();
    const resultEl = document.getElementById("add-result");
    const btn = document.getElementById("add-btn");
    const target = document.getElementById("torrent-engine");
    const engine = target.value;
    if (target.disabled) {
        hydraNotify(t("Choose an engine before adding."));
        target.focus();
        return;
    }
    const pathInput = document.getElementById("save-path");
    const savePath = pathInput.value.trim() || _addDefaultFolder();
    if (!savePath && !document.getElementById("torrent-category").value) {
        hydraNotify(t("Choose a destination folder before adding."));
        pathInput.focus();
        return;
    }
    const fileInput = document.getElementById("torrent-upload");

    btn.disabled = true;
    if (!btn.dataset.label) btn.dataset.label = btn.textContent;
    btn.textContent = t("Adding…");
    resultEl.className = "result-msg";
    resultEl.style.display = "none";

    try {
        let result;

        const category = document.getElementById("torrent-category").value;

        if (fileInput.files.length > 0) {
            const files = Array.from(fileInput.files);

            if (files.length === 1) {
                // Upload simple
                const formData = new FormData();
                formData.append("file", files[0]);
                if (engine) formData.append("engine", engine);
                formData.append("save_path", savePath);
                if (category) formData.append("category", category);
                const ov = _addOverrides();
                if (ov.create_subfolder !== undefined) formData.append("create_subfolder", String(ov.create_subfolder));
                if (ov.skip_recheck) formData.append("skip_recheck", "true");
                if (ov.start_paused) formData.append("paused", "true");
                const res = await fetch("/api/torrents/upload", {
                    method: "POST",
                    headers: { "X-Api-Key": API_KEY },
                    body: formData,
                });
                if (!res.ok) throw new Error(await res.text());
                result = await res.json();
            } else {
                // Bulk upload
                let ok = 0, fail = 0, errors = [];
                for (let i = 0; i < files.length; i++) {
                    resultEl.textContent = t("Upload {i}/{total}, {name}", { i: i + 1, total: files.length, name: files[i].name });
                    resultEl.className = "result-msg";
                    resultEl.style.display = "block";
                    try {
                        const formData = new FormData();
                        formData.append("file", files[i]);
                        if (engine) formData.append("engine", engine);
                        formData.append("save_path", savePath);
                        if (category) formData.append("category", category);
                        const ov = _addOverrides();
                        if (ov.create_subfolder !== undefined) formData.append("create_subfolder", String(ov.create_subfolder));
                        if (ov.skip_recheck) formData.append("skip_recheck", "true");
                        if (ov.start_paused) formData.append("paused", "true");
                        const res = await fetch("/api/torrents/upload", {
                            method: "POST",
                            headers: { "X-Api-Key": API_KEY },
                            body: formData,
                        });
                        if (!res.ok) { errors.push(`${files[i].name}: ${await res.text()}`); fail++; }
                        else ok++;
                    } catch (e) {
                        errors.push(`${files[i].name}: ${e.message}`); fail++;
                    }
                }
                if (fail === 0) {
                    resultEl.textContent = tp(ok, "{n} torrent added", "{n} torrents added");
                    resultEl.className = "result-msg success";
                } else {
                    resultEl.innerHTML = t("{ok} OK, {failed} failed:", { ok: ok, failed: fail }) + "<br>" +
                        errors.map(e => `<small>${esc(e)}</small>`).join("<br>");
                    resultEl.className = "result-msg " + (ok > 0 ? "" : "error");
                }
                resultEl.style.display = "block";
                clearTimeout(_addMsgTimer);
                if (fail === 0) _addMsgTimer = setTimeout(() => { resultEl.style.display = "none"; }, 6000);
                fileInput.value = "";
                btn.textContent = btn.dataset.label || t("Add Torrent");
                btn.disabled = false;
                updateOverview(); updateRaceTorrents(); updateHoardStats();
                return;
            }
        } else {
            // Path or magnet mode
            const ov = _addOverrides();
            const body = {
                engine: engine || undefined,
                save_path: savePath,
                category: category || undefined,
                create_subfolder: ov.create_subfolder,
                skip_recheck: ov.skip_recheck,
                // 4.3 sent this for an upload only: a path or a magnet
                // added with the box ticked started anyway.
                stopped: ov.start_paused,
            };

            const torrentPath = document.getElementById("torrent-path").value.trim();
            const magnetUri = document.getElementById("magnet-uri").value.trim();

            if (torrentPath) {
                body.torrent_path = torrentPath;
            } else if (magnetUri) {
                body.magnet_uri = magnetUri;
            } else {
                throw new Error(t("Provide a torrent path, magnet URI, or upload a file"));
            }

            result = await api("/api/torrents", {
                method: "POST",
                headers: { "Content-Type": "application/json" },
                body: JSON.stringify(body),
            });
        }

        if (result && result.status === "resolving") {
            // Accepted, not added: say so, and show where it is waiting.
            resultEl.innerHTML = esc(t("Magnet accepted: fetching its metadata. It appears in the list once it arrives."));
            resultEl.className = "result-msg success";
            resultEl.style.display = "";
            document.getElementById("magnet-uri").value = "";
            btn.textContent = btn.dataset.label || t("Add Torrent");
            btn.disabled = false;
            updateMagnets();
            return;
        }
        const _fname = (fileInput.files && fileInput.files[0])
            ? fileInput.files[0].name.replace(/\.torrent$/i, "")
            : ((document.getElementById("torrent-path").value.split("/").pop() || "").replace(/\.torrent$/i, "") || (result.info_hash || "").slice(0, 16));
        const _cat = document.getElementById("torrent-category").value;
        resultEl.innerHTML = `Added <b>${esc(_fname)}</b> \u2192 <b>${esc(result.engine || engine)}</b>${_cat ? " \u00b7 " + esc(_cat) : ""}`;
        resultEl.className = "result-msg success";
        resultEl.style.display = "";
        clearTimeout(_addMsgTimer);
        _addMsgTimer = setTimeout(() => { resultEl.style.display = "none"; }, 6000);
        btn.textContent = t("Added");
        setTimeout(() => { btn.textContent = btn.dataset.label || t("Add Torrent"); }, 1500);

        // Reset form
        document.getElementById("torrent-path").value = "";
        document.getElementById("magnet-uri").value = "";
        fileInput.value = "";

        // Refresh lists
        updateOverview();
        updateRaceTorrents();
        updateHoardStats();
    } catch (err) {
        resultEl.textContent = t("Error: {msg}", { msg: err.message });
        resultEl.className = "result-msg error";
        resultEl.style.display = "";
        btn.textContent = btn.dataset.label || t("Add Torrent");
    } finally {
        btn.disabled = false;
    }
});

// ─── Categories ─────────────────────────────────────────

let _editingCategory = null;
// The stored entry being edited, sent back under the fields the form sets.
let _editingCategoryStored = null;
// Markup of the rows currently in the categories table. The table is rebuilt on
// a timer, so without this every refresh replaced identical HTML and the screen
// flickered for nothing.
let _lastCategoryRows = null;
// What each orphaned label's torrents are actually doing, in render order, so
// adoption can start from that rather than from the form's defaults.
let _orphanInfo = [];
// The orphaned-labels call is the heaviest one this screen makes (it reads the
// torrents of every label no category claims), and the list changes only when
// someone acts on a category. So it is asked for on opening the tab and after an action
// (force), otherwise once a minute, and the render in between reuses the last
// list. Never two in flight.
const ORPHANS_EVERY_MS = 60 * 1000;
let _orphansAt = 0;
let _orphansInFlight = false;
let _orphansList = [];

function _orphansDue(now, lastAt, force, inFlight) {
    if (inFlight) return false;
    return !!force || !lastAt || now - lastAt >= ORPHANS_EVERY_MS;
}

async function updateCategories(force) {
    try {
        // One paint, not two. Categories and the labels wearing no category are
        // separate calls, and painting the first before the second arrived made
        // the table visibly rebuild itself: rows appeared, then the whole body
        // was replaced a round trip later. Fetch both, render once -- and only
        // touch the DOM when the markup actually changed, because this runs on
        // a timer against a screen that is static almost all of the time.
        const askOrphans = _orphansDue(Date.now(), _orphansAt, force, _orphansInFlight);
        if (askOrphans) _orphansInFlight = true;
        let cats;
        try {
            const got = await Promise.all([
                api("/api/categories"),
                askOrphans
                    ? api("/api/categories/orphans").catch(e => {
                        console.error("load orphaned categories", e);
                        return null;
                    })
                    : Promise.resolve(null),
            ]);
            cats = got[0];
            if (Array.isArray(cats)) _categoriesSeen = cats;
            if (askOrphans && got[1]) _orphansList = got[1];
        } finally {
            if (askOrphans) { _orphansInFlight = false; _orphansAt = Date.now(); }
        }
        const orphans = _orphansList;
        const tbody = document.getElementById("categories-tbody");

        const catRows = (cats || []).map(cat => `<tr>
                <td><strong>${esc(incoCat(cat.name))}</strong></td>
                <td><span class="mode-tag mode-${cat.mode}">${cat.mode}</span>${_catSpreadSummary(cat) ? `<div class="cat-spread-tag">${esc(_catSpreadSummary(cat))}</div>` : ""}</td>
                <td class="mono" style="font-size:12px">${esc(incoPath(cat.save_path))}</td>
                <td>${cat.graduate_to ? '\u2192 ' + esc(incoCat(cat.graduate_to)) : '<span style="color:var(--text-muted)">\u2014</span>'}</td>
                <td>
                    <button class="btn-small" data-name="${esc(cat.name)}" data-on-click="editCategory(this.dataset.name)">${t("Edit")}</button>
                    <button class="btn-small btn-danger" data-name="${esc(cat.name)}" data-on-click="deleteCategory(this.dataset.name)">${t("Delete")}</button>
                </td>
            </tr>`).join("");

        // Labels worn by torrents but matching no configured category: the
        // residue of deletions made before labels were cleared durably, and of
        // upgrades that lost the definitions while the torrents kept the names.
        // Shown here because this screen holds the only actions on them, and
        // left out of the dropdown below, since you cannot assign one that is
        // gone.
        // Indexed, not inlined: a save path may hold a quote, and passing it
        // through an onclick attribute would break the handler.
        _orphanInfo = orphans || [];
        const orphanRows = (orphans || []).map((o, i) => `<tr>
                    <td><strong>${esc(incoCat(o.name))}</strong> <span style="color:var(--text-muted);font-size:11px">orphaned</span></td>
                    <td><span style="color:var(--text-muted)">\u2014</span></td>
                    <td class="mono" style="font-size:12px;color:var(--text-muted)">no longer configured, still on ${o.torrents} torrent${o.torrents > 1 ? "s" : ""}</td>
                    <td><span style="color:var(--text-muted)">\u2014</span></td>
                    <td>
                        <button class="btn-small" data-i="${Number(i)}" data-on-click="adoptCategory(Number(this.dataset.i))">${t("Adopt")}</button>
                        <button class="btn-small btn-danger" data-name="${esc(o.name)}" data-on-click="deleteCategory(this.dataset.name)">${t("Delete")}</button>
                    </td>
                </tr>`).join("");

        const html = (catRows + orphanRows) ||
            '<tr><td colspan="5" class="empty">' + t("No categories") + '</td></tr>';
        if (html !== _lastCategoryRows) {
            tbody.innerHTML = html;
            _lastCategoryRows = html;
        }

        refreshCategoryOptions(cats);
    } catch (e) {
        console.error("Failed to update categories:", e);
    }
}

// The add form's category picker, split out of updateCategories() so it no
// longer waits on the categories tab being opened: that tab's rollups are too
// heavy to run on every load, and the dropdown sat empty until they did.
async function refreshCategoryOptions(cats) {
    const sel = document.getElementById("torrent-category");
    if (!sel) return;
    if (!cats) {
        try { cats = await api("/api/categories"); }
        catch (e) { console.error("load categories", e); return; }
    }
    // The pick survives a page refresh through localStorage.
    let saved = "";
    try { saved = localStorage.getItem("add-category") || ""; } catch (e) {}
    const current = sel.value || saved;
    sel.innerHTML = '<option value="">- none -</option>' +
        (cats || []).map(cat => `<option value="${esc(cat.name)}"${cat.name === current ? " selected" : ""}>${esc(incoCat(cat.name))}</option>`).join("");
    refreshAddFolder();
    if (!sel.dataset.persist) {
        sel.dataset.persist = "1";
        sel.addEventListener("change", () => {
            try { localStorage.setItem("add-category", sel.value); } catch (e) {}
        });
    }
}

// The categories as last listed by the table, to fill the edit form at once:
// the form used to open empty and wait for its own call to the server.
let _categoriesSeen = null;
// One number per opening of the form, so an answer that comes back after the
// form was closed or opened again (on the same category or another) is dropped.
let _catFormStamp = 0;
// Whether the person has touched the form since it opened. The server's answer
// fills a form nobody touched; it never rewrites one being edited.
let _catFormTouched = false;

// Fill the form from `allCats` for the category `name` (null: a new one).
function _catFillForm(allCats, name) {
    const cat = name ? ((allCats || []).find(c => c.name === name) || null) : null;
    _editingCategoryStored = cat;
    document.getElementById("cat-mode").value = cat ? cat.mode : "race";
    document.getElementById("cat-save-path").value = cat ? cat.save_path : "";
    _populateGraduateSelect(allCats, cat ? cat.graduate_to : "", name);
    const tr = document.getElementById("cat-transit");
    if (tr) tr.checked = !!(cat && cat.transit);
    const so = document.getElementById("cat-seed-only");
    if (so) so.checked = !!(cat && cat.seed_only);
    _catTargets = Array.isArray(cat && cat.targets) ? cat.targets.map(String) : [];
    const sp = document.getElementById("cat-spread");
    // An absent key is "no setting": the category stays on its mode's engine.
    if (sp) sp.value = _CAT_SPREADS.includes(cat && cat.spread) ? cat.spread : "";
    const rs = document.getElementById("cat-reserve");
    if (rs) rs.value = _catBytesToGb(cat ? cat.reserve_bytes : 0);
    _catModeChanged();
}

async function showCategoryForm(name = null) {
    const opening = ++_catFormStamp;
    _editingCategory = name;
    _catFormTouched = false;
    const form = document.getElementById("category-form");
    // A typed key, a ticked box, a pick in the folder list: any of them means
    // the form is being edited and is no longer the server's to fill.
    form.oninput = form.onchange = form.onclick = () => { _catFormTouched = true; };
    document.getElementById("cat-name").value = name || "";
    document.getElementById("cat-result").style.display = "none";
    _catChoices = [];
    _catUnreachable = [];
    // At once, from what the table shows...
    _catFillForm(_categoriesSeen || [], name);
    form.style.display = "block";

    // ...then from the server, which may know newer values.
    let allCats = null;
    try { allCats = (await api("/api/categories")) || []; } catch (e) { console.error("load categories", e); }
    if (opening !== _catFormStamp) return; // closed or reopened meanwhile
    if (allCats) {
        _categoriesSeen = allCats;
        if (!_catFormTouched) {
            _catFillForm(allCats, name);
        } else {
            // What is on screen stays as typed; the fields this form does not
            // show are sent back as the server has them.
            _editingCategoryStored = name ? (allCats.find(c => c.name === name) || null) : null;
        }
    }
    // The list of possible engines needs two calls: the form is shown first and
    // the list is filled in when they come back.
    const stamp = ++_catChoicesStamp;
    const got = await _catTargetChoices();
    if (stamp !== _catChoicesStamp) return; // the form was reopened meanwhile
    _catChoices = got.choices;
    _catUnreachable = got.unreachable;
    _catRenderTargets();
}

// --- Category engine targets and spread -------------------------------------
//
// A category can name the engines its new torrents are spread over. Everything
// that decides something is a pure function (no DOM), so the payload and the
// unit conversion can be tested on their own.

const _CAT_SPREADS = ["bytes", "count", "fill", "free_space"];  // "" (no spread) is the form's default
let _catTargets = [];          // selected targets, in order ("vpn1", "nas:vpn1")
let _catChoices = [];          // [{key, label, role}] from _catTargetChoices()
let _catChoicesStamp = 0;
let _catUnreachable = [];     // nodes whose engines could not be listed

function _catSpreadHelp() {
    return {
        "": t("No spread: new torrents stay on the engine of the category's mode, as before."),
        bytes: t("Each new torrent goes to the engine holding the fewest bytes."),
        count: t("Each new torrent goes to the engine holding the fewest torrents."),
        fill: t("Fill the first engine of the list down to the reserve, then the next one."),
        free_space: t("Each new torrent goes to the engine with the most free space at the save path."),
    };
}

// The engines a category can target: GET /api/categories/targets, which
// answers {targets:[{target, engine, node, role}], unreachable:[{node, error}]}.
// Returns {choices:[{key, label, role}], unreachable:[node names]}.
//   key   the exact string stored in `targets`: "vpn1" or "nas:vpn1"
async function _catTargetChoices() {
    try {
        const r = await api("/api/categories/targets");
        return {
            choices: ((r && r.targets) || []).map(x => ({
                key: String(x.target),
                label: x.node ? x.node + " / " + x.engine : String(x.engine),
                role: x.role || null,
            })),
            unreachable: ((r && r.unreachable) || []).map(u => String(u.node)),
        };
    } catch (e) {
        console.error("load category targets", e);
        return { choices: [], unreachable: [] };
    }
}

// GB (binary, 1024^3) typed in the form -> bytes. "" is 0 (no reserve); a
// comma is accepted as the decimal mark. Returns null for anything that is not
// a non-negative number.
function _catGbToBytes(text) {
    const s = String(text == null ? "" : text).trim().replace(",", ".");
    if (s === "") return 0;
    if (!/^\d+(\.\d+)?$/.test(s)) return null;
    return Math.round(parseFloat(s) * 1073741824);
}
function _catBytesToGb(bytes) {
    const n = Number(bytes);
    if (!n || n < 0) return "";
    return String(Math.round(n / 1073741824 * 100) / 100);
}

// A choice stays allowed when its role is the mode's, or unknown.
function _catRoleOK(choice, mode) {
    return !choice || !choice.role || choice.role === mode;
}
// Targets still valid for `mode`. A target absent from `choices` (an offline
// node, say) is kept: nothing says it is wrong.
function _catPruneTargets(targets, choices, mode) {
    return (targets || []).filter(k => {
        const c = (choices || []).find(x => x.key === k);
        return !c || _catRoleOK(c, mode);
    });
}
// Move item i by `d` (-1 or +1); returns a new array.
function _catMove(list, i, d) {
    const j = i + d;
    if (i < 0 || i >= list.length || j < 0 || j >= list.length) return list.slice();
    const out = list.slice();
    [out[i], out[j]] = [out[j], out[i]];
    return out;
}

// The body sent to POST/PUT /api/categories. What the form does not show comes
// back as stored (the dead 3.x keys placement, agents, strategy,
// min_free_bytes). The spread keys are written only when the user set one
// (a target, a strategy, a reserve > 0) and removed otherwise: a category with
// none stays on its mode's engine, and a plain save must not activate the spread.
function _catBuildPayload(stored, f) {
    const out = Object.assign({}, stored || null, {
        name: f.name, save_path: f.save_path, mode: f.mode,
        graduate_to: f.graduate_to, transit: f.transit,
        // Always sent, false when unset: the PUT merges into the stored entry.
        seed_only: !!f.seed_only,
    });
    // Always sent, empty when unset: the server merges a PUT into the stored
    // entry, so a key left out would keep the old spread. It drops [], "" and
    // 0, so a plain save of an unset category turns nothing on.
    out.targets = (f.targets && f.targets.length) ? f.targets : [];
    out.spread = f.spread || "";
    out.reserve_bytes = f.reserve_bytes > 0 ? f.reserve_bytes : 0;
    return out;
}

function _catSpreadSummary(cat) {
    const n = Array.isArray(cat.targets) ? cat.targets.length : 0;
    if (!n && !cat.spread && !(cat.reserve_bytes > 0)) return "";
    return (n ? t("{n} target(s)", { n }) : t("all engines")) + " \u00b7 " + (cat.spread || "bytes");
}

function _catRenderTargets() {
    const box = document.getElementById("cat-targets-list");
    if (!box) return;
    const mode = document.getElementById("cat-mode").value;
    const byKey = new Map(_catChoices.map(c => [c.key, c]));
    // Selected first, in their order (also the ones no longer listed), then the
    // other engines of the right role.
    const rows = _catTargets.map(k => byKey.get(k) || { key: k, label: k, role: null, missing: true });
    for (const c of _catChoices) {
        if (!_catTargets.includes(c.key) && _catRoleOK(c, mode)) rows.push(c);
    }
    box.innerHTML = rows.map(c => {
        const i = _catTargets.indexOf(c.key);
        const on = i >= 0;
        const tag = c.missing ? t("not found") : (c.role || t("role unknown"));
        return `<div class="cat-target-row">
            <label><input type="checkbox" data-k="${esc(c.key)}" ${on ? "checked" : ""} data-on-change="_catToggleTarget(this.dataset.k, this.checked)">
                <span class="cat-target-rank">${on ? (i + 1) + "." : ""}</span>
                <span>${esc(c.label)} <span class="sr-desc">(${esc(tag)})</span></span></label>
            ${on ? `<button type="button" class="btn-small" data-k="${esc(c.key)}" aria-label="${esc(t("Move up"))}" title="${esc(t("Move up"))}" ${i === 0 ? "disabled" : ""} data-on-click="_catMoveTarget(this.dataset.k, -1)">↑</button>
            <button type="button" class="btn-small" data-k="${esc(c.key)}" aria-label="${esc(t("Move down"))}" title="${esc(t("Move down"))}" ${i === _catTargets.length - 1 ? "disabled" : ""} data-on-click="_catMoveTarget(this.dataset.k, 1)">↓</button>` : ""}
        </div>`;
    }).join("");
    const hint = document.getElementById("cat-targets-hint");
    if (hint) {
        const sp = document.getElementById("cat-spread").value;
        const reserve = _catGbToBytes(document.getElementById("cat-reserve").value);
        hint.textContent = _catTargets.length
            ? t("The order is used by \"Fill in order\" and to break ties.")
            : (sp || reserve > 0)
                ? t("None ticked: all {role} engines of this node.", { role: mode })
                : t("None ticked and no setting: as before, the {role} engine.", { role: mode });
    }
    const un = document.getElementById("cat-targets-unreachable");
    if (un) un.textContent = _catUnreachable
        .map(n => t("{node} is unreachable: its engines are not offered.", { node: n })).join(" ");
    _catSpreadChanged();
}
function _catToggleTarget(key, on) {
    _catTargets = on ? _catTargets.concat(_catTargets.includes(key) ? [] : [key])
                     : _catTargets.filter(k => k !== key);
    _catRenderTargets();
}
function _catMoveTarget(key, d) {
    _catTargets = _catMove(_catTargets, _catTargets.indexOf(key), d);
    _catRenderTargets();
}
function _catSpreadChanged() {
    const sp = document.getElementById("cat-spread");
    if (!sp) return;
    const help = document.getElementById("cat-spread-help");
    if (help) help.textContent = _catSpreadHelp()[sp.value] || "";
    const warn = document.getElementById("cat-fill-warn");
    const reserve = _catGbToBytes(document.getElementById("cat-reserve").value);
    if (warn) warn.style.display = (sp.value === "fill" && !reserve) ? "" : "none";
}
function _populateGraduateSelect(cats, current, selfName) {
    const sel = document.getElementById("cat-graduate-to");
    if (!sel) return;
    const hoard = (cats || []).filter(c => c.mode === "hoard" && c.save_path && c.name !== selfName);
    sel.innerHTML = '<option value="">\u2014 none (no graduation) \u2014</option>' +
        hoard.map(c => `<option value="${esc(c.name)}">${esc(c.name)}</option>`).join("");
    sel.value = current || "";
}
function _catModeChanged() {
    const race = document.getElementById("cat-mode").value === "race";
    const w = document.getElementById("cat-graduate-wrap");
    if (w) w.style.display = race ? "" : "none";
    // Transit is a property of a DESTINATION, so it only makes sense on the
    // hoard side -- the opposite of the graduate-to picker just above.
    const tw = document.getElementById("cat-transit-wrap");
    if (tw) tw.style.display = race ? "none" : "";
    // The engine list follows the mode: a target of the other role would be
    // refused by the server, so it is dropped here.
    _catTargets = _catPruneTargets(_catTargets, _catChoices, race ? "race" : "hoard");
    _catRenderTargets();
}

function hideCategoryForm() {
    document.getElementById("category-form").style.display = "none";
    _closeFsDropdown();
    _fsBrowsedPath = null;
    _editingCategory = null;
    _editingCategoryStored = null;
    _catFormStamp++;
}

// ─── Filesystem Dropdown ─────────────────────────────────

let _fsDirs = [];
let _fsBrowsedPath = null;
let _fsActiveInput = null;

function _parseFsPath(val) {
    if (!val || val === "/") return { parent: "/", fragment: "" };
    if (val.endsWith("/")) return { parent: val.replace(/\/$/, "") || "/", fragment: "" };
    const i = val.lastIndexOf("/");
    return { parent: i === 0 ? "/" : val.substring(0, i), fragment: val.substring(i + 1) };
}

function _positionFsDropdown() {
    if (!_fsActiveInput) return;
    const dropdown = document.getElementById("fs-dropdown");
    const rect = _fsActiveInput.getBoundingClientRect();
    dropdown.style.top = rect.bottom + "px";
    dropdown.style.left = rect.left + "px";
    dropdown.style.width = rect.width + "px";
}

function _renderFsDropdown(browsedPath, dirs, fragment) {
    _fsBrowsedPath = browsedPath;
    _fsDirs = dirs;
    const dropdown = document.getElementById("fs-dropdown");

    // Breadcrumbs
    const parts = browsedPath === "/" ? [] : browsedPath.split("/").filter(Boolean);
    let crumbs = '<div class="fs-dropdown-crumbs"><span class="fs-crumb" data-path="/">/</span>';
    let acc = "";
    for (const p of parts) {
        acc += "/" + p;
        crumbs += ` <span class="fs-crumb" data-path="${esc(acc)}">${esc(p)}</span> /`;
    }
    crumbs += "</div>";

    const filtered = fragment
        ? dirs.filter(d => d.toLowerCase().startsWith(fragment.toLowerCase()))
        : dirs;

    const items = filtered.length === 0
        ? '<div class="fs-dir-item fs-empty">- no folders -</div>'
        : filtered.map(d => {
            const full = browsedPath === "/" ? "/" + d : browsedPath + "/" + d;
            return `<div class="fs-dir-item" data-path="${esc(full)}">📁 ${esc(d)}</div>`;
        }).join("");

    dropdown.innerHTML = crumbs + items;
    _positionFsDropdown();
    dropdown.style.display = "block";

    dropdown.querySelectorAll(".fs-crumb").forEach(el => {
        el.addEventListener("mousedown", e => {
            e.preventDefault();
            _fsBrowsedPath = null;
            _fsActiveInput.value = el.dataset.path + "/";
            _openFsDropdown();
        });
    });
    dropdown.querySelectorAll(".fs-dir-item[data-path]").forEach(el => {
        el.addEventListener("mousedown", e => {
            e.preventDefault();
            const path = el.dataset.path;
            _fsActiveInput.value = path + "/";
            _fsBrowsedPath = null;
            _openFsDropdown();
        });
    });
}

let _fsBlurTimer = null;
// Bumped by every open and close: a folder listing that arrives after either
// is out of date, and drawing it would reopen a dropdown nothing closes again.
let _fsStamp = 0;

async function _openFsDropdown() {
    if (!_fsActiveInput) return;
    const stamp = ++_fsStamp;
    const val = _fsActiveInput.value.trim();
    const { parent, fragment } = _parseFsPath(val || "/");
    const dropdown = document.getElementById("fs-dropdown");

    if (_fsBrowsedPath === parent) {
        _renderFsDropdown(_fsBrowsedPath, _fsDirs, fragment);
        return;
    }

    _positionFsDropdown();
    dropdown.innerHTML = '<div class="fs-dir-item fs-empty">' + t("Loading…") + '</div>';
    dropdown.style.display = "block";
    try {
        const data = await api(`/api/fs/browse?path=${encodeURIComponent(parent)}`);
        if (stamp !== _fsStamp) return;
        _renderFsDropdown(data.path, data.dirs, fragment);
    } catch (e) {
        if (stamp !== _fsStamp) return;
        dropdown.innerHTML = `<div class="fs-dir-item fs-empty" style="color:var(--accent-red)">Error: ${esc(e.message)}</div>`;
    }
}

function _closeFsDropdown() {
    clearTimeout(_fsBlurTimer);
    _fsStamp++;
    const dd = document.getElementById("fs-dropdown");
    if (dd) dd.style.display = "none";
    _fsActiveInput = null;
}

function _attachFsDropdown(inputEl) {
    inputEl.addEventListener("focus", () => {
        clearTimeout(_fsBlurTimer);
        _fsActiveInput = inputEl;
        _fsBrowsedPath = null;
        _openFsDropdown();
    });
    inputEl.addEventListener("input", () => {
        clearTimeout(_fsBlurTimer);
        _fsActiveInput = inputEl;
        const { parent } = _parseFsPath(inputEl.value.trim() || "/");
        if (parent !== _fsBrowsedPath) _fsBrowsedPath = null;
        _openFsDropdown();
    });
    inputEl.addEventListener("blur", () => {
        // Delay to let the mousedown on items fire before closing
        _fsBlurTimer = setTimeout(_closeFsDropdown, 150);
    });
}

_attachFsDropdown(document.getElementById("cat-save-path"));
_attachFsDropdown(document.getElementById("save-path"));

window.addEventListener("scroll", () => {
    const dd = document.getElementById("fs-dropdown");
    if (dd && dd.style.display !== "none") _positionFsDropdown();
}, true);

function editCategory(name) {
    showCategoryForm(name);
}

// Adopt an orphaned label by defining the category it refers to.
//
// A torrent points at its category by name, so this needs no new endpoint and
// no write to the torrents: the moment a category called the same thing exists,
// every torrent already labelled with it belongs to it again. This matters
// because the only action previously offered on an orphan was Delete, which
// strips the label off all of them -- the opposite of what someone whose
// categories went missing in an upgrade wants.
async function adoptCategory(idx) {
    const o = _orphanInfo[idx];
    if (!o) return;
    // No argument: create mode, so saveCategory POSTs. Not awaited: the form is
    // shown and filled at once, and what adoption puts in it below counts as
    // touched, so the server's answer for an empty new category never resets it.
    const opened = showCategoryForm();

    const el = document.getElementById("cat-name");
    if (el) el.value = o.name;

    // Start from what the torrents already do. The form opens on race with an
    // empty path, and accepting that for a hoard set moves every torrent
    // wearing the label to the other engine -- a silent reclassification that
    // only shows up later, when something downstream trips over it.
    const mode = document.getElementById("cat-mode");
    if (mode && o.mode) {
        mode.value = o.mode;
        if (typeof _catModeChanged === "function") _catModeChanged();
    }
    const sp = document.getElementById("cat-save-path");
    if (sp && o.save_path) sp.value = o.save_path;

    const res = document.getElementById("cat-result");
    if (res) {
        res.textContent = t("Filled in from the {n} torrent(s) already labelled {label}: they run in {mode}, mostly under {path}. Check it, then save to adopt them.",
            { n: o.torrents, label: o.name, mode: o.mode || "?", path: o.save_path || "?" });
        res.className = "result-msg";
        res.style.display = "block";
    }
    _catFormTouched = true;
    if (sp) sp.focus();
    await opened;
}

async function saveCategory() {
    const name = document.getElementById("cat-name").value.trim();
    const mode = document.getElementById("cat-mode").value;
    const save_path = document.getElementById("cat-save-path").value.trim();
    const resultEl = document.getElementById("cat-result");

    if (!name || !save_path) {
        resultEl.textContent = t("Name and save path are required");
        resultEl.className = "result-msg error";
        resultEl.style.display = "block";
        return;
    }

    try {
        const graduate_to = mode === "race" ? (document.getElementById("cat-graduate-to").value || "") : "";
        const transit = mode === "hoard" && document.getElementById("cat-transit").checked;
        // A PUT replaces the whole entry, so what this form does not show is
        // sent back as it was stored: the 3.x routing fields (placement,
        // agents, strategy, min_free_bytes) that nothing reads any more
        // survive an edit rather than being wiped by one.
        const reserve_bytes = _catGbToBytes(document.getElementById("cat-reserve").value);
        if (reserve_bytes === null) {
            resultEl.textContent = t("The reserve must be a number of GiB, or empty");
            resultEl.className = "result-msg error";
            resultEl.style.display = "block";
            return;
        }
        const payload = _catBuildPayload(_editingCategory ? _editingCategoryStored : null,
            { name, save_path, mode, graduate_to, transit,
              seed_only: document.getElementById("cat-seed-only").checked,
              targets: _catPruneTargets(_catTargets, _catChoices, mode),
              spread: document.getElementById("cat-spread").value, reserve_bytes });
        if (_editingCategory) {
            await api(`/api/categories/${encodeURIComponent(_editingCategory)}`, {
                method: "PUT",
                headers: { "Content-Type": "application/json" },
                body: JSON.stringify(payload),
            });
        } else {
            await api("/api/categories", {
                method: "POST",
                headers: { "Content-Type": "application/json" },
                body: JSON.stringify(payload),
            });
        }
        hideCategoryForm();
        await updateCategories(true);
    } catch (e) {
        resultEl.textContent = t("Error: {msg}", { msg: e.message });
        resultEl.className = "result-msg error";
        resultEl.style.display = "block";
    }
}

async function deleteCategory(name) {
    if (!await hydraConfirm(t("Delete category \"{name}\"?", { name: name }))) return;
    try {
        await api(`/api/categories/${encodeURIComponent(name)}`, { method: "DELETE" });
        await updateCategories(true);
    } catch (e) {
        hydraNotify(t("Error: {msg}", { msg: e.message }));
    }
}

// Keep category placement server-side, including each remote node's own folder.
document.getElementById("torrent-category").addEventListener("change", (e) => {
    refreshAddFolder();
});

// ─── Benchmark ──────────────────────────────────────────

let _bmCharts = null;
let _bmSpan = 900; // seconds (15m default)

// Per-column metadata: label, formatter, higher_better (true/false/null)
const BM_META = {
    race_upload_rate:        { label: "Upload Race",          fmt: formatSpeed,               hb: true  },
    race_download_rate:      { label: "Download Race",        fmt: formatSpeed,               hb: true  },
    race_peers:              { label: "Peers Race",           fmt: v => v.toFixed(0),         hb: true  },
    race_torrents:           { label: "Torrents Race",        fmt: v => v.toFixed(0),         hb: null  },
    race_uploading:          { label: "Active Upload Race",   fmt: v => v.toFixed(0),         hb: true  },
    hoard_upload_rate:       { label: "Upload Hoard",         fmt: formatSpeed,               hb: true  },
    hoard_peers:             { label: "Peers Hoard",          fmt: v => v.toFixed(0),         hb: true  },
    hoard_active:            { label: "Active Hoard",         fmt: v => v.toFixed(0),         hb: true  },
    hoard_with_peers:        { label: "With Peers Hoard",     fmt: v => v.toFixed(0),         hb: true  },
    hoard_uploading:         { label: "Active Upload Hoard",  fmt: v => v.toFixed(0),         hb: true  },
    iowait_pct:              { label: "IOWait %",             fmt: v => v.toFixed(2) + "%",   hb: false },
    arc_size_bytes:          { label: "ARC Size",             fmt: formatBytes,               hb: null  },
    arc_hit_rate_pct:        { label: "ARC Hit Rate",         fmt: v => v.toFixed(3) + "%",   hb: true  },
    arc_demand_hit_rate_pct: { label: "ARC Demand Hit Rate",  fmt: v => v.toFixed(3) + "%",   hb: true  },
    arc_miss_per_sec:        { label: "ARC Miss/s",           fmt: v => v.toFixed(1),         hb: false },
    arc_demand_miss_per_sec: { label: "ARC Demand Miss/s",    fmt: v => v.toFixed(1),         hb: false },
    arc_ghost_hits_per_sec:  { label: "ARC Ghost Hits/s",     fmt: v => v.toFixed(1),         hb: null  },
};

// Crosshair plugin, vertical line on hover
const crosshairPlugin = {
    id: "crosshair",
    afterDraw(chart) {
        if (chart.tooltip?._active?.length) {
            const x = chart.tooltip._active[0].element.x;
            const yAxis = chart.scales.y;
            const ctx = chart.ctx;
            ctx.save();
            ctx.beginPath();
            ctx.moveTo(x, yAxis.top);
            ctx.lineTo(x, yAxis.bottom);
            ctx.lineWidth = 1;
            ctx.strokeStyle = "rgba(255,255,255,0.2)";
            ctx.stroke();
            ctx.restore();
        }
    }
};

function _fmtDuration(secs) {
    if (secs >= 86400) { const d = secs / 86400; return d >= 2 ? Math.round(d) + "d" : d.toFixed(1) + "d"; }
    if (secs >= 3600) { const h = secs / 3600; return h >= 2 ? Math.round(h) + "h" : h.toFixed(1) + "h"; }
    return Math.round(secs / 60) + "min";
}

function _bmLabel(ts) {
    const d = new Date(ts * 1000);
    return _bmSpan <= 86400 ? d.toLocaleTimeString() : d.toLocaleDateString() + " " + d.toLocaleTimeString([], {hour:"2-digit",minute:"2-digit"});
}

// Dedicated label for the VPN speedtest chart: always day-format (the chart
// covers 7 days at hourly cadence, hour-format makes the X axis unreadable).
function _vpnDayLabel(ts) {
    return new Date(ts * 1000).toLocaleDateString(undefined, { weekday: "short", day: "2-digit", month: "2-digit" });
}
let _vpnHistoryRef = [];

function _mkChart(id, color, yFormatter) {
    return new Chart(document.getElementById(id), {
        type: "line",
        data: {
            labels: [],
            datasets: [{
                data: [],
                borderColor: color,
                backgroundColor: color + "18",
                borderWidth: 1.5,
                pointRadius: 0,
                pointHitRadius: 10,
                pointHoverRadius: 4,
                tension: 0.3,
                fill: true,
            }]
        },
        plugins: [crosshairPlugin],
        options: {
            responsive: true,
            maintainAspectRatio: false,
            animation: false,
            interaction: { mode: "index", intersect: false },
            plugins: {
                legend: { display: false },
                tooltip: {
                    mode: "index",
                    intersect: false,
                    callbacks: {
                        label: ctx => yFormatter ? yFormatter(ctx.parsed.y) : ctx.parsed.y
                    }
                }
            },
            scales: {
                x: { display: true, ticks: { color: "#7a90a8", maxTicksLimit: 6, maxRotation: 0 }, grid: { display: false } },
                y: {
                    beginAtZero: true,
                    grid: { color: "#1a2233" },
                    ticks: { color: "#7a90a8", callback: v => yFormatter ? yFormatter(v) : v }
                }
            }
        }
    });
}

function _mkDualChart(id, label1, color1, label2, color2, yFormatter) {
    return new Chart(document.getElementById(id), {
        type: "line",
        data: {
            labels: [],
            datasets: [
                {
                    label: label1,
                    data: [],
                    borderColor: color1,
                    backgroundColor: color1 + "18",
                    borderWidth: 1.5,
                    pointRadius: 0,
                    pointHitRadius: 10,
                    pointHoverRadius: 4,
                    tension: 0.3,
                    fill: true,
                },
                {
                    label: label2,
                    data: [],
                    borderColor: color2,
                    backgroundColor: color2 + "18",
                    borderWidth: 1.5,
                    pointRadius: 0,
                    pointHitRadius: 10,
                    pointHoverRadius: 4,
                    tension: 0.3,
                    fill: true,
                },
            ],
        },
        plugins: [crosshairPlugin],
        options: {
            responsive: true,
            maintainAspectRatio: false,
            animation: false,
            interaction: { mode: "index", intersect: false },
            plugins: {
                legend: { display: true, labels: { color: "#7a90a8", boxWidth: 12 } },
                tooltip: {
                    mode: "index",
                    intersect: false,
                    callbacks: {
                        label: ctx => `${ctx.dataset.label}: ${yFormatter ? yFormatter(ctx.parsed.y) : ctx.parsed.y}`
                    }
                }
            },
            scales: {
                x: { display: true, ticks: { color: "#7a90a8", maxTicksLimit: 6, maxRotation: 0 }, grid: { display: false } },
                y: {
                    beginAtZero: true,
                    grid: { color: "#1a2233" },
                    ticks: { color: "#7a90a8", callback: v => yFormatter ? yFormatter(v) : v }
                }
            }
        }
    });
}

// _fmtAnnRate renders an announces/second figure: sub-1 rates keep two
// decimals (a small instance announces a few times a minute), larger ones
// round, since 87.4/s and 87/s say the same thing.
function _fmtAnnRate(v) {
    v = v ?? 0;
    if (v > 0 && v < 1) return v.toFixed(2) + "/s";
    return (v >= 10 ? v.toFixed(0) : v.toFixed(1)) + "/s";
}

// Time-based moving average: each point is the mean of the samples in the
// `win` seconds up to it. The raw 5 s announce rate swings by a third on a
// schedule that is perfectly steady -- deadlines are discrete and bunch -- and
// that swing was read as irregularity that was not there.
function _movingAvg(history, key, win) {
    const out = new Array(history.length);
    let sum = 0, j = 0;
    for (let i = 0; i < history.length; i++) {
        sum += history[i][key] ?? 0;
        while (history[i].ts - history[j].ts > win) { sum -= history[j][key] ?? 0; j++; }
        out[i] = sum / (i - j + 1);
    }
    return out;
}

// The announce figures above the charts, from the newest samples.
//
// The achieved rate is averaged over the last five minutes, like the chart,
// and set against the rate the schedule needs; the other three are what the
// scheduler published at the last sample. Each carries a word, not only a
// colour, so the card reads without knowing the thresholds.
function _renderAnnounceFigures(history) {
    const set = (id, text, cls) => {
        const el = document.getElementById(id);
        if (!el) return;
        el.textContent = text;
        if (cls !== undefined) el.className = "bm-metric-value" + (cls ? " " + cls : "");
    };
    const last = history.length ? history[history.length - 1] : null;
    // A node on an older release records none of these: say so, rather than
    // printing zeros that read as "all is well".
    if (!last || !(last.hoard_announce_concurrency > 0)) {
        for (const id of ["bm-ann-rate", "bm-ann-late", "bm-ann-conc", "bm-ann-429"]) set(id, "--", "");
        for (const id of ["bm-ann-rate-sub", "bm-ann-late-sub", "bm-ann-conc-sub", "bm-ann-429-sub"]) set(id, "");
        set("bm-ann-note", t("not measured yet"));   // one note for the whole line
        return;
    }
    set("bm-ann-note", "");
    // The last minute, not five: right after a restart the need starts again
    // from zero while five minutes of history still hold the old rate, and the
    // card read "419/s of 8/s needed" in green.
    const recent = history.filter(p => p.ts > last.ts - 60);
    const rate = recent.reduce((a, p) => a + (p.hoard_announce_rate ?? 0), 0) / recent.length;
    const need = last.hoard_announce_needed ?? 0;
    const ratio = need > 0 ? rate / need : 1;
    set("bm-ann-rate", _fmtAnnRate(rate), ratio >= 0.95 ? "bm-good" : ratio >= 0.9 ? "bm-amber" : "bm-warn");
    set("bm-ann-rate-sub", t("of {need} needed", { need: _fmtAnnRate(need) }));

    const late = last.hoard_announce_late ?? 0, p90 = last.hoard_announce_lag_p90 ?? 0;
    set("bm-ann-late", fmtInt(late), late === 0 ? "bm-good" : p90 < 300 ? "bm-amber" : "bm-warn");
    set("bm-ann-late-sub", late === 0 ? t("on time")
        : t("median {p50}, p90 {p90}", { p50: _fmtLag(last.hoard_announce_lag_p50), p90: _fmtLag(p90) }));

    // Out now against allowed: a limit that is never used means the limit is
    // not what holds the schedule back.
    set("bm-ann-conc", fmtInt(last.hoard_announce_in_flight ?? 0) + " / " + fmtInt(last.hoard_announce_concurrency), "");
    set("bm-ann-conc-sub", t("latency {s}", { s: ((last.hoard_announce_latency_ms ?? 0) / 1000).toFixed(2) + " s" }));

    const pct = last.hoard_announce_throttled_pct ?? 0;
    set("bm-ann-429", pct.toFixed(1) + " %", pct < 0.5 ? "bm-good" : pct < 2 ? "bm-amber" : "bm-warn");
    set("bm-ann-429-sub", pct < 2 ? t("trackers accept the pace") : t("backing off"));
}

// A delay in seconds, at the precision it deserves.
function _fmtLag(s) {
    s = s ?? 0;
    if (s < 60) return Math.round(s) + "s";
    if (s < 3600) return Math.round(s / 60) + "min";
    return (s / 3600).toFixed(1) + "h";
}

// Samples recorded before a release knew a figure carry 0 for it. Drawn as 0
// they would claim "nothing needed, nobody late"; drawn as gaps they say
// "not measured yet", which is the truth.
const _orGap = v => (v ? v : null);

function _updateDualChart(chart, history, key1, key2) {
    chart.data.labels = history.map(p => _bmLabel(p.ts));
    chart.data.datasets[0].data = history.map(p => p[key1] ?? 0);
    chart.data.datasets[1].data = history.map(p => p[key2] ?? 0);
    _setPeaks(chart, 2, [[0, key1], [1, key2]], history);
    chart.update("none");
}

function _initBmCharts() {
    Chart.defaults.color = "#7a90a8";
    // The peak traces (see _setPeaks) are the same series as the line above them.
    Chart.defaults.plugins.legend.labels.filter = item => !String(item.text).startsWith("↑");
    _bmCharts = {
        // Debit, donc formatSpeed : il suit le reglage Vitesses (octets/s ou bits/s).
        // formatBytes ne connait que le reglage Tailles et rendait toujours des KiB/s.
        upload:    _mkDualChart("chart-upload", "Race", "#f0883e", "Hoard", "#3fb950", formatSpeed),
        totalUploaded: new Chart(document.getElementById("chart-total-uploaded"), {
            type: "bar",
            data: {
                labels: [],
                datasets: [
                    { label: "Race", data: [], backgroundColor: "#f0883e99", stack: "ul" },
                    { label: "Hoard", data: [], backgroundColor: "#3fb95099", stack: "ul" },
                ],
            },
            plugins: [crosshairPlugin],
            options: {
                responsive: true,
                maintainAspectRatio: false,
                animation: false,
                interaction: { mode: "index", intersect: false },
                plugins: {
                    legend: { display: true, labels: { color: "#7a90a8", boxWidth: 12 } },
                    tooltip: {
                        mode: "index",
                        intersect: false,
                        callbacks: {
                            label: ctx => `${ctx.dataset.label}: ${formatBytes(ctx.parsed.y)}`,
                            afterBody: ctx => {
                                const idx = ctx[0].dataIndex;
                                const total = ctx[0].chart.data.datasets.reduce((s, d) => s + (d.data[idx] || 0), 0);
                                return `\nTotal: ${formatBytes(total)}`;
                            },
                        },
                    },
                },
                scales: {
                    x: { display: true, stacked: true, ticks: { color: "#7a90a8", maxTicksLimit: 6, maxRotation: 0 }, grid: { display: false } },
                    y: {
                        beginAtZero: true,
                        stacked: true,
                        grid: { color: "#1a2233" },
                        ticks: { color: "#7a90a8", callback: v => formatBytes(v) },
                    },
                },
            },
        }),
        uploading: new Chart(document.getElementById("chart-uploading"), {
            type: "line",
            data: {
                labels: [],
                datasets: [
                    { label: t("Race UL"), data: [], borderColor: "#f0883e", backgroundColor: "#f0883e18", borderWidth: 1.5, pointRadius: 0, pointHitRadius: 10, pointHoverRadius: 4, tension: 0.3, fill: false },
                    { label: t("Hoard UL"), data: [], borderColor: "#3fb950", backgroundColor: "#3fb95018", borderWidth: 1.5, pointRadius: 0, pointHitRadius: 10, pointHoverRadius: 4, tension: 0.3, fill: false },
                    { label: t("Race Peers"), data: [], borderColor: "#bc8cff", backgroundColor: "#bc8cff18", borderWidth: 1, pointRadius: 0, pointHitRadius: 10, pointHoverRadius: 4, tension: 0.3, fill: false, borderDash: [4, 2] },
                    { label: t("Hoard Peers"), data: [], borderColor: "#58a6ff", backgroundColor: "#58a6ff18", borderWidth: 1, pointRadius: 0, pointHitRadius: 10, pointHoverRadius: 4, tension: 0.3, fill: false, borderDash: [4, 2] },
                ],
            },
            plugins: [crosshairPlugin],
            options: {
                responsive: true, maintainAspectRatio: false, animation: false,
                interaction: { mode: "index", intersect: false },
                plugins: {
                    legend: { display: true, labels: { color: "#7a90a8", boxWidth: 12 } },
                    tooltip: { mode: "index", intersect: false },
                },
                scales: {
                    x: { display: true, ticks: { color: "#7a90a8", maxTicksLimit: 6, maxRotation: 0 }, grid: { display: false } },
                    y: { beginAtZero: true, grid: { color: "#1a2233" }, ticks: { color: "#7a90a8" } },
                },
            },
        }),
        announce: new Chart(document.getElementById("chart-announce"), {
            type: "line",
            data: {
                labels: [],
                // Averaged over 5 minutes, against what the schedule NEEDS: the
                // gap between the two is the lateness building up. Failures are
                // their own series and never added to the rate -- a dead tracker
                // answers fast, and summed in it looked like a burst of activity.
                datasets: [
                    { label: t("Hoard announces/s (5 min)"), data: [], borderColor: "#3fb950", backgroundColor: "#3fb95018", borderWidth: 2, pointRadius: 0, pointHitRadius: 10, pointHoverRadius: 4, tension: 0.3, fill: false },
                    { label: t("Hoard needed/s"), data: [], borderColor: "#c9d1d9", borderWidth: 1.5, pointRadius: 0, pointHitRadius: 10, pointHoverRadius: 4, tension: 0, fill: false, borderDash: [6, 4], spanGaps: false },
                    { label: t("Hoard failed/s (5 min)"), data: [], borderColor: "#d29922", borderWidth: 1, pointRadius: 0, pointHitRadius: 10, pointHoverRadius: 4, tension: 0.3, fill: false, borderDash: [4, 2] },
                    { label: t("Race announces/s (5 min)"), data: [], borderColor: "#f0883e", borderWidth: 1.5, pointRadius: 0, pointHitRadius: 10, pointHoverRadius: 4, tension: 0.3, fill: false },
                    { label: t("Race failed/s (5 min)"), data: [], borderColor: "#f85149", borderWidth: 1, pointRadius: 0, pointHitRadius: 10, pointHoverRadius: 4, tension: 0.3, fill: false, borderDash: [4, 2] },
                    { label: t("Hoard raw (5 s)"), data: [], borderColor: "#3fb95033", borderWidth: 1, pointRadius: 0, pointHitRadius: 0, pointHoverRadius: 0, tension: 0, fill: false },
                ],
            },
            plugins: [crosshairPlugin],
            options: {
                responsive: true, maintainAspectRatio: false, animation: false,
                interaction: { mode: "index", intersect: false },
                plugins: {
                    legend: { display: true, labels: { color: "#7a90a8", boxWidth: 12 } },
                    tooltip: {
                        mode: "index", intersect: false,
                        callbacks: { label: ctx => `${ctx.dataset.label}: ${_fmtAnnRate(ctx.parsed.y)}` },
                    },
                },
                scales: {
                    x: { display: true, ticks: { color: "#7a90a8", maxTicksLimit: 6, maxRotation: 0 }, grid: { display: false } },
                    y: { beginAtZero: true, grid: { color: "#1a2233" }, ticks: { color: "#7a90a8", callback: v => _fmtAnnRate(v) } },
                },
            },
        }),
        raceEvents: new Chart(document.getElementById("chart-share"), {
            type: "bar",
            data: {
                labels: [],
                datasets: [
                    { label: "Added", data: [], backgroundColor: "#58a6ff99", stack: "ev" },
                    { label: "Completed", data: [], backgroundColor: "#3fb95099", stack: "ev" },
                    { label: "1st Upload", data: [], backgroundColor: "#f0883e99", stack: "ev" },
                ],
            },
            plugins: [crosshairPlugin],
            options: {
                responsive: true, maintainAspectRatio: false, animation: false,
                interaction: { mode: "index", intersect: false },
                plugins: {
                    legend: { display: true, labels: { color: "#7a90a8", boxWidth: 12 } },
                    tooltip: { mode: "index", intersect: false },
                },
                scales: {
                    x: { display: true, ticks: { color: "#7a90a8", maxTicksLimit: 6, maxRotation: 0 }, grid: { display: false } },
                    y: { beginAtZero: true, stacked: true, grid: { color: "#1a2233" }, ticks: { color: "#7a90a8", stepSize: 1 } },
                },
            },
        }),
        iowait:    _mkChart("chart-iowait",    "#f85149", v => v.toFixed(1) + "%"),
        arcMiss:   _mkChart("chart-arc-miss",  "#e3b341", v => v.toFixed(1)),
        vpn: new Chart(document.getElementById("chart-vpn"), {
            type: "line",
            data: {
                labels: [],
                datasets: [
                    {
                        label: "Upload",
                        data: [],
                        borderColor: "#f0883e",
                        backgroundColor: "#f0883e18",
                        borderWidth: 1.5,
                        pointRadius: 4,
                        pointHitRadius: 10,
                        pointHoverRadius: 6,
                        tension: 0.2,
                        fill: false,
                        spanGaps: false,
                    },
                    {
                        label: "Download",
                        data: [],
                        borderColor: "#58a6ff",
                        backgroundColor: "#58a6ff18",
                        borderWidth: 1.5,
                        pointRadius: 4,
                        pointHitRadius: 10,
                        pointHoverRadius: 6,
                        tension: 0.2,
                        fill: false,
                        spanGaps: false,
                    },
                ],
            },
            plugins: [crosshairPlugin],
            options: {
                responsive: true,
                maintainAspectRatio: false,
                animation: false,
                interaction: { mode: "index", intersect: false },
                plugins: {
                    legend: { display: true, labels: { color: "#7a90a8", boxWidth: 12 } },
                    tooltip: {
                        mode: "index",
                        intersect: false,
                        callbacks: {
                            title: items => {
                                const ts = _vpnHistoryRef[items[0]?.dataIndex]?.ts;
                                return ts ? new Date(ts * 1000).toLocaleString() : "";
                            },
                            label: ctx => `${ctx.dataset.label}: ${ctx.parsed.y?.toFixed(1) ?? "-"} Mbps`,
                        },
                    },
                },
                scales: {
                    x: { display: true, ticks: { color: "#7a90a8", maxTicksLimit: 7, maxRotation: 0, autoSkip: true }, grid: { display: false } },
                    y: {
                        beginAtZero: true,
                        grid: { color: "#1a2233" },
                        ticks: { color: "#7a90a8", callback: v => v.toFixed(0) + " M" },
                    },
                },
            },
        }),
    };
}

function _updateChart(chart, history, key) {
    chart.data.labels = history.map(p => _bmLabel(p.ts));
    chart.data.datasets[0].data = history.map(p => p[key] ?? 0);
    _setPeaks(chart, 1, [[0, key]], history);
    chart.update("none");
}

// Range selector
document.querySelectorAll(".bm-range-btn").forEach(btn => {
    btn.addEventListener("click", () => {
        document.querySelectorAll(".bm-range-btn").forEach(b => b.classList.remove("active"));
        btn.classList.add("active");
        _bmSpan = parseInt(btn.dataset.span);
        updateBenchmark(true);
    });
});

// Colours for engines beyond race (orange) and hoard (green).
const _EXTRA_ENGINE_COLORS = ["#58a6ff", "#bc8cff", "#f778ba", "#39c5cf", "#d29922"];

// A table row per engine: race and hoard are fixed rows, the others are drawn
// here. An engine that COUNTS zero torrents is dimmed; idle is not empty.
function _engineIsEmpty(e) { return typeof e.torrents === "number" && e.torrents === 0; }
function _extraEngineRowsHtml(extra) {
    return extra.map(e => `<tr class="${_engineIsEmpty(e) ? "bm-empty" : ""}" data-engine="${esc(e.id)}">` +
        `<td class="bm-eng-name">${esc(e.id)}</td><td class="num">${formatSpeed(e.upload_rate || 0)}</td>` +
        `<td class="num">${formatSpeed(e.download_rate || 0)}</td><td class="num">${fmtInt(e.peers || 0)}</td>` +
        `<td class="num">${typeof e.torrents === "number" ? fmtInt(e.torrents) : "--"}</td></tr>`).join("");
}
function _renderExtraBenchCards(engines) {
    const box = document.getElementById("bm-extra-engines");
    if (!box) return;
    box.innerHTML = _extraEngineRowsHtml(engines.filter(e => e.id !== "race" && e.id !== "hoard"));
    for (const e of engines) {
        if (e.id !== "race" && e.id !== "hoard") continue;
        const tr = document.getElementById("bm-row-" + e.id), n = document.getElementById("bm-" + e.id + "-torrents");
        if (tr) tr.classList.toggle("bm-empty", _engineIsEmpty(e));
        if (n && typeof e.torrents === "number") n.textContent = fmtInt(e.torrents);
    }
}

// The live cards of the Performance tab, from the status frame the header
// already follows. The range charts below keep their own slower refresh.
function _renderBenchmarkLive(data) {
    if (!data || document.hidden || !document.getElementById("tab-benchmark")?.classList.contains("active")) return;
    const set = (id, value) => { const el = document.getElementById(id); if (el) el.textContent = value; };
    if (data.race) {
        set("bm-race-upload", formatSpeed(data.race.total_upload_rate ?? 0));
        set("bm-race-download", formatSpeed(data.race.total_download_rate ?? 0));
        set("bm-race-peers", fmtInt(data.race.total_peers ?? 0));
    }
    if (data.hoard) {
        set("bm-hoard-upload", formatSpeed(data.hoard.active_upload_rate ?? 0));
        set("bm-hoard-download", formatSpeed(data.hoard.active_download_rate ?? 0));
        set("bm-hoard-peers", fmtInt(data.hoard.active_peers ?? 0));
    }
    if (Array.isArray(data.engines)) _renderExtraBenchCards(data.engines.map(e => ({ ...e.stats, id: e.id })));
    const p = data.performance;
    if (p) {
        _showZfsOnly(p.zfs);
        // IOWait needs /proc/stat, not ZFS. A daemon that does not say (older)
        // is read as before: shown once the sampler has measured.
        const io = p.has_iowait ?? p.measured;
        set("bm-iowait", io ? (p.iowait_pct ?? 0).toFixed(1) + "%" : "-");
        set("bm-arc-hit", p.measured ? (p.arc_hit_rate_pct ?? 0).toFixed(1) + "%" : "-");
        set("bm-arc-miss", p.measured ? (p.arc_miss_per_sec ?? 0).toFixed(1) + "/s" : "-");
        set("bm-arc-size", p.measured ? formatBytes(p.arc_size_bytes ?? 0) : "-");
        _renderReadCache(p.read_cache);
    }
}

// The ARC cards and chart belong to a ZFS host: elsewhere there is nothing to
// read and a row of zeros looks like a cache that is not working. Only an
// explicit `false` hides them, so a daemon that does not say keeps them.
function _showZfsOnly(zfs) {
    const hide = zfs === false;
    document.querySelectorAll("#tab-benchmark [data-zfs-only]").forEach(el => {
        el.style.display = hide ? "none" : "";
    });
}

// The daemon's own read cache. It sends counters since start; a rate is the
// difference between two frames, so a busy minute moves it and the history
// since boot does not.
let _rcPrev = null;
function _renderReadCache(rc, now = Date.now()) {
    if (!rc) return;
    const set = (id, v) => { const el = document.getElementById(id); if (el) el.textContent = v; };
    set("bm-rc-size", formatBytes(rc.bytes ?? 0));
    set("bm-rc-size-sub", "/ " + formatBytes(rc.budget_bytes ?? 0));
    const prev = _rcPrev;
    _rcPrev = { t: now, hits: rc.hits ?? 0, reads: rc.reads ?? 0,
                issued: rc.prefetch_issued ?? 0, wasted: rc.prefetch_wasted ?? 0 };
    if (!prev || now <= prev.t) return;       // the first frame has nothing to difference
    const dt = (now - prev.t) / 1000;
    const dh = Math.max(0, _rcPrev.hits - prev.hits);
    const dr = Math.max(0, _rcPrev.reads - prev.reads);
    const di = Math.max(0, _rcPrev.issued - prev.issued);
    const dw = Math.max(0, _rcPrev.wasted - prev.wasted);
    // No request in the interval: say nothing new rather than 0 % or 100 %.
    if (dh + dr > 0) set("bm-rc-hit", (dh / (dh + dr) * 100).toFixed(1) + "%");
    set("bm-rc-reads", (dr / dt).toFixed(1) + "/s");
    if (di > 0) set("bm-rc-waste", Math.min(100, dw / di * 100).toFixed(1) + "%");
}

// One point per pixel the graphs are wide: more could not be told apart, fewer
// would blur a burst. A window that already fits (15 min, an hour) stays raw.
function _bmPoints() {
    const w = document.getElementById("chart-upload")?.parentElement?.clientWidth || 1000;
    return Math.min(2500, Math.max(600, Math.round(w)));
}

// A bucket's mean says how busy it was, its peak says whether it spiked. The
// peak is drawn under each line as a faint trace of the same colour, from the
// `<key>_max` the server adds to a folded window (a raw window has none, and
// the traces go away). Their legend entries are hidden by the chart defaults.
function _setPeaks(chart, primary, pairs, history) {
    chart.data.datasets.length = primary;
    const folded = history.length > 0 && (pairs[0][1] + "_max") in history[0];
    if (folded) {
        for (const [i, key] of pairs) {
            const base = chart.data.datasets[i];
            chart.data.datasets.push({
                label: "↑ " + (base.label ?? "peak"), data: history.map(p => p[key + "_max"] ?? 0),
                borderColor: base.borderColor + "55", backgroundColor: "transparent",
                borderWidth: 1, pointRadius: 0, pointHitRadius: 0, pointHoverRadius: 0,
                tension: 0, fill: false, isPeak: true,
            });
        }
    }
}

function _renderBenchmarkCards(cur) {
    _renderExtraBenchCards(cur.engines || []);
    _showZfsOnly(cur.zfs);
    _renderReadCache(cur.read_cache);
    document.getElementById("bm-race-upload").textContent   = formatSpeed(cur.race_upload_rate ?? 0);
    document.getElementById("bm-race-download").textContent = formatSpeed(cur.race_download_rate ?? 0);
    document.getElementById("bm-hoard-upload").textContent  = formatSpeed(cur.hoard_upload_rate ?? 0);
    const hoard = (cur.engines || []).find(e => e.id === "hoard");
    document.getElementById("bm-hoard-download").textContent = formatSpeed(hoard?.download_rate ?? 0);
    document.getElementById("bm-hoard-peers").textContent    = fmtInt(cur.hoard_peers ?? hoard?.peers ?? 0);
    document.getElementById("bm-race-peers").textContent    = (cur.race_peers ?? 0).toFixed(0);
    document.getElementById("bm-iowait").textContent        = (cur.iowait_pct ?? 0).toFixed(1) + "%";
    document.getElementById("bm-arc-hit").textContent       = (cur.arc_hit_rate_pct ?? 0).toFixed(1) + "%";
    document.getElementById("bm-arc-miss").textContent      = (cur.arc_miss_per_sec ?? 0).toFixed(1) + "/s";
    document.getElementById("bm-arc-size").textContent      = formatBytes(cur.arc_size_bytes ?? 0);
}

// The charts are asked for again every span / 60 (15 min -> 15 s, 1 h ->
// 1 min), within 15 s and 5 min. The live cards above them follow the status
// stream, about once a second, and never wait for the charts.
let _bmHistoryAt = 0;
function _bmHistoryEvery() {
    return Math.min(300000, Math.max(15000, (_bmSpan / 60) * 1000));
}

// `force` is a click: a tab opened or a range chosen draws the charts now.
async function updateBenchmark(force) {
    try {
        const now = Date.now() / 1000;
        const start = now - _bmSpan;
        const due = force === true || !_bmCharts || Date.now() - _bmHistoryAt >= _bmHistoryEvery();

        if (!due) {
            // The cards follow the status stream; asking is the fallback for a
            // stream that is down.
            if (!_liveStreamFresh()) _renderBenchmarkCards(await api("/api/benchmark/current"));
            return;
        }
        _bmHistoryAt = Date.now();
        const points = _bmPoints();
        const [cur, history, extraHistory, recent] = await Promise.all([
            api("/api/benchmark/current"),
            api(`/api/benchmark/range?start=${start}&end=${now}&points=${points}`),
            // The engines beyond race and hoard, from their own table.
            api(`/api/benchmark/engines?start=${start}&end=${now}&points=${points}`).catch(() => ({})),
            // The announce card speaks of the last minute: the raw samples of
            // the last five, whatever the span the charts show.
            api(`/api/benchmark/range?start=${now - 300}&end=${now}&bucket=5`).catch(() => []),
        ]);

        if (!_bmCharts) _initBmCharts();
        _renderBenchmarkCards(cur);

        // Range hint
        document.getElementById("bm-range-hint").textContent =
            history.length > 0
                ? t("{n} points · {from} → {to}", {
                    n: history.length,
                    from: new Date(history[0].ts * 1000).toLocaleString(),
                    to: new Date(history[history.length-1].ts * 1000).toLocaleString() })
                : t("No data for this range");

        // Charts
        _updateDualChart(_bmCharts.upload, history, "race_upload_rate", "hoard_upload_rate");
        // One more line per extra engine, on the same time axis. The server
        // averages them into buckets of max(5 s, span / 300); the same bucket
        // here puts each history point on its engine row.
        const _extraIds = Object.keys(extraHistory || {}).sort();
        const _bucket = Math.max(5, (now - start) / points);
        const _extraAt = {};
        _extraIds.forEach(id => {
            const m = new Map();
            (extraHistory[id] || []).forEach(r => m.set(Math.floor(r.ts / _bucket) * _bucket, r));
            _extraAt[id] = p => m.get(Math.floor(p.ts / _bucket) * _bucket);
        });
        {
            const c = _bmCharts.upload;
            c.data.datasets.length = 2;
            _extraIds.forEach((id, i) => {
                const color = _EXTRA_ENGINE_COLORS[i % _EXTRA_ENGINE_COLORS.length];
                c.data.datasets.push({
                    label: id, data: history.map(p => { const r = _extraAt[id](p); return r ? r.upload_rate : null; }),
                    borderColor: color, backgroundColor: color + "18", borderWidth: 1.5,
                    pointRadius: 0, pointHitRadius: 10, pointHoverRadius: 4, tension: 0.3, fill: false, spanGaps: true,
                });
            });
            // The extra engines sit after the two series; the peaks go after them.
            _setPeaks(c, c.data.datasets.length, [[0, "race_upload_rate"], [1, "hoard_upload_rate"]], history);
            c.update("none");
        }

        // Total uploaded, 20 stacked bars, each = sum of volume in bucket
        {
            const N = 20;
            if (history.length >= 2) {
                const tMin = history[0].ts, tMax = history[history.length - 1].ts;
                const bucketSize = (tMax - tMin) / N;
                const durEl = document.getElementById("bm-bar-duration-uploaded");
                if (durEl) durEl.textContent = "(" + _fmtDuration(bucketSize) + "/bar)";
                const labels = [], raceVol = new Float64Array(N), hoardVol = new Float64Array(N), extraVol = new Float64Array(N);
                for (let b = 0; b < N; b++) {
                    const mid = tMin + bucketSize * (b + 0.5);
                    labels.push(_bmLabel(mid));
                }
                for (let i = 1; i < history.length; i++) {
                    const dt = history[i].ts - history[i - 1].ts;
                    const b = Math.min(Math.floor((history[i].ts - tMin) / bucketSize), N - 1);
                    raceVol[b] += (history[i].race_upload_rate ?? 0) * dt;
                    hoardVol[b] += (history[i].hoard_upload_rate ?? 0) * dt;
                    extraVol[b] += (history[i].extra_upload_rate ?? 0) * dt;
                }
                _bmCharts.totalUploaded.data.labels = labels;
                _bmCharts.totalUploaded.data.datasets[0].data = Array.from(raceVol);
                _bmCharts.totalUploaded.data.datasets[1].data = Array.from(hoardVol);
                // The other engines stacked on top, only when there are any.
                _bmCharts.totalUploaded.data.datasets.length = 2;
                if (_extraIds.length || extraVol.some(v => v > 0)) {
                    _bmCharts.totalUploaded.data.datasets.push({
                        label: t("Other engines"), data: Array.from(extraVol),
                        backgroundColor: _EXTRA_ENGINE_COLORS[0] + "99", stack: "ul",
                    });
                }
            } else {
                _bmCharts.totalUploaded.data.labels = [];
                _bmCharts.totalUploaded.data.datasets[0].data = [];
                _bmCharts.totalUploaded.data.datasets[1].data = [];
            }
            _bmCharts.totalUploaded.update("none");
        }

        // Currently Uploading + Peers (4 datasets)
        {
            const c = _bmCharts.uploading;
            c.data.labels = history.map(p => _bmLabel(p.ts));
            c.data.datasets[0].data = history.map(p => p.race_uploading ?? 0);
            c.data.datasets[1].data = history.map(p => p.hoard_uploading ?? 0);
            c.data.datasets[2].data = history.map(p => p.race_peers ?? 0);
            c.data.datasets[3].data = history.map(p => p.hoard_peers ?? 0);
            _setPeaks(c, 4, [[0, "race_uploading"], [1, "hoard_uploading"], [2, "race_peers"], [3, "hoard_peers"]], history);
            c.update("none");
        }
        // Announce rate: 5-minute averages against the rate the schedule needs.
        {
            const c = _bmCharts.announce;
            const W = 300;
            c.data.labels = history.map(p => _bmLabel(p.ts));
            c.data.datasets[0].data = _movingAvg(history, "hoard_announce_rate", W);
            c.data.datasets[1].data = history.map(p => _orGap(p.hoard_announce_needed));
            c.data.datasets[2].data = _movingAvg(history, "hoard_announce_fail_rate", W);
            c.data.datasets[3].data = _movingAvg(history, "race_announce_rate", W);
            c.data.datasets[4].data = _movingAvg(history, "race_announce_fail_rate", W);
            c.data.datasets[5].data = history.map(p => p.hoard_announce_rate ?? 0);
            c.update("none");
        }
        _renderAnnounceFigures(recent && recent.length ? recent : history);
        // Race Events, 20 stacked bars (added, completed, first_upload)
        {
            const N = 20;
            if (history.length >= 2) {
                const tMin = history[0].ts, tMax = history[history.length - 1].ts;
                const bucketSize = (tMax - tMin) / N;
                const durEl = document.getElementById("bm-bar-duration-events");
                if (durEl) durEl.textContent = "(" + _fmtDuration(bucketSize) + "/bar)";
                try {
                    const events = await api(`/api/benchmark/race-events?start=${tMin}&end=${tMax}`);
                    const labels = [];
                    const added = new Float64Array(N), completed = new Float64Array(N), firstUl = new Float64Array(N);
                    for (let b = 0; b < N; b++) labels.push(_bmLabel(tMin + bucketSize * (b + 0.5)));
                    if (events) for (const ev of events) {
                        const b = Math.min(Math.floor((ev.ts - tMin) / bucketSize), N - 1);
                        if (b < 0) continue;
                        if (ev.event === "added") added[b]++;
                        else if (ev.event === "completed") completed[b]++;
                        else if (ev.event === "first_upload") firstUl[b]++;
                    }
                    _bmCharts.raceEvents.data.labels = labels;
                    _bmCharts.raceEvents.data.datasets[0].data = Array.from(added);
                    _bmCharts.raceEvents.data.datasets[1].data = Array.from(completed);
                    _bmCharts.raceEvents.data.datasets[2].data = Array.from(firstUl);
                } catch(e) {
                    _bmCharts.raceEvents.data.labels = [];
                    _bmCharts.raceEvents.data.datasets.forEach(d => d.data = []);
                }
            } else {
                _bmCharts.raceEvents.data.labels = [];
                _bmCharts.raceEvents.data.datasets.forEach(d => d.data = []);
            }
            _bmCharts.raceEvents.update("none");
        }
        _updateChart(_bmCharts.iowait, history, "iowait_pct");
        _updateChart(_bmCharts.arcMiss, history, "arc_miss_per_sec");

        // VPN speedtest, 7-day window, axis in days
        const [vpnLatest, vpnHistory] = await Promise.all([
            api("/api/vpn-speedtest/latest").catch(() => null),
            api("/api/vpn-speedtest/history?hours=168").catch(() => []),
        ]);
        if (vpnLatest && vpnLatest.ts) {
            document.getElementById("vpn-ul").textContent = (vpnLatest.ul_mbps ?? 0).toFixed(1) + " Mbps";
            document.getElementById("vpn-dl").textContent = (vpnLatest.dl_mbps ?? 0).toFixed(1) + " Mbps";
            document.getElementById("vpn-ul-total").textContent = ((vpnLatest.ul_mbps ?? 0) + (vpnLatest.ul_torrent_mbps ?? 0)).toFixed(1) + " Mbps";
            document.getElementById("vpn-dl-total").textContent = ((vpnLatest.dl_mbps ?? 0) + (vpnLatest.dl_torrent_mbps ?? 0)).toFixed(1) + " Mbps";
            document.getElementById("vpn-ts").textContent = new Date(vpnLatest.ts * 1000).toLocaleString();
        }
        if (_bmCharts.vpn && vpnHistory.length > 0) {
            _vpnHistoryRef = vpnHistory;
            _bmCharts.vpn.data.labels = vpnHistory.map(p => _vpnDayLabel(p.ts));
            // Interpolate 0 values with previous point, mark them
            const ulData = [], dlData = [], ulColors = [], dlColors = [];
            const ulBase = "#f0883e", dlBase = "#58a6ff", interpColor = "#f8514988";
            let prevUl = null, prevDl = null;
            for (const p of vpnHistory) {
                if (p.ul_mbps > 0) { prevUl = p.ul_mbps; ulData.push(p.ul_mbps); ulColors.push(ulBase); }
                else { ulData.push(prevUl); ulColors.push(interpColor); }
                if (p.dl_mbps > 0) { prevDl = p.dl_mbps; dlData.push(p.dl_mbps); dlColors.push(dlBase); }
                else { dlData.push(prevDl); dlColors.push(interpColor); }
            }
            _bmCharts.vpn.data.datasets[0].data = ulData;
            _bmCharts.vpn.data.datasets[0].pointBackgroundColor = ulColors;
            _bmCharts.vpn.data.datasets[1].data = dlData;
            _bmCharts.vpn.data.datasets[1].pointBackgroundColor = dlColors;
            _bmCharts.vpn.update("none");
        }

    } catch (e) {
        console.error("Benchmark update error:", e);
    }
}

async function runVpnSpeedtest() {
    const btn = document.getElementById("vpn-run-btn");
    btn.disabled = true;
    btn.textContent = "⏳ " + t("Running…");
    try {
        const result = await api("/api/vpn-speedtest/run", { method: "POST" });
        document.getElementById("vpn-ul").textContent = (result.ul_mbps ?? 0).toFixed(1) + " Mbps";
        document.getElementById("vpn-dl").textContent = (result.dl_mbps ?? 0).toFixed(1) + " Mbps";
        document.getElementById("vpn-ul-total").textContent = ((result.ul_mbps ?? 0) + (result.ul_torrent_mbps ?? 0)).toFixed(1) + " Mbps";
        document.getElementById("vpn-dl-total").textContent = ((result.dl_mbps ?? 0) + (result.dl_torrent_mbps ?? 0)).toFixed(1) + " Mbps";
        document.getElementById("vpn-ts").textContent = new Date(result.ts * 1000).toLocaleString();
    } catch (e) {
        // The daemon says why (no server, a SOCKS5 way out, iperf3's own
        // error): shown where the time of the last test goes.
        document.getElementById("vpn-ts").textContent = t("Error: {msg}", { msg: e.message });
        console.error("VPN speedtest error:", e);
    } finally {
        btn.disabled = false;
        btn.textContent = "▶ " + t("Run now");
    }
}

// ─── Comparaison A/B ────────────────────────────────────

async function runCompare() {
    const startVal = document.getElementById("cmp-start").value;
    const midVal   = document.getElementById("cmp-mid").value;
    const endVal   = document.getElementById("cmp-end").value;
    const errEl    = document.getElementById("cmp-error");
    const resEl    = document.getElementById("cmp-result");

    errEl.style.display = "none";
    resEl.style.display = "none";

    if (!startVal || !midVal || !endVal) {
        errEl.textContent = t("Fill in all three dates.");
        errEl.style.display = "block";
        return;
    }

    const start = new Date(startVal).getTime() / 1000;
    const mid   = new Date(midVal).getTime() / 1000;
    const end   = new Date(endVal).getTime() / 1000;

    if (start >= mid || mid >= end) {
        errEl.textContent = t("Dates must be in order: start < middle < end.");
        errEl.style.display = "block";
        return;
    }

    try {
        const data = await api(`/api/benchmark/compare?start=${start}&mid=${mid}&end=${end}`);

        if (!data.metrics) {
            errEl.textContent = t("No data for this range.");
            errEl.style.display = "block";
            return;
        }

        document.getElementById("cmp-counts").textContent =
            t("P1: {p1} samples, P2: {p2} samples", { p1: data.p1_count, p2: data.p2_count });

        const tbody = document.getElementById("cmp-tbody");
        tbody.innerHTML = Object.entries(data.metrics).map(([col, v]) => {
            const meta = BM_META[col] || { label: col, fmt: x => x.toFixed(2), hb: null };
            const delta = v.delta_avg_pct;
            const improved = meta.hb === true ? delta > 0 : meta.hb === false ? delta < 0 : null;
            const deltaColor = improved === null ? "var(--text-secondary)"
                             : improved           ? "var(--accent-green)"
                             :                      "var(--accent-red)";
            const arrow = improved === null ? "" : improved ? " ▲" : " ▼";
            const sign  = delta > 0 ? "+" : "";
            return `<tr>
                <td class="cmp-col-label">${t(meta.label)}</td>
                <td>${meta.fmt(v.p1.avg)}</td>
                <td class="cmp-secondary">${meta.fmt(v.p1.max)}</td>
                <td>${meta.fmt(v.p2.avg)}</td>
                <td class="cmp-secondary">${meta.fmt(v.p2.max)}</td>
                <td style="color:${deltaColor};font-weight:700">${sign}${delta.toFixed(1)}%${arrow}</td>
            </tr>`;
        }).join("");

        resEl.style.display = "block";
    } catch (e) {
        errEl.textContent = t("Error: {msg}", { msg: e.message });
        errEl.style.display = "block";
    }
}

// ─── Metrics uptime ─────────────────────────────────────

// ─── Race drain policy panel (Phase 1) ─────────────────
// The drain's own words, so the panel and the daemon cannot drift apart.
const RP_TIP =
    "<b>What the drain does, in order.</b><br>"
    + "1. Every <b>check</b> seconds it measures THIS volume.<br>"
    + "2. Above <b>start</b> it walks its torrents <b>oldest first</b> until usage is back down to <b>down to</b>.<br>"
    + "3. What happens to each one comes from <b>its tracker's seed obligation</b>, never from disk pressure:<br>"
    + "&bull; obligation <b>met</b>: deleted, data erased.<br>"
    + "&bull; obligation <b>not met yet</b>: <b>graduated</b> to its category's destination, it keeps seeding there.<br>"
    + "&bull; tracker <b>not declared</b>: counts as not met, so it is never deleted by mistake, but it still leaves the SSD by moving.<br>"
    + "4. A torrent that still owes time and whose category has no destination is <b>stuck</b>: neither deletable nor movable. It is logged by name.<br>"
    + "The minimum is declared <b>per tracker</b>, in the Trackers tab, not here.";

// Appended per card: the tick is global and needs a restart, so it is stated
// here rather than shown as a field among thresholds that apply immediately.
function _rpTip() {
    const s = _rpDefaults || {};
    return RP_TIP + "<br><br>" + t("Checked every {n}s, and the default for a new volume is {hi}% / {lo}%. Both are in Config.",
        { n: s.check_interval ?? "?", hi: s.default_high_watermark ?? "?", lo: s.default_low_watermark ?? "?" });
}

let _rpVols = [];
let _rpDefaults = {};
// Which volumes have their history open, by id. The panel polls and rebuilds
// its cards, so without this an open history closes itself a second later --
// under the hand of whoever opened it.
let _rpHistOpen = new Set();
async function loadRacePolicy() {
    let st;
    try { st = await api("/api/drain/status"); } catch (e) { return; }
    const box = document.getElementById("rp-volumes");
    if (!box) return;
    _rpDefaults = st;
    _rpVols = st.volumes || [];
    if (!_rpVols.length) {
        box.innerHTML = '<div class="rp2"><div class="rp2-row"><span class="rp2-disk">'
            + esc(t("No race volume yet. One appears as soon as a race torrent has data on disk."))
            + "</span></div></div>";
        return;
    }
    // Never redraw under the user's fingers: this polls, and rebuilding the
    // markup while a threshold is half typed would eat the edit.
    if (box.contains(document.activeElement)) return;
    // The open histories are fetched first and written with their cards, in one
    // assignment. Rebuilding a card with its history still hidden and showing it
    // after a fetch made every open history blink on each one-second poll.
    const hists = await _rpFetchOpenHists();
    if (box.contains(document.activeElement)) return;
    box.innerHTML = _rpVols.map((v, i) => _rpVolCard(v, i, hists[v.id])).join("");
    _rpLoadGraduations();
}
// The drain history table for each open volume, keyed by volume id. One request
// serves every card, filtered per volume (the list is capped at 50 rows).
async function _rpFetchOpenHists() {
    const out = {};
    if (!_rpHistOpen.size) return out;
    let h;
    try { h = await api("/api/drain/history"); } catch (e) { h = []; }
    for (const id of _rpHistOpen) out[id] = _rpHistHtml((h || []).filter(d => d.volume === id));
    return out;
}
function _rpHistHtml(rows) {
    if (!rows.length) return '<div class="rp2-disk" style="padding:8px 0">' + t("No drain on this volume yet.") + "</div>";
    return "<table><thead><tr><th>" + t("When") + "</th><th>" + t("Before") + "</th><th>"
        + t("After") + "</th><th>" + t("Freed") + "</th><th>" + t("Deleted") + "</th><th>"
        + t("Graduated") + "</th><th>" + t("Stuck") + "</th><th>" + t("Unfinished") + "</th></tr></thead><tbody>"
        + rows.map(d => "<tr><td>" + new Date((d.timestamp || 0) * 1000).toLocaleString() + "</td><td>"
            + (d.before_pct ?? 0) + "%</td><td>" + (d.after_pct ?? 0) + "%</td><td>"
            + formatBytes(d.freed || 0) + "</td><td>" + (d.deleted || 0) + "</td><td>"
            + (d.graduated || 0) + "</td><td>" + (d.stuck || 0) + "</td><td>" + (d.unfinished || 0) + "</td></tr>").join("")
        + "</tbody></table>";
}
// A graduation copies for minutes. Showing it only in the log means the panel
// looks idle while the disk is busy.
async function _rpLoadGraduations() {
    const box = document.getElementById("rp-grad");
    if (!box) return;
    let g;
    try { g = await api("/api/drain/graduations"); } catch (e) { return; }
    if (!g || !g.length) { box.innerHTML = ""; return; }
    box.innerHTML = '<div class="rp2-grad-title">' + t("Graduating") + "</div>"
        + g.map(x => {
            const pct = Math.min(100, x.pct || 0);
            return '<div class="rp2-grad-row"><div class="rp2-grad-name" title="' + esc(x.name || "") + '">'
                + esc(x.name || x.info_hash) + "</div>"
                + '<div class="rp2-grad-bar"><div class="rp2-grad-fill" style="width:' + pct.toFixed(1) + '%"></div></div>'
                + '<div class="rp2-grad-pct">' + formatBytes(x.copied || 0) + " / " + formatBytes(x.total || 0) + "</div></div>";
        }).join("");
}
// histHtml is set only for a history that is open: then it is shown in the same
// write as the card, never hidden first.
function _rpVolCard(v, i, histHtml) {
    const pct = Math.min(100, Math.max(0, v.used_pct || 0));
    const hot = pct >= (v.high_watermark || 100);
    const fill = hot
        ? ";background:linear-gradient(90deg,var(--accent-yellow),var(--accent-red))"
        : "";
    const inh = v.inherited ? " inh" : "";
    const at = formatBytes((v.total || 0) * (v.high_watermark || 0) / 100);
    const back = formatBytes((v.total || 0) * (v.low_watermark || 0) / 100);
    return '<div class="card vol-card">'
        // With a quota every figure on this card is the quota's; the disk it
        // sits on stays in the tooltip, for a shared seedbox slot where the
        // two disagree by design.
        + "<h3><span>" + esc(v.id) + '</span><span class="cap"'
        + (v.basis === "quota" ? ' title="' + esc(t("disk: {used} used of {total}", { used: formatBytes(v.disk_used || 0), total: formatBytes(v.disk_total || 0) })) + '"' : "")
        + ">" + formatBytes(v.total || 0) + (v.basis === "quota" ? " " + t("quota") : "") + "</span>"
        + '<div class="rp2-spacer"></div>'
        + '<button class="rp2-btn ghost" data-on-click="_rpToggleHist(' + i + ')">' + t("History") + "</button>"
        + '<button class="rp2-btn" data-on-click="_rpVolDrain(this,' + i + ')">' + t("Drain now") + "</button></h3>"
        + '<div class="card-body">'
        + '<div class="rp2-gauge"><div class="rp2-fill" style="width:' + pct.toFixed(1) + "%" + fill + '"></div>'
        + '<div class="rp2-mark low" style="left:' + (v.low_watermark || 0) + '%"></div>'
        + '<div class="rp2-mark" style="left:' + (v.high_watermark || 0) + '%"></div></div>'
        + '<div class="rp2-row"><div class="rp2-disk"><b>' + pct.toFixed(0) + "%</b> "
        + (v.basis === "quota" ? t("of quota used") : t("used")) + " &middot; " + formatBytes(v.free || 0) + " " + t("free")
        + ' <span style="color:var(--text-muted)">&middot; ' + (v.torrents || 0) + " " + t("torrents") + "</span></div>"
        + '<div class="rp2-spacer"></div>'
        + (hot ? '<span class="rp2-warn" style="color:var(--accent-yellow)">' + t("over its mark") + "</span>" : "")
        + "</div>"
        + '<div class="rp2-row"><div class="rp2-lbl"><label class="rp2-sw"><input type="checkbox"'
        + (v.enabled ? " checked" : "") + ' data-on-change="_rpVolSave(' + i + ',\'enabled\',this.checked)">'
        + '<span class="rp2-sl"></span></label>' + t("Auto drain")
        + '<span class="rp2-info">i<span class="rp2-tip">' + _rpTip() + "</span></span></div>"
        + '<div class="rp2-body' + inh + '" style="flex-wrap:nowrap">'
        + '<div class="rp2-f">' + t("start") + ' <input type="number" min="1" max="100" value="' + (v.high_watermark || 0)
        + '" data-on-change="_rpVolSave(' + i + ',\'high_watermark\',parseInt(this.value))">%</div>'
        + '<div class="rp2-f">' + t("down to") + ' <input type="number" min="1" max="100" value="' + (v.low_watermark || 0)
        + '" data-on-change="_rpVolSave(' + i + ',\'low_watermark\',parseInt(this.value))">%</div>'
        + '<span class="abs">' + t("that is {at}, back to {back}", { at: at, back: back }) + "</span>"
        + "</div>"
        // Same row as the thresholds, outside their `inh` block: a quota is
        // never inherited, so it must not take their dashed border.
        + '<div class="rp2-spacer"></div>'
        + '<div class="rp2-body"><div class="rp2-f">' + t("Quota")
        + '<span class="rp2-info">i<span class="rp2-tip" style="left:auto;right:0">' + esc(t("On a shared disk (a seedbox slot), the space you are allowed rather than the disk's size. The percentages and the drain then count the data of this engine's torrents against it. Empty: the whole disk.")) + "</span></span>"
        + '<input type="number" min="0" step="1" style="width:90px" placeholder="' + t("whole disk") + '" value="'
        + (v.quota ? Math.round(v.quota / 1e9) : "") + '" data-on-change="_rpVolSave(' + i + ',\'quota_gb\',parseFloat(this.value)||0)"> GB</div></div>'
        // TRIM closes the same row: it is a drain setting like the others.
        + '<div class="rp2-lbl"><label class="rp2-sw"><input type="checkbox"'
        + (v.trim_after_drain ? " checked" : "") + ' data-on-change="_rpVolSave(' + i + ',\'trim_after_drain\',this.checked)">'
        + '<span class="rp2-sl"></span></label>' + t("TRIM after drain")
        + '<span class="rp2-info">i<span class="rp2-tip" style="left:auto;right:0">' + esc(t("Tells the SSD which blocks the drain just freed. An SSD that is never trimmed treats deleted races as live data and can fall to a fraction of its write speed. Needs CAP_SYS_ADMIN; ZFS, network shares and hard disks refuse it.")) + "</span></span></div>"
        // Only once the switch is on: a refusal is news to the one turning it
        // on, and noise on every volume that never asked for a TRIM.
        + (v.trim_after_drain && v.trim_blocked ? _rpTrimBlocked(v.trim_blocked) : _rpTrimLast(v.last_trim)) + "</div>"
        + '<div class="rp2-row rp2-drain-result" id="rp-res-' + i + '" style="display:none"></div>'
        + '<div class="rp2-hist" id="rp-hist-' + i + '"' + (histHtml === undefined ? ' style="display:none"' : "") + ">" + (histHtml || "") + "</div>"
        + "</div></div>";
}
// What forbids a TRIM before any drain has tried one, from the daemon's own
// capabilities. Without it, a switch turned on in a container lacking
// SYS_ADMIN looked fine until the first drain came back refused.
function _rpTrimBlocked(code) {
    const msg = code === "no_cap"
        ? t("Not allowed: TRIM needs CAP_SYS_ADMIN. In Docker, add cap_add: [SYS_ADMIN] to the service, then recreate the container.")
        : t("TRIM is not available on this system.");
    return '<span class="rp2-warn" style="color:var(--accent-yellow)">&#9888; ' + esc(msg) + "</span>";
}
// The last trim, or why it was refused: a switch that is on and silently does
// nothing is worse than no switch.
function _rpTrimLast(x) {
    if (!x || !x.at) return "";
    if (x.error) {
        return '<span class="rp2-warn" style="color:var(--accent-red)">' + esc(x.error) + " &middot; " + relTime(x.at) + "</span>";
    }
    // Not the byte count: XFS reports the whole range it walked, so it would
    // read as "2 TB trimmed" on a disk that had 400 GB free.
    return '<span style="color:var(--text-muted)">' + esc(t("last trim: {secs} s, {ago}", { secs: x.secs ?? "?", ago: relTime(x.at) })) + "</span>";
}
// Saved against the VOLUME, and it applies on the next tick: the daemon reads
// the policy from the store every pass, so there is no restart to offer here.
async function _rpVolSave(i, key, value) {
    const v = _rpVols[i];
    if (!v) return;
    const body = { volume: v.id };
    body[key] = value;
    try {
        const r = await api("/api/drain/policy", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(body),
        });
        // A quota alone is not a threshold override: the volume keeps
        // following the defaults it inherited.
        _rpVols[i] = Object.assign({}, v, r, key === "quota_gb" || key === "trim_after_drain" ? {} : { inherited: false });
        loadRacePolicy();
    } catch (e) {
        hydraNotify(t("Save failed: {msg}", { msg: e.message }));
    }
}
async function _rpVolDrain(btn, i) {
    const v = _rpVols[i];
    if (!v) return;
    btn.disabled = true;
    const label = btn.textContent;
    btn.textContent = t("Draining…");
    let msg;
    try {
        const r = await api("/api/drain/now?volume=" + encodeURIComponent(v.id), { method: "POST" });
        msg = _rpDrainMsg(r);
    } catch (e) {
        msg = t("Failed: {msg}", { msg: e && e.message ? e.message : t("unknown error") });
    }
    btn.disabled = false;
    btn.textContent = label;
    const el = document.getElementById("rp-res-" + i);
    if (el) { el.textContent = msg; el.style.display = ""; }
    loadRacePolicy();
}
// A drain that legitimately did nothing must still say so. Reporting nothing
// is what made this button look dead back when it never ran at all.
function _rpDrainMsg(r) {
    if (!r || typeof r !== "object") return t("Nothing to do.");
    if (r.status === "no_volume") return t("That volume is gone.");
    // Kept, and why: only sent when the volume is still over its low mark.
    const kept = r.unfinished ? " " + t("({n} unfinished download(s) kept: the drain never removes them)", { n: r.unfinished }) : "";
    const stuck = r.stuck ? " " + t("({n} stuck: still owes seeding time and has nowhere to go)", { n: r.stuck }) : "";
    if (r.status === "no_drain_needed") return t("Nothing to do: below the start mark, or nothing that may leave.") + kept;
    const parts = [];
    if (r.deleted) parts.push(t("{n} deleted", { n: r.deleted }));
    if (r.graduated) parts.push(t("{n} graduated", { n: r.graduated }));
    if (!parts.length) return t("Nothing to do.");
    let s = parts.join(", ") + " &middot; " + formatBytes(r.freed_bytes || 0);
    s += stuck + kept;
    return s.replace("&middot;", "·");
}
function _rpToggleHist(i) {
    const v = _rpVols[i];
    if (!v) return;
    if (_rpHistOpen.has(v.id)) _rpHistOpen.delete(v.id); else _rpHistOpen.add(v.id);
    _rpRenderHist(i);
}
async function _rpRenderHist(i) {
    const v = _rpVols[i];
    const box = document.getElementById("rp-hist-" + i);
    if (!box || !v) return;
    if (!_rpHistOpen.has(v.id)) { box.style.display = "none"; return; }
    let h;
    try { h = await api("/api/drain/history"); } catch (e) { h = []; }
    // Shut again while the fetch was out: leave it shut.
    if (!_rpHistOpen.has(v.id)) { box.style.display = "none"; return; }
    // Re-read by id: a poll may have rebuilt the card meanwhile, and the old box is detached.
    const cur = document.getElementById("rp-hist-" + i);
    if (!cur) return;
    cur.innerHTML = _rpHistHtml((h || []).filter(d => d.volume === v.id));
    cur.style.display = "";
}

async function updateUptime() {
    try {
        const res = await fetch("/metrics");
        const text = await res.text();
        const match = text.match(/hydra_uptime_seconds (\d+)/);
        if (match) {
            document.getElementById("uptime-value").textContent = formatUptime(parseInt(match[1]));
        }
    } catch {}
}

// ─── Polling loop ───────────────────────────────────────

// Single-flighted: skips if a previous tick is still in-flight (avoids
// stacking under bad wifi / slow API). Status + hoard stats now flow through
// SSE (status_snapshot, hoard_stats_snapshot), this loop only handles the
// per-tab heavy fetches and /health.
// ─── IP filter ─────────────────────────────────────────

async function loadIpFilter() {
    let d;
    try { d = await api("/api/ipfilter"); } catch (e) { return; }
    const s = d.settings || {};
    document.getElementById("ipf-enabled").checked = !!s.enabled;
    document.getElementById("ipf-sources").value = (s.sources || []).join("\n");
    document.getElementById("ipf-refresh").value = s.refresh_hours || 24;
    const src = (d.sources || []).map(x => x.error
        ? `${x.source}: ${x.error}`
        : `${x.source}: ${fmtInt(x.ranges)} ${t("ranges")}${x.unreadable ? `, ${fmtInt(x.unreadable)} ${t("unreadable lines")}` : ""}`);
    document.getElementById("ipf-status").innerHTML =
        esc(`${fmtInt(d.ranges)} ${t("ranges filtered")} · ${t("refused in")} ${fmtInt(d.blocked_in)} · ${t("refused out")} ${fmtInt(d.blocked_out)} · ${t("disconnected")} ${fmtInt(d.dropped)}`)
        + (src.length ? "<br>" + src.map(esc).join("<br>") : "");
    document.getElementById("ipf-bans").innerHTML = (d.bans || []).map(b => `<tr>
        <td>${esc(b.ip)}</td><td class="sr-desc">${esc(b.reason || "")}</td>
        <td>${esc(new Date(b.added_at * 1000).toLocaleString())}</td>
        <td><button class="btn-cancel" data-ip="${esc(b.ip)}" data-on-click="removeBan(this.dataset.ip)">${esc(t("Remove"))}</button></td></tr>`).join("")
        || `<tr><td class="sr-desc">${esc(t("No ban."))}</td></tr>`;
}

async function saveIpFilter() {
    const out = document.getElementById("ipf-result");
    const body = {
        enabled: document.getElementById("ipf-enabled").checked,
        sources: document.getElementById("ipf-sources").value.split("\n").map(x => x.trim()).filter(Boolean),
        refresh_hours: parseInt(document.getElementById("ipf-refresh").value, 10) || 24,
    };
    out.textContent = t("Loading the lists...");
    out.className = "result-msg success";
    try {
        await api("/api/ipfilter", { method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
        out.textContent = t("Saved.");
    } catch (e) {
        out.textContent = e.message;
        out.className = "result-msg error";
    }
    loadIpFilter();
}

async function _ban(ip, reason) {
    await api("/api/ipfilter/bans", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ ip, reason }) });
}

async function addBan() {
    const out = document.getElementById("ipf-result");
    try {
        await _ban(document.getElementById("ipf-ban-ip").value.trim(), document.getElementById("ipf-ban-reason").value.trim());
        document.getElementById("ipf-ban-ip").value = "";
        document.getElementById("ipf-ban-reason").value = "";
        out.className = "result-msg";
    } catch (e) {
        out.textContent = e.message;
        out.className = "result-msg error";
    }
    loadIpFilter();
}

async function removeBan(ip) {
    await api("/api/ipfilter/bans", { method: "DELETE", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ ip }) });
    loadIpFilter();
}

// From a peer row: the raw address, never the masked one on screen.
async function banPeer(ip) {
    if (!confirm(t("Ban {ip}? It is disconnected now and refused from now on.").replace("{ip}", ip))) return;
    try { await _ban(ip, t("banned from the peer list")); } catch (e) { alert(e.message); }
}

// ─── Watched folders ───────────────────────────────────

let _watchCats = [];

function _watchRow(f, st) {
    const opts = _watchCats.map(c => `<option value="${esc(c)}" ${c === f.category ? "selected" : ""}>${esc(c)}</option>`).join("");
    let status = "";
    if (st) {
        if (st.error) status = `<span style="color:var(--danger)">${esc(st.error)}</span>`;
        // Zeros from a folder never scanned read as "nothing to do"; say it.
        else if (!st.last_scan) status = `<span class="sr-desc">${esc(t("not scanned yet"))}</span>`;
        else status = esc(`${t("seen")} ${fmtInt(st.files_seen || 0)} · ${t("added")} ${fmtInt(st.added || 0)} · ${t("refused")} ${fmtInt(st.refused || 0)}`)
            + (st.last_refusal ? `<br><span class="sr-desc">${esc(st.last_refusal)}</span>` : "");
    }
    // The engine is kept on the row: the form has no field for it, and a save
    // that left it out reset a folder's forced engine to "the category's".
    return `<tr class="watch-row" data-engine="${esc(f.engine || "")}">
        <td><input type="text" class="sr-input w-path" value="${esc(f.path || "")}" placeholder="/data/watch/books"></td>
        <td><select class="sr-input w-cat">${opts}</select></td>
        <td><input type="checkbox" class="w-paused" ${f.paused ? "checked" : ""}></td>
        <td><input type="checkbox" class="w-on" ${f.enabled !== false ? "checked" : ""}></td>
        <td>${status}</td>
        <td><button class="btn-cancel" data-on-click="this.closest('tr').remove()">${esc(t("Remove"))}</button></td>
    </tr>`;
}

async function loadWatch() {
    const body = document.getElementById("watch-rows");
    if (!body) return;
    try {
        const cats = await api("/api/categories");
        _watchCats = (cats || []).map(c => c.name);
        const d = await api("/api/watch");
        body.innerHTML = (d.folders || []).map(r => _watchRow(r.folder, r.status)).join("");
    } catch (e) {
        body.innerHTML = `<tr><td>${esc(e.message)}</td></tr>`;
    }
}

function addWatchRow() {
    document.getElementById("watch-rows").insertAdjacentHTML("beforeend", _watchRow({ enabled: true }, null));
}

async function saveWatch() {
    const out = document.getElementById("watch-result");
    const list = [...document.querySelectorAll("#watch-rows .watch-row")].map(r => ({
        path: r.querySelector(".w-path").value.trim(),
        category: r.querySelector(".w-cat").value,
        engine: r.dataset.engine || "",
        paused: r.querySelector(".w-paused").checked,
        enabled: r.querySelector(".w-on").checked,
    })).filter(f => f.path);
    try {
        await api("/api/watch", { method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify(list) });
        out.textContent = t("Saved.");
        out.className = "result-msg success";
        loadWatch();
    } catch (e) {
        out.textContent = e.message;
        out.className = "result-msg error";
    }
}

// Magnets waiting for metadata. Hidden while there are none: an empty table
// under the add form reads as something missing.
async function updateMagnets() {
    const card = document.getElementById("magnets-card");
    const body = document.getElementById("magnets-list");
    if (!card || !body) return;
    let rows = [];
    try { rows = (await api("/api/magnets")).magnets || []; } catch (e) { return; }
    card.style.display = rows.length ? "" : "none";
    const now = Date.now() / 1000;
    body.innerHTML = rows.map(m => {
        let st;
        if (m.state === "failed") st = `<span style="color:var(--danger)">${esc(t("failed"))}: ${esc(m.error)}</span>`;
        else if (m.next_try > now) st = esc(t("waiting to retry")) + ` (${Math.ceil((m.next_try - now) / 60)} min) -- ${esc(m.error)}`;
        else st = esc(t("fetching metadata..."));
        const retry = m.state === "failed"
            ? `<button class="btn-small" data-hash="${esc(m.info_hash)}" data-on-click="retryMagnet(this.dataset.hash)">${esc(t("Retry"))}</button>` : "";
        return `<tr><td title="${esc(m.info_hash)}">${esc(m.name)}</td><td>${esc(m.engine)}</td><td>${st}</td>
            <td>${retry}<button class="btn-cancel" data-hash="${esc(m.info_hash)}" data-on-click="removeMagnet(this.dataset.hash)">${esc(t("Remove"))}</button></td></tr>`;
    }).join("");
}

async function retryMagnet(hash) {
    await api(`/api/magnets/${encodeURIComponent(hash)}/retry`, { method: "POST" });
    updateMagnets();
}

async function removeMagnet(hash) {
    await api(`/api/magnets/${encodeURIComponent(hash)}`, { method: "DELETE" });
    updateMagnets();
}

let _storageVolumes = [];
let _storageExpanded = false;
function _storageRoots(paths) {
    const sorted = [...new Set(paths || [])].sort((a,b) => a.length - b.length || a.localeCompare(b));
    return sorted.filter((p,i) => !sorted.slice(0,i).some(root => p.startsWith(root.replace(/[\\/]$/, "") + (root.includes("\\") ? "\\" : "/"))));
}
function _storageBytes(n) {
    if (!Number.isFinite(n)) return "—";
    const units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    const i = n > 0 ? Math.min(5, Math.floor(Math.log(n) / Math.log(1024))) : 0;
    return new Intl.NumberFormat(document.documentElement.lang || "en", {maximumFractionDigits: 1}).format(n / 1024 ** i) + " " + t(units[i]);
}
function _orderedStorageVolumes(volumes) {
    return volumes.filter(v => !(v.roles?.length === 1 && v.roles[0] === "race"))
        .slice().sort((a,b) => Number(a.available) - Number(b.available)
            || (a.available ? a.free - b.free : 0)
            || (_storageRoots(a.paths)[0] || "").localeCompare(_storageRoots(b.paths)[0] || ""));
}
function _renderStorageVolumes(volumes) {
    _storageVolumes = volumes;
    const box = document.getElementById("hoard-volumes");
    if (!box) return;
    const ordered = _orderedStorageVolumes(volumes);
    const mobile = window.matchMedia("(max-width: 768px)").matches;
    const limit = mobile ? 1 : 3;
    box.classList.toggle("expanded", _storageExpanded);
    const shown = _storageExpanded ? ordered : ordered.slice(0, limit);
    box.innerHTML = shown.map(v => {
        const name = _incognito ? "…" : (_storageRoots(v.paths)[0] || t("Storage"));
        const pct = v.total > 0 ? Math.max(0, Math.min(100, v.used / v.total * 100)) : 0;
        return '<div class="vol' + (!v.available ? ' down' : pct >= 90 ? ' warn' : '') + '" title="' + esc(name) + '">'
            + '<div class="vol-line"><span class="vol-name">' + esc(name) + '</span><span class="vol-free">'
            + (v.available ? esc(_storageBytes(v.free)) + ' <small>' + esc(t("free")) + '</small>' : esc(t("Unavailable")))
            + '</span></div><div class="vol-bar" role="meter" aria-label="' + esc(name) + '" aria-valuemin="0" aria-valuemax="100"'
            + (v.available ? ' aria-valuenow="' + Math.round(pct) + '"' : ' aria-valuetext="' + esc(t("Unavailable")) + '"')
            + '><i style="width:' + pct + '%"></i></div></div>';
    }).join("");
    const extra = ordered.length - limit;
    if (extra > 0) box.innerHTML += '<button type="button" class="vol-more" data-on-click="toggleStorageVolumes()" aria-expanded="' + _storageExpanded
        + '" aria-label="' + esc(_storageExpanded ? t("Show fewer volumes") : t("{n} more volumes", {n:extra})) + '">' + (_storageExpanded ? '−' : '+' + extra) + '</button>';
    if (!ordered.length) box.textContent = t("No data volume");
}
function toggleStorageVolumes() {
    _storageExpanded = !_storageExpanded;
    _renderStorageVolumes(_storageVolumes);
}
window.matchMedia("(max-width: 768px)").addEventListener("change", () => _renderStorageVolumes(_storageVolumes));
async function updateStorageVolumes() {
    if (!document.getElementById("hoard-volumes")) return;
    try { _renderStorageVolumes((await api("/api/storage/volumes")).volumes || []); }
    catch (_) { document.getElementById("hoard-volumes").textContent = t("Unavailable"); }
}

// Independent lanes: a slow request on one screen no longer holds up the
// others, and nothing is fetched faster than its figures move. The live
// numbers themselves come down the stream; these are the backstops.
const _lanes = new Map();
async function _lane(key, interval, load) {
    if (document.hidden) return;
    const lane = _lanes.get(key);
    if (lane && (lane.busy || Date.now() < lane.next)) return;
    const state = { busy: true, next: 0 };
    _lanes.set(key, state);
    const started = Date.now();
    try { await load(); }
    catch (e) { console.error("refresh failed:", key, e); }
    finally {
        state.busy = false;
        // Never more than about one request in five of the time spent waiting.
        state.next = Date.now() + Math.max(interval, (Date.now() - started) * 5);
    }
}

async function poll() {
    const streamed = _liveStreamFresh();
    const activeTab = document.querySelector(".tab.active")?.dataset.tab;
    const tasks = [_lane("health", 5000, checkHealth)];
    // Race rows move over the stream; the list itself is only a backstop.
    if (activeTab === "race") tasks.push(_lane("race", streamed ? 20000 : 1000, updateRaceTorrents));
    if (activeTab === "hoard") tasks.push(_lane("hoard", 1000, updateHoardStats), _lane("storage", 30000, updateStorageVolumes));
    if (activeTab === "categories") tasks.push(_lane("categories", 5000, updateCategories));
    if (activeTab === "benchmark") tasks.push(_lane("benchmark", 10000, updateBenchmark));
    if (activeTab === "trackers") tasks.push(_lane("trackers", 5000, async () => { await updateTrackers(); loadTrackerStats(); }));
    if (activeTab === "add") tasks.push(_lane("magnets", 3000, updateMagnets));
    await Promise.allSettled(tasks);
}

// Tab change triggers immediate data fetch
document.querySelectorAll(".tab").forEach(tab => {
    tab.addEventListener("click", async () => {
        const t = tab.dataset.tab;
        if (t === "race") await updateRaceTorrents();
        if (t === "hoard") await Promise.allSettled([updateHoardStats(), _lane("storage", 30000, updateStorageVolumes)]);
        if (t === "categories") await updateCategories(true);
        if (t === "benchmark") await updateBenchmark(true);
    });
});

// ─── Startup restore polling ─────────────────────────────────
function _startNormalPolling() {
    // Records FIRST, and on its own. It used to be chained behind
    // /api/status inside updateOverview(), so it only left the browser once
    // that had resolved -- by which time poll() and the SSE stream had taken
    // the connections, and it queued behind a stream that never ends. The
    // answer is served from cache in about a millisecond; the wait was entirely
    // in the ordering. It self-throttles to one call a minute, so the call
    // updateOverview() still makes is a no-op.
    updateRecords();
    // Immediate header paint while SSE is establishing.
    updateOverview();
    // poll() already fetches what the active tab needs, categories included.
    // Calling updateCategories() unconditionally on top of it made every page
    // load pay for the category rollups even with the categories screen shut --
    // and on a large library that is the longest request there is, so landing
    // on Trackers left the tracker list and Add torrent waiting behind it on
    // the store's single connection.
    poll();
    // Front-only drops the header stat, and with it the reason to ask a
    // controller for an egress address it never announces from.
    if (document.getElementById("net-poly")) {
        updateNetPoly();
        setInterval(updateNetPoly, 30 * 1000);
    }
    if (document.getElementById("header-exit-ip")) {
        fetchPublicIp();
        setInterval(fetchPublicIp, 2 * 60 * 1000);
    }
    fetchPortForward();
    // The badge counts trackers needing attention, and its only caller used to
    // be updateTrackers() -- which runs solely while the Trackers tab is open.
    // Reloading anywhere else left the tab bare until you went and looked,
    // which is the one moment an indicator is supposed to save you. It owns its
    // own /api/announce/health call, so it does not need the tab's data; it is
    // kept off the 1s poll because nothing here moves at that rate.
    updateTabBadges();
    setInterval(updateTabBadges, 30 * 1000);
    setInterval(poll, POLL_INTERVAL);
    setInterval(fetchPortForward, 60 * 1000);
    setupHoardSSE();
}

async function _checkStartup() {
    // In store-repair mode there are no agents behind the API and /api/startup
    // is not registered at all. Retrying it forever would spin, and the overlay
    // it drives would sit on top of the explanation the user needs.
    if (STORE_REPAIR_MODE) return;
    const overlay = document.getElementById("startup-overlay");
    try {
        const r = await fetch("/api/startup", { headers: { "X-Api-Key": API_KEY } });
        // Not there at all: the daemon went from starting into rescue mode
        // (its store would not open). Reload to get what rescue mode serves.
        if (r.status === 404) { location.reload(); return; }
        if (!r.ok) throw new Error();
        const d = await r.json();

        // The phase the server reports, since 4.4 served while the
        // catalogue loads instead of after.
        const phases = {
            loading: t("Restoring state…"),
            connecting: t("Connecting to the network…"),
            opening_store: t("Opening the database…"),
            starting_workers: t("Starting…"),
        };
        if (phases[d.phase]) document.getElementById("startup-phase").textContent = phases[d.phase];
        if (d.total > 0) {
            if (!d.phase) document.getElementById("startup-phase").textContent = t("Restoring state…");
            document.getElementById("startup-restored").textContent = fmtInt(d.restored);
            document.getElementById("startup-total").textContent = fmtInt(d.total);
            const pct = Math.min(100, Math.round((d.restored / d.total) * 100));
            document.getElementById("startup-bar").style.width = pct + "%";
        }

        if (d.ready) {
            // The engine is up: ask for the rows now, so the request overlaps
            // the fade-out instead of starting once it is over.
            const activeTab = document.querySelector(".tab.active");
            if (activeTab && activeTab.dataset.tab === "hoard") {
                try { fetchHoardPage(true); } catch (_) {}
            }
            if (overlay) {
                overlay.classList.add("fade-out");
                setTimeout(() => overlay.remove(), 750);
            }
            _startNormalPolling();
            return;
        }
    } catch (_) {
        // API not ready yet, retrying
    }
    setTimeout(_checkStartup, 500);
}

_checkStartup();


// ---- Hydranos SSE live updates (2026-04-19) ----
// Push-based live stats from Typhon via /api/events. Replaces part of the
// 3-second poll for the hoard table: upload_rate / download_rate / peers /
// state are updated in-place within ~1s of the engine emitting them.
// The periodic poll keeps running at POLL_INTERVAL for everything else
// (categories, session stats, tracker errors, etc.).
const _STATUS_TO_STATE = { 0: "paused", 1: "checking_files", 2: "downloading", 3: "seeding" };
// The engine's status is coarser than a row's state: a seed-only torrent runs
// as "downloading" in the engine, and a stopped or queued one is "paused". The
// stream says the status only, so it may not overwrite what the row already
// knows. It did, and every seed-only row turned "downloading" within a second
// of a click on Actively Seeding and fell out of the list.
function _stateOf(row, status) {
    const s = _STATUS_TO_STATE[status];
    if (!s) return row.state;
    if (row.state === "seed_only" && (status === 2 || status === 3)) return row.state;
    if ((row.state === "stopped" || row.state === "queued") && status === 0) return row.state;
    return s;
}
let _sseConn = null;
let _lastStatusEventAt = 0;
function _liveStreamFresh() {
    return !!_sseConn && _sseConn.readyState === 1 && Date.now() - _lastStatusEventAt < 5000;
}
let _syncCursor = 0; // last server_ts seen; echoed as ?since= for delta reconnects
let _resyncing = false; // tab-return full re-hydration in progress
let _resyncSeen = null;
let _hydMap = null; // persistent upsert map during a hydration stream (avoids O(N^2))

// A row is identified by node AND hash. The same torrent on two nodes is two
// rows, which is the whole point of duplicating one; keyed by hash alone the
// second simply replaced the first.
function _rowKey(t) { return _agentKey(t.agent) + "|" + t.info_hash; }

// _agentKey folds every name this node answers to onto one key. Hydration rows
// carry "local-hoard" while a live torrent_added frame carries nothing: keyed
// literally, the same torrent would appear twice in the table, once per frame
// that mentioned it.
function _agentKey(name) { return _isLocalAgent(name) ? "local" : name; }

let _sseOpening = false;
function setupHoardSSE() {
    if (_sseConn || _sseOpening) return;
    // The stream is authenticated by the session cookie, so the session comes
    // first; the key is never put in the stream's address.
    _sseOpening = true;
    ensureSession(true).finally(() => { _sseOpening = false; _openHoardSSE(); });
}

function _openHoardSSE() {
    if (_sseConn) return;
    // On a reconnect where we already hold the hoard list (e.g. returning to a
    // backgrounded tab, which closed the SSE), skip server re-hydration with
    // hydrate=0: the header still refreshes via the immediate snapshot and live
    // events resume, without re-streaming ~100k rows on every tab focus.
    const _q = [];
    // The list is paged through /api/hoard/page now, so this stream carries the
    // live half only: status, per-row stats, adds and removes. Streaming the
    // library here as well was 250 MB and twenty seconds per hard refresh, to
    // let the browser work out which 500 rows to draw.
    _q.push("hydrate=0");
    if (_syncCursor && Array.isArray(_hoardAllTorrents) && _hoardAllTorrents.length > 0) _q.push("since=" + _syncCursor);
    const url = "/api/events" + (_q.length ? ("?" + _q.join("&")) : "");
    try {
        _sseConn = new EventSource(url);
    } catch (e) {
        console.warn("SSE not available:", e);
        return;
    }
    _sseConn.onmessage = (ev) => {
        if (document.hidden) return;
        let payload;
        try { payload = JSON.parse(ev.data); } catch (_) { return; }
        const type = payload.event;
        const data = payload.data || {};
        if (type === "sync") {
            // full = server re-hydrates the whole list (cursor too old / first
            // load); drop what we hold so stale rows get pruned by the restream.
            if (data.mode === "full") {
                // Resync (tab-return / cursor too old): keep current rows to
                // avoid a blank flash, upsert the fresh full stream, then prune
                // rows not seen once done. Fixes surviving rows staying stale
                // (id instead of name, no category) after a delta-only reconnect.
                _resyncing = true;
                _resyncSeen = new Set();
            }
            return;
        }
        if (type === "status_snapshot") {
            _lastStatusEventAt = Date.now();
            if (data.server_ts) _syncCursor = data.server_ts;
            try { _renderStatus(data); } catch (_) {}
            return;
        }
        // The Hoard strip follows the engine cards of the status frame, which
        // carry what each engine adds to it: this frame speaks for one engine.
        if (type === "hoard_stats_snapshot") return;
        if (type === "facets_snapshot") {
            if (data.mode === "hoard") _applyFacets(data.facets);
            return;
        }
        if (type === "library_changed") {
            if (data.mode === "race") _scheduleRaceRefetch();
            if (data.mode === "hoard") _scheduleHoardMembership(300);
            return;
        }
        // Legacy row events describe the default hoard engine. Extra local
        // engines are refreshed through their scoped page, never overwritten
        // with another engine's state merely because a hash is shared.
        if (_hoardEngine && _hoardEngine !== "hoard" && data.mode === "hoard") {
            _scheduleHoardMembership(HOARD_REFRESH_LIVE_MS);
            return;
        }
        if (type === "active_changed") {
            if (data.mode === "hoard") _applyActiveChanged(data);
            return;
        }
        if (type === "torrent_batch") {
            // Progressive hydration of the hoard list (replaces the ~76MB REST
            // fetch). Race keeps its own on-view fetch (small list), so ignore it.
            if (data.mode !== "hoard") return;
            // A partial batch carries the remote agents' rows, re-pushed every
            // few seconds because no agent event reaches this node's hub. It is
            // a subset of the list, so it upserts and nothing more: it must
            // never end a hydration or prune the rows it does not carry.
            if (data.partial) {
                const rows = Array.isArray(data.torrents) ? data.torrents : [];
                if (!rows.length) return;
                if (_hydMap) {
                    // Hydration in flight: feed its accumulator instead, or the
                    // batch we are in the middle of would overwrite these.
                    for (const t of rows) {
                        _hydMap.set(t.info_hash, t);
                        if (_resyncing) _resyncSeen.add(t.info_hash);
                    }
                    return;
                }
                const byHash = new Map(_hoardAllTorrents.map(t => [t.info_hash, t]));
                let fresh = false;
                for (const t of rows) {
                    if (!byHash.has(t.info_hash)) fresh = true;
                    byHash.set(t.info_hash, t);
                }
                _hoardAllTorrents = Array.from(byHash.values());
                if (fresh) _refreshHoardPins().then(() => { try { _renderHoardCounts(); } catch (_) {} });
                _scheduleHoardRender();
                return;
            }
            // Accumulate into a persistent map (O(1)/row) and materialize the
            // array + counts + render ONCE at done. Rebuilding map+array per
            // batch was O(N^2) => ~24s at 106k though the server streams in <1s.
            if (!_hydMap) _hydMap = new Map(_hoardAllTorrents.map(t => [_rowKey(t), t]));
            if (Array.isArray(data.torrents) && data.torrents.length) {
                for (const t of data.torrents) {
                    _hydMap.set(_rowKey(t), t);
                    if (_resyncing) _resyncSeen.add(_rowKey(t));
                }
            }
            if (data.done) {
                if (_resyncing) {
                    // Prune rows removed while we were away.
                    for (const h of Array.from(_hydMap.keys())) {
                        if (!_resyncSeen.has(h)) _hydMap.delete(h);
                    }
                    _resyncing = false; _resyncSeen = null;
                }
                _hoardAllTorrents = Array.from(_hydMap.values());
                _hydMap = null;
                _refreshHoardPins().then(() => { try { _renderHoardCounts(); } catch (_) {} });
                _scheduleHoardRender();
            }
            return;
        }
        // Race rides the same stream. Its list is small and served whole, so an
        // add or a removal asks for it again (coalesced) and figures patch in place.
        if (data.mode === "race" && (type === "torrent_added" || type === "torrent_removed")) {
            _scheduleRaceRefetch();
            return;
        }
        if (type === "stats_snapshot" && data.mode === "race" && Array.isArray(data.torrents)) {
            if (_applyRaceStats(data.torrents)) _scheduleRaceRender();
            return;
        }
        if (type === "torrent_added" && data.info_hash) {
            if (_hoardAllTorrents && !_hoardAllTorrents.some(
                    t => t.info_hash === data.info_hash && _isLocalAgent(t.agent))) {
                _hoardAllTorrents.unshift(data); // newest first; dynamic fields fill via stats_snapshot
                _refreshHoardPins().then(() => { try { _renderHoardCounts(); } catch (_) {} });
                _scheduleHoardRender();
            }
            return;
        }
        if (type === "stats_snapshot" && Array.isArray(data.torrents)) {
            if (!_hoardAllTorrents || !_hoardAllTorrents.length) return;
            // Every engine's snapshot comes down this stream, keyed by hash
            // alone. The same hash held by race and hoard got the race copy's
            // figures painted onto the hoard row: a hoard download at 64 %
            // flapped to "seeding 100 %" each time race reported (06/10/2026).
            if (data.mode !== "hoard") return;
            const byHash = new Map();
            for (let i = 0; i < _hoardAllTorrents.length; i++) {
                const row = _hoardAllTorrents[i];
                // Local-engine stats: an agent's copy of the same hash keeps its
                // own figures, which arrive with the next hydration.
                if (row.agent !== "local-hoard" && row.agent !== "local") continue;
                byHash.set(row.info_hash, row);
            }
            let touched = 0;
            let gap = Infinity;   // the soonest the page may be asked for again
            _hoardEdgeMemo = undefined;
            for (const m of data.torrents) {
                const t = byHash.get(m.info_hash);
                if (!t) {
                    // A torrent this page does not hold has just started to
                    // match what the page was asked for.
                    const j = _hoardJoins(m);
                    if (j) gap = Math.min(gap, j === 2 ? HOARD_REFRESH_LIVE_MS : 1000);
                    continue;
                }
                if (_hoardLeaves(t, m)) gap = Math.min(gap, 1000);
                // A row under a check keeps saying so: the engine's status of a
                // stopped torrent being checked is still "stopped".
                // The stream says how far a check has got (null when none
                // runs), so the row follows it without a refetch.
                if (m.checking_progress == null) {
                    t.state = _stateOf(t, m.status);
                } else {
                    t.state = "checking_files";
                }
                t.checking_progress = m.checking_progress ?? null;
                t.check_queued = !!m.check_queued;
                t.upload_rate = m.upload_rate;
                t.download_rate = m.download_rate;
                t.total_upload = m.total_uploaded;
                t.total_download = m.total_downloaded;
                t.num_peers = m.peers_connected;
                if (typeof m.progress === "number") t.progress = m.progress;
                // The ratio is left as the server computed it; the next page
                // brings the new one. Recomputing it here is how the table
                // came to disagree with the sort (02/10/2026).
                touched++;
            }
            if (touched > 0) _scheduleHoardRender();
            if (gap < Infinity) _scheduleHoardMembership(gap);
        } else if (type === "torrent_removed" && data.info_hash) {
            // Same stream, same trap: removing the race copy must not drop
            // the hoard row of the same hash.
            if (data.mode !== "hoard") return;
            if (_hoardAllTorrents) {
                _hoardAllTorrents = _hoardAllTorrents.filter(
                    t => !(t.info_hash === data.info_hash && _isLocalAgent(t.agent)));
                _scheduleHoardRender();
            }
        }
    };
    _sseConn.onerror = (_e) => {
        // EventSource auto-reconnects on a dropped connection. A refusal ends
        // it for good, and after a daemon restart the session is gone, so a
        // closed stream gets a fresh session and one more attempt. Only when
        // the sign-in worked: a key the daemon refuses must not loop.
        if (_sseConn && _sseConn.readyState === EventSource.CLOSED) {
            _sseConn = null;
            setTimeout(() => {
                ensureSession(true).then(ok => { if (ok && !document.hidden) setupHoardSSE(); });
            }, 3000);
        }
    };
}

// Who is on the page follows the numbers, so when the stream says a torrent
// crossed the line the page was filtered on, ask for the page again now rather
// than at the next poll. Coalesced, and never more than one a second: a burst
// of crossings is one request.
let _hoardEdgeMemo;   // the page's worst row, found once per stream frame
// The stream carries neither name, category, tracker nor tags, so a match
// against the state alone says nothing once any other filter is on: every
// moving off-page torrent would look like a newcomer.
function _hoardOnlyStateFilter() {
    return !document.getElementById("hoard-search")?.value
        && !_hoardCatInc.length && !_hoardCatExc.length
        && !_hoardTagInc.length && !_hoardTagExc.length
        && !_hoardTrackerInc.length && !_hoardTrackerExc.length
        && !_hoardErrInc.length && !_hoardErrExc.length;
}
// 0: no, 1: joined the state filter, 2: beat the slowest row of a rate sort.
function _hoardJoins(m) {
    const s = _hoardStateFilter;
    // Only while the page holds the whole filtered set is a match that is not
    // on it a newcomer. On a full page the stream carries matching torrents
    // all the time (every seeder whose counters move), and asking each time
    // would walk the library every second; the poll covers that case.
    if (s && _hoardAllTorrents.length < HOARD_RENDER_LIMIT && _hoardOnlyStateFilter()) {
        // The engine's status is all a frame says, and it cannot tell a seed-only
        // torrent (status 2) from a downloading one, nor a stopped row from a
        // queued one (status 0). Only what it can tell counts as a join; the
        // rest arrives with the poll.
        if (s === "seeding") return m.status === 3 && m.checking_progress == null ? 1 : 0;
        if (s === "checking_files") return m.checking_progress != null ? 1 : 0;
    }
    // Sorted on a rate: a torrent faster than the slowest row on a full page
    // belongs on it.
    if ((_hoardSortCol === "upload_rate" || _hoardSortCol === "download_rate")
            && _hoardAllTorrents.length >= HOARD_RENDER_LIMIT) {
        const key = _hoardSortCol;
        const v = m[key] || 0;
        if (_hoardEdgeMemo === undefined) {
            let edge = null;
            for (const r of _hoardAllTorrents) {
                const x = r[key] || 0;
                if (edge === null || (_hoardSortAsc ? x > edge : x < edge)) edge = x;
            }
            _hoardEdgeMemo = edge;
        }
        return (_hoardSortAsc ? v < _hoardEdgeMemo : v > _hoardEdgeMemo) ? 2 : 0;
    }
    return 0;
}
// Judged on the state the row would have after the frame, not on the raw
// status: a sending seed-only row (status 2) is still seeding, and a stopped
// or queued one (status 0) is still what it was.
function _hoardLeaves(row, m) {
    const s = _hoardStateFilter;
    if (!s || s[0] === "_") return false;
    if (m.checking_progress != null) return s !== "checking_files";
    const now = _stateOf(row, m.status);
    if (s === "seeding") return now !== "seeding" && now !== "seed_only";
    return now !== s;
}
// The engine says who serves, with a hold of a few seconds so a trickle does
// not make a torrent blink. The Actively Seeding list and its chip follow it
// directly: no request, and the chip, the count and the rows are one figure.
function _applyActiveChanged(d) {
    // The chip and the count come with facets_snapshot, summed over every
    // engine of the role and every node. This event is one engine's: it only
    // moves rows.
    if (_hoardStateFilter !== "__active__" || !_hoardOnlyStateFilter() || _hoardPageApplied === 0) return;
    const gone = new Set((d.removed || []).filter(h => h));
    const rows = new Map();
    for (const r of (d.added || [])) {
        if (r && r.info_hash && (r.state === "seeding" || r.state === "seed_only")) {
            r._pg = true;
            rows.set(r.info_hash, r);
        }
    }
    // Of the engine that said it: another engine of the role may hold the same
    // hash and still be serving it.
    const next = [];
    for (const t of _hoardAllTorrents) {
        if (t.agent === d.agent && gone.has(t.info_hash)) continue;
        if (t.agent === d.agent && rows.has(t.info_hash)) continue;   // replaced below
        next.push(t);
    }
    for (const r of rows.values()) next.push(r);
    _hoardAllTorrents = next;
    // More serving than a page holds: the page decides which rows lead.
    if (next.length > HOARD_RENDER_LIMIT) _scheduleHoardMembership(HOARD_REFRESH_LIVE_MS);
    _scheduleHoardRender();
}

// The chips, counted by the server for the whole library and pushed when a
// figure moves. State chips ignore the state filter, so they are right under
// any filter that is only a state; the other families are counted with the
// state applied, so they are taken only when no state is chosen either. With a
// search, a category or a tracker on, the numbers belong to that narrower list
// and come with the page.
const _HOARD_STATE_FACETS = ["all", "active", "tracker_error", "torrent_error", "pinned", "check_waiting", "state"];
function _applyFacets(f) {
    // The stream counts the whole fleet, so it remains valid on All.
    // A named engine gets its own facets from its scoped page.
    if (_hoardEngine) return;
    if (!f || !_hoardFacets || !_hoardOnlyStateFilter()) return;
    if (_hoardStateFilter === "") _hoardFacets = f;
    else for (const k of _HOARD_STATE_FACETS) if (k in f) _hoardFacets[k] = f[k];
    // The count beside the search box says how many the filter keeps.
    const st = _hoardStateFilter;
    const byState = f.state || {};
    const kept = st === "" ? f.all
        : st === "__active__" ? f.active
        : st === "seeding" ? (byState.seeding || 0) + (byState.seed_only || 0)
        : st === "__tracker_err__" ? f.tracker_error
        : st === "__error__" ? f.torrent_error
        : st === "__pinned__" ? f.pinned
        : st[0] !== "_" ? (byState[st] || 0) : null;
    if (kept != null) _hoardServerFiltered = kept;
    if (f.all != null) _hoardServerTotal = f.all;
    try { _renderHoardCounts(); } catch (_) {}
    _scheduleHoardRender();
}

let _hoardMembershipTimer = null;
let _hoardMembershipAt = 0;
function _scheduleHoardMembership(gap) {
    if (_hoardMembershipTimer || !_hoardTabVisible()) return;
    const wait = Math.max(150, gap - (Date.now() - _hoardMembershipAt));
    _hoardMembershipTimer = setTimeout(() => {
        _hoardMembershipTimer = null;
        if (_hoardPageBusy) { _scheduleHoardMembership(300); return; }
        _hoardMembershipAt = Date.now();
        fetchHoardPage(true);
    }, wait);
}

let _hoardRenderScheduled = false;
let _hoardRenderDirty = false;

function _hoardTabVisible() {
    const el = document.getElementById("tab-hoard");
    return !!el && el.classList.contains("active");
}

function _scheduleHoardRender() {
    // On another tab the table is off screen, yet the filter pass, the sort and
    // 500 rows of innerHTML still ran once a second on every stats_snapshot.
    // Remember that a repaint is owed and do it when the tab comes back.
    if (!_hoardTabVisible()) { _hoardRenderDirty = true; return; }
    if (_hoardRenderScheduled) return;
    _hoardRenderScheduled = true;
    requestAnimationFrame(() => {
        _hoardRenderScheduled = false;
        if (document.hidden) return;
        try { renderHoardTable(); _hoardRenderDirty = false; } catch (_) {}
    });
}

// Suspend SSE while tab is hidden, EventSource is not throttled by browser
// background policies, and rendering ~13k-torrent tables once a second under
// throttled GC was leaking GBs of allocations and eventually OOM-killing the
// renderer (blank tab on return, refresh wedged, only new tab recovers).
document.addEventListener("visibilitychange", () => {
    if (document.hidden) {
        if (_sseConn) { _sseConn.close(); _sseConn = null; }
    } else {
        _syncCursor = 0; // force full re-hydration on tab-return (a delta
                         // reconnect leaves surviving rows stale: id-not-name,
                         // missing category, frozen stats).
        setupHoardSSE();
        _hoardLastFetch = 0;
        updateOverview();
        if (typeof updateHoardStats === "function") updateHoardStats();
    }
});

window.addEventListener("pagehide", () => { if (_sseConn) { _sseConn.close(); _sseConn = null; } });


// ─── Settings (default.toml editor) ─────────────────────
let _settingsOrig = {};
function _isObj(v) { return v && typeof v === "object" && !Array.isArray(v); }

// Echappement HTML global (le `const esc` historique est local a une autre fonction).
// ─── Incognito (display-only anonymization for screenshots / demos) ─────────
// Deterministic per info_hash / string so labels are stable across refreshes.
// Only the DISPLAY is masked; state keeps real values, so filters/actions work.
let _incognito = (typeof localStorage !== "undefined" && localStorage.getItem("hydra_incognito") === "1");
const _INCO_DISTROS = [
    "ubuntu-24.04.2-desktop-amd64", "debian-12.9.0-amd64-netinst", "fedora-41-workstation-x86_64",
    "archlinux-2025.01.01-x86_64", "linuxmint-22-cinnamon-64bit", "manjaro-kde-24.0-x86_64",
    "pop-os_22.04_amd64", "openSUSE-Leap-15.6-DVD-x86_64", "kali-linux-2024.4-installer-amd64",
    "AlmaLinux-9.5-x86_64-dvd", "Rocky-9.5-x86_64-minimal", "gentoo-install-amd64-2025",
    "void-live-x86_64-2024", "elementaryos-8.0-stable", "Zorin-OS-17-Core-64bit",
];
const _INCO_CATS = ["Ubuntu", "Debian", "Fedora", "Arch", "Mint", "Manjaro", "Pop!_OS", "openSUSE", "Kali", "Rocky"];
function _incoHash(s) {
    let h = 5381; s = String(s == null ? "" : s);
    for (let i = 0; i < s.length; i++) h = ((h << 5) + h + s.charCodeAt(i)) >>> 0;
    return h;
}
function incoName(t) {
    const real = (t && (t.name || (t.info_hash ? t.info_hash.substring(0, 16) : ""))) || "";
    if (!_incognito) return real;
    const seed = (t && t.info_hash) || real;
    return _INCO_DISTROS[_incoHash(seed) % _INCO_DISTROS.length] + ".iso";
}
function incoCat(c) {
    if (!_incognito) return c || "\u2014";
    if (!c) return "\u2014";
    return _INCO_CATS[_incoHash(c) % _INCO_CATS.length];
}
function incoIP(ip) {
    if (!_incognito || !ip) return ip;
    // TEST-NET-3 (203.0.113.0/24), reserved for docs/examples, clearly fake.
    return "203.0.113." + (_incoHash(ip) % 254 + 1);
}
function incoPath(p) {
    // Save paths can leak real folders/usernames, replace with a plausible
    // but fake path, distinct per real path.
    if (!_incognito || !p) return p;
    return "/downloads/" + _INCO_CATS[_incoHash(p) % _INCO_CATS.length].toLowerCase().replace(/[^a-z0-9]/g, "");
}
function incoExitIP(ip) {
    // Own egress identity: mask with an obviously-redacted value so nobody
    // mistakes it for a real IP on a screenshot.
    if (!_incognito || !ip) return ip;
    return "\u2022\u2022\u2022.\u2022\u2022\u2022.\u2022\u2022\u2022.\u2022\u2022\u2022";
}
function incoTracker(h) {
    // A tracker hostname names the community someone belongs to. Masking the
    // torrent names and leaving "some-private-tracker.org" in the column, the
    // facets and the Trackers tab defeats the whole point of the mode.
    // Stable and distinct per host, so two trackers stay two rows.
    if (!_incognito || !h) return h;
    return "tracker-" + (_incoHash(h) % 9000 + 1000) + ".example.org";
}
function incoAnnounce(u) {
    // ⚠ An announce URL carries the PASSKEY. A screenshot of the detail panel
    // in incognito was publishing an account credential; keep only the scheme.
    if (!_incognito || !u) return u;
    const m = String(u).match(/^([a-z]+):\/\/([^\/:?#]+)/i);
    return m ? m[1] + "://" + incoTracker(m[2]) + "/announce"
             : "http://" + incoTracker(String(u)) + "/announce";
}
function incoMsg(m) {
    // Tracker errors quote the URL they failed on, passkey included, and a DNS
    // error names the tracker with no URL around it: any host name is masked,
    // to the name its row shows.
    if (!_incognito || !m) return m;
    // A tracker writes that text and nothing bounds it: whole words are taken,
    // then looked at, so the time it takes follows the length.
    return String(m).replace(/\b[a-z]+:\/\/\S+|[\p{L}\p{N}_.-]+/giu,
        x => x.includes("://") ? incoAnnounce(x) : incoHostIn(x));
}
// The host name a word holds, up to the last label that can end one ("1.5s"
// and "192.0.2.7" hold none), masked; what is around it stays.
function incoHostIn(word) {
    const labels = word.split(".");
    let first = 0;
    while (first < labels.length && !labels[first]) first++;
    let last = labels.length - 1;
    while (last > first && !/^\p{L}[\p{L}\p{N}-]/u.test(labels[last])) last--;
    if (last <= first) return word;
    return ".".repeat(first) + incoTracker(labels.slice(first, last + 1).join("."))
        + labels.slice(last + 1).map(l => "." + l).join("");
}
function toggleIncognito() {
    _incognito = !_incognito;
    try { localStorage.setItem("hydra_incognito", _incognito ? "1" : "0"); } catch (e) {}
    location.reload();
}
window.addEventListener("load", function () {
    const b = document.getElementById("incognito-toggle");
    if (b) {
        b.classList.toggle("active", _incognito);
        b.style.color = _incognito ? "var(--accent-purple)" : "#ffffff";
        b.title = (_incognito ? t("Incognito ON") + ". " : "") + t("Anonymize names, categories & IPs for screenshots");
    }
});

function esc(s) {
    return String(s).replace(/[&<>"']/g, ch => ({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;","'":"&#39;"}[ch]));
}
// Regroupement des sections toml par domaine (ordre = ordre d'affichage).
// `tops` = sections toml de 1er niveau ; les sous-tables (race.foo...) heritent du top.
// Keys the Network tab owns. Shown there, hidden from the flat lists, because
// the Network tab writes them as a set: editing one of them on its own can
// produce a combination the tab would have refused.
const NET_OWNED_KEYS = new Set([
    "listen_port", "listen_interfaces", "bind_interface", "enable_ipv6",
    "listen_port_proxy_v2", "listen_addr_proxy_v2", "proxy_v2_trusted_sources",
    "socks5_outbound_host", "socks5_outbound_port", "socks5_outbound_user",
    "socks5_outbound_pass", "announce_proxy", "announce_ip",
    // [daemon] / [proxy]: the daemon's own way out and the kill switch,
    // saved by the Network tab's "Daemon traffic" card.
    "kill_switch", "socks5_host", "socks5_port", "socks5_user", "socks5_pass",
    "egress", "allow_direct",
    // The gluetun port forward, a card of the same tab.
    "gluetun_port_forward", "gluetun_url", "gluetun_api_key",
]);
// Where those keys live: the engines' own sections, and [daemon] / [proxy]
// for the daemon's traffic. Elsewhere a key of the same name is not the tab's.
const _NET_OWNED_SECTIONS = new Set(["race", "hoard", "daemon", "proxy"]);
// Keys with their own control elsewhere in the tab ("section::key"): the
// Pre-allocate disk space switch of the Duplicate data card. Hidden from the
// flat lists so there is one control for the key, not two that can disagree.
const _CARD_OWNED_KEYS = new Set(["daemon::preallocate"]);

// Keys and sections nothing reads ("section::key", or a whole "section" and its
// sub-tables). A file carried over from 3.x still holds them, and listed here
// with an editable field they looked like live settings. The daemon names each
// one in its startup log with the reason and the replacement; the table it
// reads is DEAD_KEYS in typhon-engine/src/hydra/deadkeys.rs, whose tests check
// that every entry there is hidden here.
const _DEAD_SETTINGS = new Set([
    "daemon::agent_token",
    "race::listen_interfaces", "hoard::listen_interfaces",
    "race::file_pool_size", "hoard::file_pool_size",
    "race.custom_choking", "hoard.custom_choking",
    "race.disk_slots", "hoard.disk_slots",
    "bench", "metrics", "peer_intel", "arr_cleanup", "notify",
    "race_drain::min_age_minutes",
]);
function _isDeadSetting(path, k) {
    if (_DEAD_SETTINGS.has(path + "::" + k)) return true;
    for (let p = path; p; p = p.includes(".") ? p.slice(0, p.lastIndexOf(".")) : "") {
        if (_DEAD_SETTINGS.has(p)) return true;
    }
    return false;
}

const SETTINGS_DOMAINS = [
    { id: "daemon",   label: "General",              icon: "\u2699\uFE0F", tops: ["daemon"] },
    { id: "race",     label: "Session Race", icon: "\u{1F3C1}",     tops: ["race", "race_drain"] },
    { id: "hoard",    label: "Session Hoard",          icon: "\u{1F4E6}",     tops: ["hoard"] },
    { id: "trackers", label: "Trackers & Network",             icon: "\u{1F310}",     tops: ["announce_passkeys", "announce_ip_modes"] },
    { id: "maint",    label: "Maintenance",                   icon: "\u{1F9F9}",     tops: ["vpn_speedtest"] },
];
const _SETTINGS_DESC = {
    // [daemon]
    api_host: "IP the HTTP API/WebUI binds to (0.0.0.0 = all interfaces).",
    api_port: "TCP port for the HTTP API and WebUI.",
    api_key: "Secret required in the X-API-Key header to call the API.",
    data_dir: "Root directory for daemon state (categories, DBs, configs).",
    recheck_torrents: "Rechecks (and proofs of data shared with another torrent) reading at once, across every disk. 0 = no cap: each disk is already read by recheck_per_disk checks at a time, and every disk can be checked at once. 0 to 64, default 0. Applied live: a lower count takes effect as running checks end.",
    recheck_per_disk: "Rechecks reading ONE disk at once. 0 = by the kind of disk: 1 on a hard drive (two make it seek between them for every read: measured 64 MiB/s with one, 32.7 with four), 4 on an SSD (measured on NVMe: 4 checks of 8 pieces read the most). Only Linux tells them apart: on Windows and macOS every disk counts as a hard drive, so set it by hand for an SSD there. A USB adapter can also report an SSD as a hard drive. The log says once per disk what it was taken for. 0 to 64, default 0. Applied live.",
    read_cache_mb: "Memory for the data read to serve peers, in MiB, one budget for every engine. A peer asks for 16 KiB at a time: the 128 KiB around it is read once and kept a minute for the next requests. 0 = no cache, every request read from disk. 0 to 65536, default 256. Applied live: a smaller value frees memory at once.",
    recheck_pieces: "Pieces one recheck reads at once. 0 = by the kind of disk: 4 on a hard drive, 8 on an SSD (Linux only, as above). 0 to 64, default 0. Applied live, from the next check on.",
    verify_on_upload: "Check a piece against its hash before sending it, when it was not checked since the torrent was added or its file changed since. Each piece is read whole once. One that does not match is not sent, and the torrent goes in error until a recheck. Default on. Applied live.",
    create_torrent_folder: "Create a per-torrent subfolder for single-file torrents (like qBittorrent's subfolder option). Off = single files saved directly in the category folder; multi-file torrents always keep their own folder. Applies to newly added torrents only.",
    // session (race/hoard)
    listen_port: "TCP/UDP port this session listens on for incoming peers.",
    enable_ipv6: "Also listen for peers over IPv6, and accept the IPv6 peers trackers and PEX offer. Off = IPv4 only. Only enable it if this host has working IPv6, otherwise you announce an address nobody can reach.",
    enable_dht: "Find peers through the global DHT (BEP 5) on top of the trackers. Private torrents are never announced to it either way. Off, this engine bootstraps no DHT node at all and reaches nothing but its trackers.",
    enable_udp_trackers: "Announce to udp:// trackers (BEP 15) as well as http(s):// ones. Most public torrents list only UDP trackers. Off, they are left alone -- not contacted, and not reported as failing. Takes effect at the next start of the engine.",
    enable_pex: "Trade peer lists with the peers already connected (BEP 11). Off, the engine stops advertising ut_pex and ignores any PEX message it still receives, so no address is learned from or given to the swarm.",
    enable_lsd: "Local Service Discovery (BEP 14): announce the torrents this engine is downloading, or has peers for, to the LAN by multicast, and connect to the LAN peers announcing the same ones. At most one small datagram a second. Never for private torrents, and off behind a SOCKS5 proxy. On by default for race, off for hoard. Takes effect at the next start of the engine.",
    listen_port_proxy_v2: "Extra listener expecting HAProxy PROXY-protocol v2 (real peer IP). 0 = off.",
    listen_addr_proxy_v2: "Explicit bind address for the PROXY-v2 listener. Empty = [::] wildcard.",
    proxy_v2_trusted_sources: "Source IPs allowed to send PROXY-v2 headers.",
    socks5_outbound_host: "SOCKS5 proxy every outbound peer connection of this session goes through. A dial the proxy refuses is dropped, never retried directly.",
    socks5_outbound_port: "SOCKS5 proxy port for outbound peer connections.",
    socks5_outbound_user: "SOCKS5 username (if authenticated).",
    socks5_outbound_pass: "SOCKS5 password (if authenticated).",
    announce_proxy: "Proxy for this session's tracker announces and webseed downloads (socks5h://user:pass@host:port). Empty = the SOCKS5 peer proxy, when there is one. UDP trackers are not announced while a proxy is in use.",
    announce_ip: "Address advertised in the BEP-7 ip= announce parameter (and the BEP-15 ip field, IPv4 only). Empty = omit it and let the tracker observe the source address (correct for almost every setup).",
    max_connections: "Global cap on simultaneous peer connections for this session.",
    max_uploads_per_torrent: "Unchoke slots per seeding torrent, used only while choking is on (-1 = unlimited, 0 = 4). Applied live.",
    max_uploads: "Cap on unchoked peers across ALL this engine's seeding torrents, on top of max_uploads_per_torrent; the best-ranked peers keep the slots. Active only with the choker (choking = true); with choking off it has no effect (-1 = no cap, 0 = 4). Applied live.",
    announce_sort: "Order in which torrents that have not announced yet join the schedule: default spreads them as before; size announces larger torrents first; ratio announces higher share ratios first. Torrents already announcing keep their deadlines. Applied live.",
    choking: "Run the choker: only max_uploads_per_torrent peers per seeding torrent are served, re-ranked every 10 s. Off by default, and best left off: on a large library it churns the peers and can cut total upload by an order of magnitude. Turn it on only when the uplink itself is the bottleneck. Applied live.",
    peer_timeout: "Seconds a peer may send nothing useful (keep-alives do not count) before it is dropped. 0 = 300; under 120 is raised to 120. Applied live.",
    inactivity_timeout: "Seconds before an idle peer is considered inactive.",
    active_seeds: "Max torrents seeding at once, read only while queueing is on (-1 = unlimited). Applied live.",
    active_limit: "Max torrents running at once, downloads and seeds together, read only while queueing is on (-1 = unlimited). Applied live.",
    active_downloads: "Max torrents actively downloading at once (0 or -1 = unlimited). Applied live.",
    queueing: "qBittorrent's queue: enforce active_seeds and active_limit. Seeds past the ceiling are stopped, oldest kept first, and started again when a slot frees. Off by default. Applied live.",
    dont_count_slow_torrents: "qBittorrent's \"do not count slow torrents in these limits\": a torrent under the threshold below for the inactivity timer keeps running but frees its slot in active_downloads, active_seeds and active_limit. Keeps a small download ceiling while releases stuck at 99% wait for a seed. Off by default. Applied live.",
    slow_torrent_dl_rate_threshold: "A download under this speed, in KiB/s, is slow (2 = qBittorrent's default; 0 = never slow). Applied live.",
    slow_torrent_ul_rate_threshold: "A seed uploading under this speed, in KiB/s, is slow (2 = qBittorrent's default; 0 = never slow). Applied live.",
    slow_torrent_inactive_timer: "Seconds a torrent must stay under its threshold before it stops counting (60 = qBittorrent's default). Applied live.",
    max_ratio: "Share limit: a seed whose ratio reaches this is stopped or removed (share_limit_action). -1 = off. Never before the tracker's minimum seeding time: a tracker without one declared is left alone. Applied live.",
    max_seeding_time: "Share limit: minutes of seeding after which a seed is stopped or removed. -1 = off. Applied live.",
    max_inactive_seeding_time: "Share limit: minutes a seed may upload nothing before it is stopped or removed. Counted from the daemon's start. -1 = off. Applied live.",
    share_limit_action: "What happens to a seed that reaches a share limit: stop, remove (the files stay) or remove_with_files. Applied live.",
    upload_rate_limit: "Upload speed cap for this engine, in bytes/s (0 = unlimited; 1048576 = 1 MiB/s). Applied live, no restart.",
    download_rate_limit: "Download speed cap for this engine, in bytes/s (0 = unlimited). Applied live, no restart.",
    announce_rate_limit: "Cap on outbound tracker announces for this session, in announces per second. 0 = unlimited. Use it when a VPN or a firewall drops the burst a large library sends at once: the same announces then go out spread over time. Fractional values allowed (0.5 = one announce every 2 seconds).",
    // [vpn_speedtest]
    iperf3_server: "iperf3 server used to measure peer-facing bandwidth.",
    iperf3_port: "Port of the iperf3 server (5201 when not set).",
    interval_secs: "Run the speed test on its own every this many seconds. 0 = never (Run now only). A run saturates the link for its duration.",
    duration_secs: "How long one run measures, in seconds (10 when not set, 1 to 60).",
    // [proxy]
    socks5_host: "SOCKS5 proxy for the daemon's own requests (tracker lists, update checks, public IP). Set from the Network tab.",
    socks5_port: "SOCKS5 port.",
    socks5_user: "SOCKS5 username (if authenticated).",
    socks5_pass: "SOCKS5 password (if authenticated).",
    // [race_drain]
    check_interval_seconds: "How often disk usage is checked (seconds).",
    high_watermark_pct: "Disk-usage % that triggers purging old race data.",
    low_watermark_pct: "Purge stops once disk usage drops to this %.",
    // generique
    enabled: "Enable this feature.",
};
const _SETTINGS_COMMON = new Set([
    // WebUI / general (mirrors qBittorrent's everyday Options)
    "daemon::api_host", "daemon::api_port", "daemon::api_key", "daemon::create_torrent_folder",
    "daemon::recheck_torrents", "daemon::recheck_per_disk", "daemon::recheck_pieces", "daemon::verify_on_upload",
    "auth::username", "auth::password_hash",
    // Connection + Speed + Queueing, per engine (race & hoard)
    "race::listen_port", "race::bind_interface", "race::enable_ipv6", "race::max_connections", "race::max_uploads_per_torrent", "race::max_uploads",
    "race::announce_sort", "race::upload_rate_limit", "race::download_rate_limit", "race::choking",
    "race::active_downloads", "race::active_seeds", "race::active_limit", "race::queueing",
    "race::dont_count_slow_torrents", "race::slow_torrent_dl_rate_threshold", "race::slow_torrent_ul_rate_threshold", "race::slow_torrent_inactive_timer",
    "race::max_ratio", "race::max_seeding_time", "race::max_inactive_seeding_time", "race::share_limit_action",
    "hoard::listen_port", "hoard::bind_interface", "hoard::enable_ipv6", "hoard::max_connections", "hoard::max_uploads_per_torrent", "hoard::max_uploads",
    "hoard::announce_sort", "hoard::upload_rate_limit", "hoard::download_rate_limit", "hoard::choking",
    "hoard::active_downloads", "hoard::active_seeds", "hoard::active_limit", "hoard::queueing",
    "hoard::dont_count_slow_torrents", "hoard::slow_torrent_dl_rate_threshold", "hoard::slow_torrent_ul_rate_threshold", "hoard::slow_torrent_inactive_timer",
    "hoard::max_ratio", "hoard::max_seeding_time", "hoard::max_inactive_seeding_time", "hoard::share_limit_action",
    // Peer sources: not advanced tuning. Someone on a private tracker has to
    // be able to find these without hunting through the advanced list.
    "race::enable_dht", "race::enable_pex", "hoard::enable_dht", "hoard::enable_pex",
    "race::enable_lsd", "hoard::enable_lsd",
    "race::enable_udp_trackers", "hoard::enable_udp_trackers",
    // Common toggles
    "vpn_speedtest::enabled", "race_drain::enabled",
]);
const _SETTINGS_FALLBACK = { id: "other", label: "Other", icon: "\u{1F4C1}", tops: [] };

function _domainForTop(top) {
    for (const d of SETTINGS_DOMAINS) if (d.tops.includes(top)) return d;
    return _SETTINGS_FALLBACK;
}

// Aplatit un objet de config en liste {path, scalars:[[k,v]...]} (une entree par table).
function _collectSections(obj, path, out) {
    const scalars = [], subs = [];
    for (const [k, v] of Object.entries(obj)) {
        if (_isObj(v)) subs.push([k, v]); else scalars.push([k, v]);
    }
    if (scalars.length) out.push({ path, scalars });
    for (const [k, v] of subs) _collectSections(v, path ? path + "." + k : k, out);
}

const _SETTINGS_DEFAULT = {
    "daemon::api_host": "0.0.0.0", "daemon::api_port": 8199,
    "daemon::data_dir": "/config",
    "daemon::create_torrent_folder": false,
    "daemon::recheck_torrents": 0, "daemon::recheck_per_disk": 0, "daemon::recheck_pieces": 0,
    "daemon::read_cache_mb": 256, "daemon::verify_on_upload": true,
    "race::enable_dht": true, "race::enable_pex": true,
    "hoard::enable_dht": true, "hoard::enable_pex": true,
    "race::enable_lsd": true, "hoard::enable_lsd": false,
    "race::enable_udp_trackers": true, "hoard::enable_udp_trackers": true,
    "race::listen_port": 16171, "race::max_connections": 4000,
    "race::max_uploads_per_torrent": 100, "race::max_uploads": -1,
    "race::peer_timeout": 300,
    "race::inactivity_timeout": 20,
    // -1 and not 3.x's 50 / 100: shown as a default, they read as a value to
    // copy, and under `queueing` they would stop all but 50 seeds.
    "race::active_seeds": -1, "race::active_limit": -1, "race::active_downloads": 0,
    // What a fresh install's default.toml holds.
    "hoard::listen_port": 16172, "hoard::max_connections": 12000,
    "hoard::max_uploads_per_torrent": -1, "hoard::max_uploads": -1,
    "hoard::peer_timeout": 300,
    "hoard::inactivity_timeout": 20,
    "hoard::active_seeds": -1, "hoard::active_limit": -1, "hoard::active_downloads": 10,
    "race::queueing": false, "hoard::queueing": false,
    "race::dont_count_slow_torrents": false, "race::slow_torrent_dl_rate_threshold": 2, "race::slow_torrent_ul_rate_threshold": 2, "race::slow_torrent_inactive_timer": 60,
    "hoard::dont_count_slow_torrents": false, "hoard::slow_torrent_dl_rate_threshold": 2, "hoard::slow_torrent_ul_rate_threshold": 2, "hoard::slow_torrent_inactive_timer": 60,
    "race::max_ratio": -1, "race::max_seeding_time": -1, "race::max_inactive_seeding_time": -1, "race::share_limit_action": "stop",
    "hoard::max_ratio": -1, "hoard::max_seeding_time": -1, "hoard::max_inactive_seeding_time": -1, "hoard::share_limit_action": "stop",
    "race::upload_rate_limit": 0, "race::download_rate_limit": 0, "race::choking": false,
    "hoard::upload_rate_limit": 0, "hoard::download_rate_limit": 0, "hoard::choking": false,
    "race::announce_sort": "default", "hoard::announce_sort": "default",
    "race_drain::enabled": true, "race_drain::check_interval_seconds": 60,
    "race_drain::high_watermark_pct": 95, "race_drain::low_watermark_pct": 85,
    "vpn_speedtest::interval_secs": 0, "vpn_speedtest::duration_secs": 10, "vpn_speedtest::iperf3_port": 5201,
};
const _SETTINGS_ENUM = { announce_sort: ["default", "size", "ratio"], share_limit_action: ["stop", "remove", "remove_with_files"] };

// Engine keys the daemon applies live and creates when the file lacks them
// (LIVE_SESSION_KEYS in api.rs). The editor lists what the file holds, so a
// file from before 4.4 -- which has none of the speed caps or the choker --
// would offer no way to set them: they are shown at their default instead.
const _LIVE_ENGINE_KEY_DEFAULTS = {
    upload_rate_limit: 0, download_rate_limit: 0, choking: false,
    // What the engine runs when the file says nothing: 0 = 4 unchoke slots,
    // 0 = a 300 s peer timeout, 0 = no download ceiling.
    max_uploads_per_torrent: 0, max_uploads: -1, peer_timeout: 0, active_downloads: 0,
    // The queue and the share limits, off.
    queueing: false, active_seeds: -1, active_limit: -1,
    dont_count_slow_torrents: false, slow_torrent_dl_rate_threshold: 2, slow_torrent_ul_rate_threshold: 2, slow_torrent_inactive_timer: 60,
    max_ratio: -1, max_seeding_time: -1, max_inactive_seeding_time: -1, share_limit_action: "stop",
    announce_sort: "default",
};
// [daemon] keys applied live and created when absent (LIVE_DAEMON_KEYS in
// api.rs): commented out in the template, so shown at their default.
const _LIVE_DAEMON_KEY_DEFAULTS = { recheck_torrents: 0, recheck_per_disk: 0, recheck_pieces: 0, read_cache_mb: 256, verify_on_upload: true };
function _withLiveEngineKeys(cfg) {
    if (_isObj(cfg.daemon)) {
        for (const [k, d] of Object.entries(_LIVE_DAEMON_KEY_DEFAULTS)) {
            if (!(k in cfg.daemon)) cfg.daemon[k] = d;
        }
    }
    for (const sec of ["race", "hoard"]) {
        if (!_isObj(cfg[sec])) continue;
        for (const [k, d] of Object.entries(_LIVE_ENGINE_KEY_DEFAULTS)) {
            if (!(k in cfg[sec])) cfg[sec][k] = d;
        }
        // LSD's switch, at the value the daemon runs with when the file says
        // nothing (Session::lsd_on): on for race, off for hoard.
        if (!("enable_lsd" in cfg[sec])) cfg[sec].enable_lsd = sec === "race";
    }
    return cfg;
}

function genApiKey(id) {
    const el = document.getElementById(id);
    if (!el) return;
    const b = new Uint8Array(24);
    crypto.getRandomValues(b);
    el.value = Array.from(b, x => x.toString(16).padStart(2, "0")).join("");
}
// Copy the actual credential, including on HTTP LANs where Clipboard API is absent.
// A temporary field avoids selecting the masked settings input.
async function copyCredentialText(text) {
    if (!text || text === "********") throw new Error("missing credential");
    if (window.isSecureContext && navigator.clipboard) {
        let timer;
        try {
            await Promise.race([
                navigator.clipboard.writeText(text),
                new Promise((_, reject) => { timer = setTimeout(() => reject(new Error("clipboard timeout")), 1500); }),
            ]);
            return;
        } catch (_) {} finally { clearTimeout(timer); }
    }
    const input = document.createElement("textarea");
    input.value = text;
    input.style.position = "fixed";
    input.style.opacity = "0";
    document.body.appendChild(input);
    try {
        input.select();
        if (!document.execCommand("copy")) throw new Error("clipboard unavailable");
    } finally { input.remove(); }
}

async function copyField(id, btn) {
    const el = document.getElementById(id);
    if (!el) return;
    const text = el.value === "********" && id === "set__daemon__api_key" ? API_KEY : el.value;
    try {
        await copyCredentialText(text);
        if (btn) {
            const label = btn.textContent;
            btn.textContent = t("Copied");
            setTimeout(() => { btn.textContent = label; }, 1200);
        }
    } catch (_) { hydraNotify(t("Could not copy the API key.")); }
}

function hideAccountApiKey() {
    const input = document.getElementById("account-api-key");
    const show = document.getElementById("account-api-key-show");
    if (!input || !show) return;
    input.type = "password";
    input.value = "********";
    show.textContent = t("Show API key");
    show.setAttribute("aria-pressed", "false");
    show.disabled = !API_KEY;
    document.getElementById("account-api-key-copy").disabled = !API_KEY;
    document.getElementById("account-api-key-result").textContent = API_KEY ? "" : t("Sign in with the API key to copy it.");
}
function toggleAccountApiKey() {
    const input = document.getElementById("account-api-key");
    if (!input || !API_KEY) return;
    if (input.type === "text") { hideAccountApiKey(); return; }
    input.value = API_KEY;
    input.type = "text";
    const show = document.getElementById("account-api-key-show");
    show.textContent = t("Hide API key");
    show.setAttribute("aria-pressed", "true");
}
async function copyAccountApiKey() {
    const out = document.getElementById("account-api-key-result");
    out.textContent = t("Copying API key...");
    try {
        await copyCredentialText(API_KEY);
        out.textContent = t("API key copied.");
    } catch (_) { out.textContent = t("Could not copy the API key."); }
}
document.addEventListener("visibilitychange", () => {
    if (document.hidden) hideAccountApiKey();
});

let _detectedIfaces = [];

function _settingField(id, v, k) {
    // The id holds the key, and a key can be a tracker's host: escaped as text is.
    if (Array.isArray(v)) {
        // Non-scalaire : lecture seule. Un champ texte editable reecrirait le
        // tableau en string et casserait le type au boot (cf B1 part 3).
        return `<code class="sr-readonly" title="Array \u2014 edit in default.toml">${esc(JSON.stringify(v))}</code>`;
    }
    if (k === "bind_interface") {
        const cur = String(v || "");
        const names = (_detectedIfaces || []).map((i) => i.name);
        if (cur && !names.includes(cur)) names.unshift(cur);
        const optNone = `<option value=""${cur === "" ? " selected" : ""}>\u2014 none (all interfaces) \u2014</option>`;
        const o = [optNone].concat(names.map((n) => {
            const nic = (_detectedIfaces || []).find((i) => i.name === n);
            const lbl = nic ? `${n} \u2014 ${nic.ip}` : n;
            return `<option value="${esc(n)}"${n === cur ? " selected" : ""}>${esc(lbl)}</option>`;
        })).join("");
        return `<select id="${esc(id)}" class="sr-input">${o}</select>`;
    }
    const opts = _SETTINGS_ENUM[k];
    if (opts) {
        const cur = String(v);
        const vals = opts.includes(cur) ? opts : [cur, ...opts];
        const o = vals.map(x => `<option value="${esc(x)}"${x === cur ? " selected" : ""}>${esc(x)}</option>`).join("");
        return `<select id="${esc(id)}" class="sr-input">${o}</select>`;
    }
    if (k === "api_key") {
        return `<div class="sr-keygen">` +
            `<input type="text" id="${esc(id)}" value="${esc(String(v))}" class="sr-input">` +
            `<button type="button" class="btn-small" data-field="${esc(id)}" data-on-click="genApiKey(this.dataset.field)" title="${t("Generate random key")}">\u21bb</button>` +
            `<button type="button" class="btn-small" data-field="${esc(id)}" data-on-click="copyField(this.dataset.field, this)" title="${t("Copy")}">\u29c9</button>` +
            `</div>`;
    }
    if (typeof v === "boolean") {
        return `<label class="toggle"><input type="checkbox" id="${esc(id)}" ${v ? "checked" : ""}><span class="toggle-track"></span></label>`;
    }
    if (typeof v === "number") {
        return `<input type="number" id="${esc(id)}" value="${v}" step="any" class="sr-input sr-input-num">`;
    }
    return `<input type="text" id="${esc(id)}" value="${esc(String(v))}" class="sr-input">`;
}

async function changePassword() {
    const el = document.getElementById("newpass-input");
    const res = document.getElementById("newpass-result");
    const pw = el.value;
    if (pw.length < 8) {
        res.className = "result-msg error";
        res.textContent = t("Password too short (min 8).");
        return;
    }
    try {
        await api("/api/auth/password", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ password: pw }),
        });
        res.className = "result-msg success";
        res.textContent = t("Password changed.");
        el.value = "";
    } catch (e) {
        res.className = "result-msg error";
        res.textContent = t("Error: {msg}", { msg: e.message });
    }
}

function _configEngineNetworkMarkup(engines, measured, cfg, interfaces = [], supported = true, killSwitchArmed = false) {
    return engines.map((e, i) => {
        const probe = measured.find(p => p.engine === e.id) || {};
        const extra = (cfg.engine || []).find(x => x.name === e.id);
        const session = extra ? extra.session || {} : cfg[e.id] || {};
        if (e.network === "i2p") {
            return `<div class="settings-row"><div class="sr-label"><strong>${esc(e.id)} · ${esc(e.role)}</strong>
                <div class="sr-desc">${esc(t("I2P only (SAM, experimental)"))}: ${esc(e.i2p_sam || "")}</div>
                <div class="sr-desc">${esc(t("I2P session connected"))}: ${esc(e.i2p_connected ? t("yes") : t("no"))}</div>
                <div class="sr-desc">${esc(t("I2P trackers and peers only; no Internet IP probe or direct fallback."))}</div></div></div>`;
        }
        const configured = session.bind_interface || "";
        const names = [...new Set([configured, ...interfaces.map(n => n.name)].filter(Boolean))];
        const options = ["", ...names].map(n => `<option value="${esc(n)}"${n === configured ? " selected" : ""}>${esc(n || t("Default interface"))}</option>`).join("");
        const policy = killSwitchArmed && session.allow_direct !== true ? t("Direct fallback forbidden (configuration)") : "";
        const pending = configured !== (e.bind_interface || "");
        const status = probe.state === "ok" && probe.exit_ip ? "" : `<span class="sr-desc">${esc(_netStateWord(probe.state || "unknown"))}</span>`;
        return `<div class="settings-row" style="flex-wrap:wrap;gap:12px">
            <div class="sr-label"><strong>${esc(e.id)} · ${esc(e.role)}</strong>
                <div class="sr-desc">${esc(t("Active interface"))}: ${esc(_ifaceName(e.bind_interface) || t("Default interface"))}</div>
                <div class="sr-desc">${esc(policy)}</div></div>
            <div class="sr-field" style="display:flex;flex-wrap:wrap;gap:12px;align-items:center">
                <select id="config-net-${i}" style="width:auto;min-width:180px;max-width:100%;flex:0 1 240px" aria-label="${esc(t("Network interface"))} ${esc(e.id)}"${supported ? "" : " disabled"}>${options}</select>
                <button class="btn-small" data-engine="${esc(e.id)}" data-index="${i}" data-on-click="saveConfigEngineNetwork(this.dataset.engine, this.dataset.index)"${supported ? "" : " disabled"}>${t("Save")}</button>
                <span>${esc(t("Exit IP"))}: ${esc(probe.exit_ip ? incoExitIP(probe.exit_ip) : "—")}</span>${status}
            </div>
            <div id="config-net-result-${i}" role="status" class="sr-desc" style="flex-basis:100%">${e.bind_interface === _NO_WAY_OUT ? esc(t("A key of this engine's block in the config file cannot be read. Correct it, then restart.")) : pending ? esc(t("Saved interface differs from the active one. Restart to apply.")) : ""}</div>
        </div>`;
    }).join("");
}
async function saveConfigEngineNetwork(engine, index) {
    const result = document.getElementById(`config-net-result-${index}`);
    const iface = document.getElementById(`config-net-${index}`).value;
    try {
        const r = await api(`/api/engines/${encodeURIComponent(engine)}/network`, {
            method: "POST", headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ bind_interface: iface })
        });
        result.textContent = t(r.restart_required ? "Saved. Restart required; the active route is unchanged until then." : "Saved.");
        if (r.restart_required) _setRestartBanner(t("Saved. The engines need a restart to apply the new network settings.") +
            ` <button class="btn-small" data-on-click="restartDaemon()">${t("Apply &amp; restart")}</button>`);
    } catch (e) { result.textContent = t("Error: {msg}", { msg: e.message }); }
}
async function loadConfigEngineNetwork(refresh = false) {
    const box = document.getElementById("config-engine-network");
    if (!box) return;
    box.textContent = t("Loading…");
    try {
        const [engines, measured, cfg, interfaces, mode] = await Promise.all([
            api("/api/engines"), api("/api/network/engines" + (refresh ? "?refresh=1" : "")), api("/api/settings"),
            api("/api/network/interfaces"), api("/api/network/mode")
        ]);
        box.innerHTML = _configEngineNetworkMarkup(engines, measured.engines || [], cfg, interfaces.interfaces || [], !(mode.bind_interface && mode.bind_interface.supported === false), !!(mode.kill_switch && mode.kill_switch.armed));
    } catch (_) { box.textContent = t("Network status unavailable. Retry."); }
}
function openEngineCreation() {
    const open = async () => {
        _activateTabNow("nodes");
        await showEngineForm();
        document.getElementById("engine-form").scrollIntoView({ block: "center", behavior: "smooth" });
        document.getElementById("en-id").focus();
    };
    const dirty = _settingsDirtyCount();
    if (dirty > 0) _confirmLeaveSettings(dirty, open);
    else open();
}

async function updateSettings() {
    hideAccountApiKey();
    const editor = document.getElementById("settings-editor");
    if (!editor) return;
    // The duplicate-data card lives in this tab, so it refreshes with it
    // rather than on a timer: the counts only move when torrents are added.
    loadDedup();
    loadPreallocate();
    loadConfigEngineNetwork();
    try {
        const cfg = _withLiveEngineKeys(await api("/api/settings"));
        _settingsOrig = {};
        try { _detectedIfaces = (await api("/api/network/interfaces")).interfaces || []; } catch (e) { _detectedIfaces = []; }

        // Bucketise les sections par domaine.
        const buckets = {};
        for (const [sec, v] of Object.entries(cfg)) {
            if (!_isObj(v)) continue;
            const dom = _domainForTop(sec);
            const out = [];
            _collectSections(v, sec, out);
            (buckets[dom.id] = buckets[dom.id] || []).push(...out);
        }

        const order = SETTINGS_DOMAINS.concat([_SETTINGS_FALLBACK]);
        let html = _languageCardHTML() + _unitsCardHTML() + `<div class="settings-toolbar">
            <input type="text" id="settings-search" class="settings-search" placeholder="${t("Search a setting\u2026")}" data-on-input="filterSettings()">
            <label class="settings-adv-toggle"><span class="toggle"><input type="checkbox" id="settings-show-adv" data-on-change="filterSettings()"><span class="toggle-track"></span></span> ${t("Show advanced settings")}</label>
            <span id="settings-search-count" class="settings-search-count"></span>
            <button class="btn-small btn-danger" style="margin-left:auto" data-on-click="resetSettings()">${t("Reset to defaults")}</button>
        </div>`;

        const _activeDomSaved = localStorage.getItem("hydra_settings_tab");
        let _tabsHtml = "";
        let _panelsHtml = "";
        // First tab on purpose: the connectivity keys are the ones a newcomer
        // has to get right, and the flat list below cannot show that they are
        // alternatives rather than twenty independent knobs.
        let _firstDom = "__network";
        _tabsHtml += `<button type="button" class="settings-tab" data-domain="__network" data-on-click="showSettingsPanel('__network')"><span class="sg-title">${t("Network")}</span></button>`;
        _panelsHtml += netModePanelHTML();
        for (const dom of order) {
            const sections = buckets[dom.id];
            if (!sections || !sections.length) continue;
            if (!_firstDom) _firstDom = dom.id;
            let count = 0;
            let body = "";
            for (const { path, scalars } of sections) {
                let rows = "";
                for (const [k, v] of scalars) {
                    if (NET_OWNED_KEYS.has(k) && _NET_OWNED_SECTIONS.has(path)) continue;
                    if (_CARD_OWNED_KEYS.has(path + "::" + k)) continue;
                    // The mode the Network tab saved: only that tab may change it.
                    if (path === "network") continue;
                    if (_isDeadSetting(path, k)) continue;
                    const id = "set__" + path + "__" + k;
                    if (!Array.isArray(v)) _settingsOrig[id] = { section: path, key: k, value: v };
                    const search = (path + " " + k).toLowerCase();
                    const _adv = _SETTINGS_COMMON.has(path + "::" + k) ? "" : ' data-adv="1"';
                    const _def = _SETTINGS_DEFAULT[path + "::" + k];
                    const _dtxt = t(_SETTINGS_DESC[k] || "");
                    // A global upload cap is read only while the choker runs:
                    // say so beside the field when it is set and the choker is off.
                    const _chokerRow = scalars.find(([sk]) => sk === "choking");
                    const _capIdle = k === "max_uploads" && Number(v) >= 0 && !(_chokerRow && _chokerRow[1] === true);
                    const _idleHtml = _capIdle
                        ? ` <span class="sr-default" style="color:var(--warn,#d98e04)">${esc(t("Set, but the choker is off: this cap has no effect until choking is turned on."))}</span>`
                        : "";
                    const _descHtml = (_dtxt || _def !== undefined || _capIdle)
                        ? `<span class="sr-desc">${esc(_dtxt)}${_def !== undefined ? ` <span class="sr-default">${t("default:")} ${esc(String(_def))}</span>` : ""}${_idleHtml}</span>`
                        : "";
                    rows += `<div class="settings-row" data-search="${esc(search)}"${_adv}>
                        <div class="sr-label"><span class="sr-key">${esc(k)}</span>${_descHtml}<span class="sr-path">${esc(path)}</span></div>
                        <div class="sr-field">${_settingField(id, v, k)}</div>
                    </div>`;
                    count++;
                }
                if (!rows) continue;
                body += `<div class="settings-section"><div class="settings-section-title">[${esc(path)}]</div>${rows}</div>`;
            }
            if (dom.id === "race" || dom.id === "hoard") {
                body = `<p class="sr-desc settings-panel-note" style="margin:0 0 12px">${t("Ports, interface and proxy live in the Network tab, which writes them as one coherent set.")}</p>` + body;
            }
            _tabsHtml += `<button type="button" class="settings-tab" data-domain="${esc(dom.id)}" data-on-click="showSettingsPanel(this.dataset.domain)"><span class="sg-title">${esc(t(dom.label))}</span> <span class="sg-count">${count}</span></button>`;
            _panelsHtml += `<div class="settings-panel" data-domain="${dom.id}" data-label="${esc(t(dom.label))}"><div class="settings-group-body">${body}</div></div>`;
        }
        _tabsHtml += `<button type="button" class="settings-tab" data-domain="__import" data-on-click="showSettingsPanel('__import')"><span class="sg-title">${t("Import")}</span></button>`;
        _panelsHtml += `<div class="settings-panel" data-domain="__import"><div class="settings-import"><h3 style="margin:0 0 .5em">${t("Import from another client")}</h3><p class="sr-desc" style="margin:.4em 0 1em">${t("From <b>qBittorrent</b> (via its WebUI) or <b>Transmission</b> (by reading its config folder \u2014 it does not even need to be running). Seeds data already on disk (completed torrents skip the hash-check) \u2014 nothing is re-downloaded. Torrents stopped in the old client stay stopped. Already-present torrents are skipped, so it is safe to re-run.")}</p><button class="btn-primary" data-on-click="importFromQbit()">${t("Import\u2026")}</button></div></div>`;
        html += `<div class="settings-tabs" id="settings-tabs">${_tabsHtml}</div><div class="settings-panels" id="settings-panels">${_panelsHtml}</div>` +
            `<div class="settings-save-bar" id="settings-save-bar"><button class="btn-primary" data-on-click="saveSettings()">${t("Save settings")}</button></div>`;
        editor.innerHTML = html;
        // Search results are grouped by the tab they live in, headed by its
        // name: the Network panel is built elsewhere and gets its label here.
        const _netPanel = editor.querySelector('.settings-panel[data-domain="__network"]');
        if (_netPanel) _netPanel.dataset.label = t("Network");
        {
            const _active = (_activeDomSaved === "__network" || (_activeDomSaved && buckets[_activeDomSaved] && buckets[_activeDomSaved].length)) ? _activeDomSaved : _firstDom;
            if (_active) showSettingsPanel(_active);
        }
        netModeInit();
        filterSettings();
        // Re-rendering the page must not swallow a restart that is still owed.
        _applyRestartBanner();
    } catch (e) {
        editor.textContent = t("Error: {msg}", { msg: e.message });
    }
}

// Filtre live : masque les lignes/sections/groupes sans match, ouvre les groupes qui matchent.
// A restart owed to the user outlives a re-render and a tab switch: the config
// is already written, so forgetting to say it needs a restart leaves the daemon
// running settings nobody can see any more.
let _restartPending = null;

function _setRestartBanner(html, cls) {
    _restartPending = html ? { html: html, cls: cls || "result-msg success" } : null;
    _applyRestartBanner();
}

function _applyRestartBanner() {
    const banner = document.getElementById("settings-restart-banner");
    if (!banner) return;
    if (!_restartPending) { banner.style.display = "none"; return; }
    banner.className = _restartPending.cls;
    banner.innerHTML = _restartPending.html;
    banner.style.display = "block";
}

function showSettingsPanel(id) {
    document.querySelectorAll("#settings-panels .settings-panel").forEach((pn) => { pn.hidden = pn.dataset.domain !== id; });
    document.querySelectorAll("#settings-tabs .settings-tab").forEach((t) => { t.classList.toggle("active", t.dataset.domain === id); });
    localStorage.setItem("hydra_settings_tab", id);
    _syncSettingsSaveBar();
}

window.addEventListener("beforeunload", (e) => {
    const tab = document.querySelector(".tab.active");
    if (tab && tab.dataset.tab === "config" && _settingsDirtyCount() > 0) {
        e.preventDefault();
        e.returnValue = "";
    }
});

function filterSettings() {
    const box = document.getElementById("settings-search");
    if (!box) return;
    const q = box.value.trim().toLowerCase();
    const advBox = document.getElementById("settings-show-adv");
    const showAdv = !!(advBox && advBox.checked);
    const searching = !!q;
    const active = localStorage.getItem("hydra_settings_tab");
    const tabs = document.getElementById("settings-tabs");
    if (tabs) tabs.style.display = searching ? "none" : "";
    let shown = 0;
    document.querySelectorAll(".settings-panel").forEach((panel) => {
        let pVisible = 0;
        panel.querySelectorAll(".settings-section").forEach((sec) => {
            let secVisible = 0;
            sec.querySelectorAll(".settings-row").forEach((r) => {
                const advOk = showAdv || !r.dataset.adv;
                // The Network panel builds its rows by hand (_netField and the
                // per-engine interfaces) without data-search. Reading
                // `.includes` off undefined threw on the first of them and
                // stopped the whole filter as soon as a letter was typed; those
                // rows are matched on their visible text instead.
                const hay = r.dataset.search ?? r.textContent.toLowerCase();
                const m = advOk && (!q || hay.includes(q));
                r.style.display = m ? "" : "none";
                if (m) { secVisible++; shown++; }
            });
            sec.style.display = secVisible ? "" : "none";
            pVisible += secVisible;
        });
        // Search mode: reveal every panel that has a match. Tab mode: only the
        // active panel is shown (the tab bar drives which one).
        panel.hidden = searching ? (pVisible === 0) : (panel.dataset.domain !== active);
    });
    const c = document.getElementById("settings-search-count");
    if (c) c.textContent = shown + (showAdv ? " settings" : " common");
    const panels = document.getElementById("settings-panels");
    if (panels) panels.classList.toggle("searching", searching);
    _syncSettingsSaveBar();
}

// The one Save bar saves the fields of the generic panels. Network has its own
// "Save this mode" (it writes the network keys as a set) and Import saves
// nothing, so on those two tabs the bar would offer a button that does nothing
// for what is shown. While searching, results come from any tab: it shows.
function _syncSettingsSaveBar() {
    const bar = document.getElementById("settings-save-bar");
    if (!bar) return;
    const panels = document.getElementById("settings-panels");
    const searching = !!(panels && panels.classList.contains("searching"));
    const active = localStorage.getItem("hydra_settings_tab");
    bar.hidden = !searching && (active === "__network" || active === "__import");
}

function _readSettingField(id, orig) {
    const el = document.getElementById(id);
    if (!el) return orig.value;
    if (typeof orig.value === "boolean") return el.checked;
    if (typeof orig.value === "number") return el.value === "" ? orig.value : Number(el.value);
    return el.value;
}

// Which restart a setting needs:
//   hot    = applied live, no restart (listen_port, and the keys the daemon
//            puts on the running engines when it saves: speed caps, choker,
//            peer timeout -- LIVE_SESSION_KEYS in api.rs)
//   engine = the torrent engines must restart (the other [race]/[hoard] knobs)
//   full   = the whole daemon restarts ([daemon], [auth], services)
const _LIVE_ENGINE_KEYS = new Set(["default_save_path", "upload_rate_limit", "download_rate_limit", "peer_timeout", "choking", "max_uploads_per_torrent", "max_uploads",
    "active_downloads", "queueing", "active_seeds", "active_limit",
    "dont_count_slow_torrents", "slow_torrent_dl_rate_threshold", "slow_torrent_ul_rate_threshold", "slow_torrent_inactive_timer",
    "max_ratio", "max_seeding_time", "max_inactive_seeding_time", "share_limit_action", "announce_sort"]);
function _settingTier(section, key) {
    if (section === "daemon" || section === "auth") return "full";
    if (section === "race" || section === "hoard" || section.startsWith("race.") || section.startsWith("hoard.")) {
        if (key === "listen_port") return "hot";
        if ((section === "race" || section === "hoard") && _LIVE_ENGINE_KEYS.has(key)) return "hot";
        return "engine";
    }
    return "full";
}


// --- Duplicate data -------------------------------------------------------
// The numbers come from the content index, which is exact: two torrents share
// a key only when their piece hashes are byte-identical, so a group here is
// the same payload and never a guess.
let _dedupRetry = 0;
// `again`: asked while a count runs. Only the figures are drawn then: the method
// on screen may be a choice that is not saved yet.
async function loadDedup(again) {
    const box = document.getElementById("dedup-stats");
    if (!box) return;
    try {
        const d = await api("/api/dedup/stats");
        // Before the method: an error names none, and that is not "off".
        if (d.error) throw new Error(d.error);
        if (!again) pickDedupMethod(d.enabled ? (d.method || "hardlink") : "off");
        clearTimeout(_dedupRetry);
        // A count is running, the first one or a newer one: asked again while
        // the figures are looked at.
        if (d.pending || d.counting) _dedupRetry = setTimeout(() => { if (box.offsetParent) loadDedup(true); }, 3000);
        if (d.pending) {
            box.innerHTML = '<span class="sr-desc">' + t("Counting…") + "</span>";
            return;
        }

        if (!d.groups) {
            box.innerHTML = '<span class="sr-desc">' + t("No duplicated payload found.") + "</span>";
            return;
        }
        // Locations alone say nothing about physical copies: cross-seed uses hardlinks.
        box.innerHTML =
            '<div class="dedup-grid">' +
            '<div><span class="dd-n">' + d.groups + '</span><span class="dd-l">' + t("groups of identical payload") + "</span></div>" +
            '<div><span class="dd-n">' + d.torrents + '</span><span class="dd-l">' + t("torrents in them") + "</span></div>" +
            '<div><span class="dd-n">' + d.groups_separate_location + '</span><span class="dd-l">' + t("different folders (including links)") + "</span></div>" +
            (d.groups_shared_files === undefined ? "" :
                '<div><span class="dd-n">' + d.groups_shared_files + '</span><span class="dd-l">' + t("groups sharing the same files") + '</span></div>' +
                '<div><span class="dd-n">' + d.cross_seed_torrents + '</span><span class="dd-l">' + t("cross-seed torrents in these groups") + '</span></div>' +
                '<div><span class="dd-n">' + d.groups_unmeasured + '</span><span class="dd-l">' + t("groups awaiting file measurements") + '</span></div>') +
            "</div>" + (d.counting ? '<span class="sr-desc">' + t("Counting…") + "</span>" : "");
    } catch (e) {
        box.innerHTML = '<span class="sr-desc">' + t("Could not read the content index.") + "</span>";
    }
}


// Off, hardlink or reflink: one choice of three, so one row of three buttons
// rather than a checkbox and a select that can disagree.
function pickDedupMethod(m) {
    document.querySelectorAll("#dedup-method button").forEach((b) => {
        const on = b.dataset.m === m;
        b.classList.toggle("on", on);
        b.setAttribute("aria-checked", on ? "true" : "false");
    });
}

// [daemon] preallocate: absent from most files, so absent reads as off. The
// route creates the key when it is missing; the daemon reads it at startup.
async function loadPreallocate() {
    const box = document.getElementById("prealloc-toggle");
    if (!box) return;
    try {
        const cfg = await api("/api/settings");
        box.checked = !!(cfg && cfg.daemon && cfg.daemon.preallocate === true);
    } catch (e) {}
    // Linux and Windows only: the answer of the Network tab says whether this
    // system can reserve (absent = an older daemon, which only did on Linux).
    try {
        const net = await api("/api/network/mode");
        if (net && net.preallocate_supported === false) {
            box.disabled = true;
            box.checked = false;
            const btn = box.closest(".sr-field").querySelector("button");
            if (btn) btn.disabled = true;
            const note = document.getElementById("prealloc-note");
            if (note) { note.textContent = t("Not supported on this system"); note.style.display = ""; }
        }
    } catch (e) {}
}

async function savePreallocate() {
    const box = document.getElementById("prealloc-toggle");
    const banner = document.getElementById("prealloc-result");
    banner.style.display = "block";
    banner.className = "result-msg info";
    banner.textContent = t("Saving…");
    try {
        await api("/api/settings", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ changes: [{ section: "daemon", key: "preallocate", value: box.checked }] }),
        });
        banner.className = "result-msg ok";
        banner.innerHTML = esc(t("Saved. A restart is required for this to take effect.")) +
            ` <button class="btn-small btn-danger" data-on-click="restartDaemon()" style="margin-left:8px">${t("Apply &amp; restart")}</button>`;
    } catch (e) {
        banner.className = "result-msg err";
        banner.textContent = String(e);
    }
}

async function saveDedupMode() {
    const banner = document.getElementById("dedup-result");
    const picked = document.querySelector("#dedup-method button.on");
    // Nothing picked means the saved setting could not be read: saving a guess
    // would switch dedup on (or change its method) behind the operator's back.
    if (!picked) {
        banner.style.display = "block";
        banner.className = "result-msg err";
        banner.textContent = t("Pick Off, Hardlink or Reflink first.");
        return;
    }
    const m = picked.dataset.m;
    const enabled = m !== "off";
    // Off keeps the saved method, so turning it back on returns to the same one.
    const body = enabled ? { enabled: true, method: m } : { enabled: false };
    banner.style.display = "block";
    banner.className = "result-msg info";
    banner.textContent = t("Saving…");
    try {
        // Its own endpoint, not /api/settings: no config file written before
        // this feature has a [dedup] table, and the generic route only edits
        // keys that already exist.
        await api("/api/dedup/config", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(body),
        });
        // [dedup] is read when a torrent is added, so it needs the daemon back.
        // Offering a Save that leaves the setting inert would be half an action.
        banner.textContent = t("Saved. Restarting…");
        try { await api("/api/settings/restart", { method: "POST" }); } catch (e) {}
        banner.className = "result-msg ok";
        banner.textContent = t("Saved and restarting.");
    } catch (e) {
        banner.className = "result-msg err";
        banner.textContent = String(e);
    }
}

async function saveSettings() {
    const banner = document.getElementById("settings-restart-banner");
    const changes = [];
    for (const [id, orig] of Object.entries(_settingsOrig)) {
        const nv = _readSettingField(id, orig);
        if (nv !== orig.value) changes.push({ section: orig.section, key: orig.key, value: nv });
    }
    banner.style.display = "block";
    banner.scrollIntoView({ block: "nearest", behavior: "smooth" });
    if (!changes.length) {
        banner.className = "result-msg info";
        banner.textContent = t("No changes.");
        return;
    }
    try {
        const r = await api("/api/settings", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ changes }),
        });
        for (const ch of changes) {
            const id = "set__" + ch.section + "__" + ch.key;
            if (_settingsOrig[id]) _settingsOrig[id].value = ch.value;
        }
        // If THIS browser's API key changed, update its localStorage so we don't
        // lock ourselves out (the WebUI reads its key from there).
        const _kc = changes.find(c => c.section === "daemon" && c.key === "api_key");
        if (_kc) { try { localStorage.setItem("hydra_api_key", String(_kc.value)); } catch (e) {} }

        // Tier the change set and do the minimum: apply hot keys live, only
        // restart when an engine/daemon setting actually changed.
        let tier = "hot";
        for (const ch of changes) {
            const t = _settingTier(ch.section, ch.key);
            if (t === "full") tier = "full";
            else if (t === "engine" && tier !== "full") tier = "engine";
        }
        const hotApplied = [];
        for (const ch of changes) {
            if (_settingTier(ch.section, ch.key) === "hot" && ch.key === "listen_port") {
                try {
                    await api(`/api/${ch.section}/listen-port`, {
                        method: "POST", headers: { "Content-Type": "application/json" },
                        body: JSON.stringify({ port: Number(ch.value) }),
                    });
                    hotApplied.push(t("{engine} listen port", { engine: ch.section }));
                } catch (e) { if (tier === "hot") tier = "engine"; } // fall back to restart
            }
        }
        const base = t("{n} setting(s) written to default.toml.", { n: r.changed });
        banner.className = "result-msg success";
        if (tier === "hot") {
            banner.innerHTML = base + " " + t("Applied live, no restart needed") +
                (hotApplied.length ? ` (${hotApplied.join(", ")})` : "") + ".";
        } else {
            const what = (tier === "full")
                ? t("Daemon/auth settings changed, a full restart is required.")
                : t("Settings changed, restart the engines to apply.");
            banner.innerHTML = `${base} ${what} ` +
                `<button class="btn-small btn-danger" data-on-click="restartDaemon()" style="margin-left:8px">${t("Apply &amp; restart")}</button>`;
            if (_kc) banner.innerHTML += ' <span style="color:var(--text-secondary)">' + t("(API key updated for this browser)") + '</span>';
        }
    } catch (e) {
        banner.className = "result-msg error";
        banner.textContent = t("Error: {msg}", { msg: e.message });
    }
}

// Says exactly what survives and what does not, because the three values kept
// are the ones whose loss cannot be undone from the UI, and everything else
// really does go.
async function resetSettings() {
    const ov = document.createElement("div");
    ov.className = "modal-overlay";
    ov.innerHTML = `<div class="modal-box">
        <h3>${t("Reset to defaults")}</h3>
        <p class="modal-desc">${esc(t("Every setting goes back to what a fresh install ships: ports, network mode, tracker passkeys, client spoofs, engine tuning."))}</p>
        <p class="modal-desc">${esc(t("Your login, your API key and your data directory are kept, so you do not lock yourself out. A copy of the current config is saved next to it first."))}</p>
        <p class="modal-desc" style="color:var(--accent-red)">${esc(t("The network goes back to Direct. An armed kill switch stays armed, so the engines stay off the network until you set it again; if it was not armed, they connect from this machine's own address."))}</p>
        <div class="modal-actions">
            <button class="btn-small" id="reset-cancel">${t("Cancel")}</button>
            <button class="btn-small btn-danger" id="reset-go">${t("Reset and restart")}</button>
        </div>
    </div>`;
    document.body.appendChild(ov);
    ov.querySelector("#reset-cancel").onclick = () => ov.remove();
    ov.querySelector("#reset-go").onclick = async () => {
        ov.remove();
        try {
            const r = await api("/api/settings/reset", { method: "POST" });
            _settingsOrig = {};
            _netOrig = null;
            _egressOrig = null;
            _setRestartBanner(esc(t("Settings reset. Backup saved as {path}", { path: r.backup })) + (r.note ? " " + esc(r.note) : ""));
            await restartDaemon(true);
        } catch (e) {
            _setRestartBanner(esc(t("Error: {msg}", { msg: e.message })), "result-msg error");
        }
    };
}

async function restartDaemon(skipConfirm) {
    if (!skipConfirm && !await hydraConfirm(t("Restart the Hydranos daemon now? (running torrents resume on boot)"))) return;
    const banner = document.getElementById("settings-restart-banner");
    try {
        await api("/api/settings/restart", { method: "POST" });
        _setRestartBanner(esc(t("Restarting… the page will reload in a few seconds.")), "result-msg info");
        setTimeout(() => location.reload(), 7000);
    } catch (e) {
        banner.className = "result-msg error";
        banner.textContent = t("Error: {msg}", { msg: e.message });
    }
}

if (!API_KEY) promptLogin(t("Sign in to Hydranos."));
if (API_KEY) maybeOfferImport();


// ─── Agents ─────────────────────────────────────────
// The 3.x Agents screen lived here: a table fed by `/api/agents`, a form
// posting to its stub sub-routes, and a "recently removed" list. Its markup
// left the page before 4.3, so none of it could run; the routes now answer
// 410 and point to `/api/engines` and `/api/nodes`, which the Nodes screen and
// the "Move to engine" picker use.


// ─── Trackers ───────────────────────────────────────────

// Acknowledge a tracker, or take the acknowledgement back.
async function muteTracker(host, muted) {
    try {
        await api("/api/announce/mute", { method: "POST", body: JSON.stringify({ host, muted }) });
        _trackersSig = "";
        await updateTrackers();
    } catch (e) { console.error("mute failed:", e); }
}

// Each cell labelled with its column's header, for the phone layout: below
// the breakpoint a row becomes a card and the header is gone (style.css), as
// in the torrent tables. Read from the header the table shows, so a label is
// always the word the desktop column says, translation included.
function _labelCells(tableId) {
    const table = document.getElementById(tableId);
    if (!table) return;
    const heads = [...table.querySelectorAll("thead th")].map(th => th.textContent.trim());
    table.querySelectorAll("tbody tr").forEach(tr => {
        [...tr.children].forEach((td, i) => {
            if (!td.hasAttribute("colspan") && heads[i]) td.setAttribute("data-label", heads[i]);
        });
    });
}

/// The hidden trackers, as a list of their own.
///
/// Mixed into the table above they were unfindable, which is the problem hiding
/// was supposed to solve rather than one to hand back: picking the four you
/// want among ninety is the same search either way. So: its own table, the two
/// columns that identify a tracker, the two settings worth not losing, and one
/// action.
function _renderHiddenTrackers(hidden) {
    const section = document.getElementById("trk-hidden-section");
    const table = document.getElementById("trk-hidden-table");
    const tbody = document.getElementById("trk-hidden-tbody");
    const lbl = document.getElementById("trk-hidden-toggle");
    if (!section || !table || !tbody || !lbl) return;

    section.style.display = hidden.length ? "" : "none";
    lbl.textContent = _showHiddenTrackers
        ? t("Hidden trackers ({n}) -- hide this list", { n: hidden.length })
        : t("Hidden trackers ({n})", { n: hidden.length });
    table.style.display = _showHiddenTrackers ? "" : "none";
    if (!_showHiddenTrackers) return;

    tbody.innerHTML = hidden.map(r => {
        // Carried over because they are the reason a row here is not
        // interchangeable with the next: unhiding the wrong tracker is
        // harmless, but so is knowing which one carries your passkey.
        const passkey = r.passkey_set
            ? '<span class="mode-tag mode-hoard">set</span>'
            : '<span class="sr-desc">-</span>';
        return `<tr><td><strong>${esc(incoTracker(r.host))}</strong></td><td>${r.torrents}</td>`
            + `<td>${passkey}</td>`
            + `<td><button class="btn-small" data-host="${esc(r.host)}" data-on-click="hideTracker(this.dataset.host,false)">${esc(t("Unhide"))}</button></td></tr>`;
    }).join("");
    _labelCells("trk-hidden-table");
}

// The drain's own verdict, put where it can be seen.
//
// `stuck` is the drain saying it can neither delete a torrent nor move it: the
// torrent still owes seeding time -- an UNDECLARED tracker counts as owing --
// and its category has no `graduate_to`. That is a configuration mistake, and
// until now it only ever reached a warn! line. The volume fills up, races stop
// being admitted for lack of projected space, and nothing on screen says why.
//
// Counted over a 24h window, and over the LATEST run per volume rather than
// every row. Two reasons, both learned the hard way:
//   - a history row is only written when a drain did something, so once the
//     configuration is fixed no new row arrives, and the last bad one would
//     keep the badge lit for ever;
//   - the drain ticks every 60s, so summing rows counts one jam dozens of times.
const RACE_STUCK_WINDOW_S = 24 * 3600;

async function _updateRaceBadge() {
    const el = document.querySelector('.tab[data-tab="race"]');
    if (!el) return;
    let h;
    try { h = await api("/api/drain/history"); } catch (e) { return; }
    const cutoff = (Date.now() / 1000) - RACE_STUCK_WINDOW_S;
    const latest = new Map();
    for (const d of (h || [])) {
        const ts = d.timestamp || 0;
        if (ts < cutoff) continue;
        const prev = latest.get(d.volume);
        if (!prev || ts > (prev.timestamp || 0)) latest.set(d.volume, d);
    }
    // Unfinished downloads are counted apart: the drain only reports them when
    // they hold the volume over its low mark, and nothing is misconfigured.
    const jammed = [...latest.values()].filter(d => (d.stuck || 0) + (d.unfinished || 0) > 0);
    const stuck = jammed.reduce((a, d) => a + (d.stuck || 0), 0);
    const unfinished = jammed.reduce((a, d) => a + (d.unfinished || 0), 0);
    const n = stuck + unfinished;
    let dot = el.querySelector(".tab-badge");
    if (!n) { if (dot) dot.remove(); return; }
    if (!dot) {
        dot = document.createElement("span");
        dot.className = "tab-badge";
        el.appendChild(dot);
    }
    dot.textContent = String(n);
    dot.className = "tab-badge red";
    dot.style.cursor = "pointer";
    dot.title = [unfinished && t("{n} unfinished download(s) keep the volume over its low mark: the drain never removes them. Let them finish, remove some, or give the volume more room.", { n: unfinished }), stuck && t("{n} torrent(s) the drain can neither delete nor move: they still owe seeding time and their category has no graduate_to. Click for the drain history.", { n: stuck })].filter(Boolean).join(" ");
    // Straight to the evidence. The history carries a Stuck column already, but
    // it is folded shut by default, which is one fold too many for the thing
    // that explains why the disk is full.
    dot.onclick = (e) => {
        e.stopPropagation();
        for (const d of jammed) _rpHistOpen.add(d.volume);
        _activateTabNow("race");
        loadRacePolicy();
    };
}

// Tab badges. Counted in distinct trackers, never in errors, and muted hosts
// are excluded: an indicator that is always lit teaches you to ignore it.
async function updateTabBadges() {
    // Kept apart from the tracker badge below: one failing request must not
    // take the other badge down with it.
    _updateRaceBadge();
    try {
        const h = await api("/api/announce/health");
        if (h && h.badges) _renderTrackerAlerts(h.badges);
    } catch (e) { /* the tab still works without its badge */ }
}

// Keep actionable faults apart from connection/rate-limit warnings. Counts
// already come deduplicated by tracker from the API, excluding hidden/muted hosts.
function _renderTrackerAlerts(badges) {
    const red = badges.trackers_red || 0;
    const amber = badges.trackers_amber || 0;
    const hint = t("Distinct trackers, not torrents or errors. Hidden and muted trackers are excluded. Errors cover the last hour; address checks use the latest result.");
    const action = t("Action needed: {n}", { n: red });
    const connection = t("Connection: {n}", { n: amber });
    const actionHint = t("Tracker rejects the passkey, or an address check reports an IPv4/IPv6 discrepancy.");
    const connectionHint = t("Tracker unreachable (timeout, DNS or connection failure), or requests rate-limited.");
    const tab = document.querySelector('.tracker-nav');
    if (tab) {
        let badgesEl = tab.querySelector(".tracker-alert-badges");
        if (!red && !amber) {
            if (badgesEl) badgesEl.remove();
        } else {
            if (!badgesEl) {
                badgesEl = document.createElement("span");
                badgesEl.className = "tracker-alert-badges";
                badgesEl.onclick = event => {
                    const button = event.target.closest("button[data-alert]");
                    if (!button) return;
                    _trackerAlert = button.dataset.alert;
                    activateTab("trackers");
                };
                tab.appendChild(badgesEl);
            }
            const html = (red ? `<button type="button" data-alert="red" class="tab-badge red" aria-label="${esc(action)}" title="${esc(action + ". " + actionHint + " " + hint)}">${esc(red)}</button>` : "")
                + (amber ? `<button type="button" data-alert="amber" class="tab-badge amber" aria-label="${esc(connection)}" title="${esc(connection + ". " + connectionHint + " " + hint)}">${esc(amber)}</button>` : "");
            if (badgesEl.innerHTML !== html) badgesEl.innerHTML = html;
        }
    }
    const summary = document.getElementById("tracker-alert-summary");
    if (summary) {
        const text = (red || amber ? action + " · " + connection : t("No tracker alerts."))
            + " " + hint + " " + t("Action needed") + ": " + actionHint + " " + t("Connection alerts") + ": " + connectionHint;
        if (summary.textContent !== text) summary.textContent = text;
    }
}

// Whether the hidden list is unfolded. A view choice about a view choice, so
// it lives in the browser and not in the config.
let _showHiddenTrackers = localStorage.getItem("hydra_show_hidden_trackers") === "1";

function toggleHiddenTrackers() {
    _showHiddenTrackers = !_showHiddenTrackers;
    localStorage.setItem("hydra_show_hidden_trackers", _showHiddenTrackers ? "1" : "0");
    _trackersSig = "";
    updateTrackers();
}

async function hideTracker(host, hidden) {
    try {
        await api("/api/announce/hidden", { method: "POST", body: JSON.stringify({ host, hidden }) });
        _trackersSig = "";
        await updateTrackers();
    } catch (e) { console.error("hide failed:", e); }
}

/// Hide every unconfigured tracker under a torrent count, in one request.
///
/// The count is the operator's, not a constant of mine: what counts as noise
/// on a 300k library is not what counts as noise on a hundred torrents.
async function hideSmallTrackers() {
    const raw = document.getElementById("trk-hide-below")?.value;
    const n = parseInt(raw, 10);
    if (!isFinite(n) || n < 1) return;
    const hosts = (_lastTrackerRows || [])
        .filter(r => !r.hidden && r.torrents < n && !r.passkey_set && (r.ip_mode || "auto") === "auto")
        .map(r => r.host);
    if (!hosts.length) {
        _trkBulkNote(t("Nothing to hide under {n}.", { n }));
        return;
    }
    try {
        const res = await api("/api/announce/hidden", { method: "POST", body: JSON.stringify({ hosts, hidden: true }) });
        _trackersSig = "";
        await updateTrackers();
        _trkBulkNote(tp(res.changed || 0, "{n} tracker hidden.", "{n} trackers hidden."));
    } catch (e) { console.error("bulk hide failed:", e); }
}

async function unhideAllTrackers() {
    const hosts = (_lastTrackerRows || []).filter(r => r.hidden).map(r => r.host);
    if (!hosts.length) return;
    try {
        await api("/api/announce/hidden", { method: "POST", body: JSON.stringify({ hosts, hidden: false }) });
        _trackersSig = "";
        await updateTrackers();
        _trkBulkNote(tp(hosts.length, "{n} tracker shown again.", "{n} trackers shown again."));
    } catch (e) { console.error("unhide failed:", e); }
}

function _trkBulkNote(msg) {
    const el = document.getElementById("trk-hide-note");
    if (el) el.textContent = msg;
}

// Every row the server returned, hidden ones included: the bulk actions and the
// "Show hidden (n)" count both need the whole set, not the drawn subset.
let _lastTrackerRows = [];

let _trackerSortCol = localStorage.getItem("hydra_tracker_sort_col") || "host";
let _trackerSortAsc = localStorage.getItem("hydra_tracker_sort_asc") !== "0";
function sortTrackers(th) {
    const col = th.dataset.col;
    _trackerSortAsc = col === _trackerSortCol ? !_trackerSortAsc : col !== "torrents" && col !== "errors";
    _trackerSortCol = col;
    localStorage.setItem("hydra_tracker_sort_col", col);
    localStorage.setItem("hydra_tracker_sort_asc", _trackerSortAsc ? "1" : "0");
    updateTrackers();
}
function _sortTrackerRows(rows, health, col, asc) {
    const severity = {red: 0, amber: 1, muted: 2};
    const value = r => {
        const h = health[r.host] || {};
        if (col === "status") return severity[h.severity] ?? ({error: 3, never: 4, ok: 5}[r.status] ?? 4);
        if (col === "errors") return Object.values(h.errors || {}).reduce((n, count) => n + count, 0);
        if (col === "passkey_set") return Number(!!r.passkey_set);
        return r[col] ?? (col === "min_seed_hours" ? -1 : "");
    };
    return rows.slice().sort((a, b) => {
        const av = value(a), bv = value(b);
        const cmp = typeof av === "number" && typeof bv === "number"
            ? av - bv : String(av).localeCompare(String(bv), undefined, {numeric: true});
        return (asc ? cmp : -cmp) || a.host.localeCompare(b.host);
    });
}

function _trackerHealthByHost(health) {
    const agg = {};
    if (health) {
        Object.entries(health).forEach(([engine, eng]) => {
            Object.entries((eng && eng.hosts) || {}).forEach(([host, h]) => {
                const a = agg[host] = agg[host] || { errors: {}, verify: null, engines: {} };
                (h.errors || []).forEach(e => {
                    a.errors[e.class] = (a.errors[e.class] || 0) + e.count;
                });
                if (h.verify) a.verify = h.verify;
                const rank = {none: 0, muted: 1, amber: 2, red: 3};
                if ((rank[h.severity] || 0) > (rank[a.severity] || 0)) a.severity = h.severity;
                a.engines[engine] = h.severity || "none";
                if (h.muted) a.muted = true;
            });
        });
    }
    return agg;
}

let _trackerAlert = "";

function clearTrackerAlert() {
    _trackerAlert = "";
    updateTrackers();
}

function _visibleTrackers(rows, agg, alert) {
    return rows.filter(r => !r.hidden && (!alert || agg[r.host]?.severity === alert));
}

async function updateTrackers() {
    try {
        // Two sources: /api/trackers carries the per-host settings and the LAST
        // error, /api/announce/health carries every error grouped by class plus
        // the announce self-check. One last error tells you a tracker is
        // unhappy; the breakdown tells you whether to back off, fix the
        // account, or drop the torrents.
        const [rows, health] = await Promise.all([
            api("/api/trackers"),
            api("/api/announce/health").catch(() => null),
        ]);
        // Keep one row per tracker while retaining each engine’s diagnosis.
        const agg = _trackerHealthByHost(health);
        const tbody = document.getElementById("trackers-tbody");
        const filter = document.getElementById("tracker-alert-filter");
        filter.hidden = !_trackerAlert;
        filter.querySelector("span").textContent = t(_trackerAlert === "red" ? "Action needed" : "Connection alerts");
        if (!rows || !rows.length) {
            _trackersSig = "";
            tbody.innerHTML = `<tr><td colspan="8" class="empty">${t("No tracker known yet. They appear here as soon as a torrent names one, announced to or not.")}</td></tr>`;
            return;
        }
        _lastTrackerRows = rows;
        // Hidden means hidden: out of the table, out of the badge, whatever
        // state the tracker is in. This goes further than Mute on purpose --
        // Mute keeps the row and only drops it from the counts. The whole
        // point is a list short enough to read, and a row that can come back
        // on its own is not out of the list.
        //
        // The way back is the switch below, never an automatic one.
        const hiddenRows = rows.filter(r => r.hidden);
        const shown = _sortTrackerRows(_visibleTrackers(rows, agg, _trackerAlert), agg, _trackerSortCol, _trackerSortAsc);
        document.querySelectorAll("#trackers-table th[data-col]").forEach(th => {
            const selected = th.dataset.col === _trackerSortCol;
            th.setAttribute("aria-sort", selected ? (_trackerSortAsc ? "ascending" : "descending") : "none");
        });
        _renderHiddenTrackers(hiddenRows);

        const _thtml = shown.map(r => {
            // Three states, not two. "never" is a tracker the catalogue names
            // and nothing has announced to yet -- the state of a torrent added
            // stopped, and the moment its passkey is worth setting. Painting it
            // red said a failure had happened when none had.
            const st = r.status || (r.ok ? "ok" : "error");
            let status = st === "ok"
                ? `<span class="mode-tag mode-hoard">${esc(t("announce OK"))}</span>`
                : (st === "never"
                    ? `<span class="mode-tag" title="${esc(t("no announce yet"))}">${esc(t("not announced"))}</span>`
                    : '<span class="mode-tag mode-race">error</span>');
            // The self-check verdict, when one has been taken. "unknown" is a
            // real answer and is left grey: a tracker usually omits the asking
            // peer from its own reply, so an absence alone proves nothing. What
            // does prove something is v4_missing / v6_missing, an asymmetry.
            const vv = agg[r.host] && agg[r.host].verify;
            if (vv) status += " " + _trackerVerifyTag(vv);
            // "set, not applied": the override exists but a torrent's URL has
            // no place for it, so those torrents keep announcing with their own key.
            const passkey = r.passkey_set
                ? (r.passkey_unplaced
                    ? '<span class="mode-tag mode-race" title="' + esc("A passkey is set, but an announce URL of this tracker has no place for it (no passkey= parameter, no key next to /announce, no last path segment): those torrents keep the key in their own URL.") + '">set, not applied</span>'
                    : '<span class="mode-tag mode-hoard">set</span>')
                : '<span class="sr-desc">-</span>';
            // "-" is not 0: an undeclared tracker is one the drain refuses to
            // delete from, which is the opposite of "no constraint".
            // Three states, and the middle one is the whole point: 0 means
            // "this tracker asks for nothing" and releases a torrent, while
            // nothing declared protects it.
            const minseed = r.min_seed_hours > 0
                ? `<span class="mode-tag mode-hoard">${r.min_seed_hours}h</span>`
                : (r.min_seed_hours === 0
                    ? `<span class="mode-tag" title="${esc(t("declared as requiring no seeding: the drain may delete"))}">0h</span>`
                    : '<span class="sr-desc" title="' + esc(t("not declared: the drain will not delete from this tracker")) + '">-</span>');
            const hh = agg[r.host];
            const counts = hh ? Object.entries(hh.errors).sort((a, b) => b[1] - a[1]) : [];
            // The breakdown replaces the last error when there is one: it says
            // strictly more, and the raw message stays in the tooltip.
            // `udp_proxied` is no fault to triage but our own refusal to send
            // a UDP announce around the engine's proxy: said in full, in the
            // words the Network tab warned with when the proxy was saved.
            const err = counts.length
                ? esc(counts.map(([c, n]) => (c === "udp_proxied" ? t(UDP_PROXIED_MSG) : c) + " x" + n).join(", "))
                : (r.last_error ? esc(incoMsg(trackerErrorText(r.last_error))) : "-");
            // Read-only here on purpose: this row carries a torrent count and a
            // last-announce time, so it is rewritten on every poll. A control
            // living in it would be torn out from under the pointer mid-click.
            // The family is set from the Edit form, like the spoof and passkey.
            const cur = r.ip_mode || "auto";
            const ipmode = cur !== "auto"
                ? `<span class="mode-tag mode-hoard">${esc(cur)}</span>`
                : '<span class="sr-desc">auto</span>';
            const sev = (agg[r.host] && agg[r.host].severity) || "none";
            const muted = !!(agg[r.host] && agg[r.host].muted);
            const SEV = {
                red:   ["sev-red",   t("needs action")],
                amber: ["sev-amber", t("connection warning")],
                muted: ["sev-muted", t("acknowledged")],
            };
            const mute = `<button class="btn-small" data-host="${esc(r.host)}" data-to="${muted ? "false" : "true"}" data-on-click="muteTracker(this.dataset.host,this.dataset.to === 'true')">${muted ? "Unmute" : "Mute"}</button>`;
            const hide = `<button class="btn-small" data-host="${esc(r.host)}" data-to="${r.hidden ? "false" : "true"}" data-on-click="hideTracker(this.dataset.host,this.dataset.to === 'true')" title="${esc(t("Still announced to. Out of this table and out of the tab badge until you show hidden trackers again"))}">${r.hidden ? t("Unhide") : t("Hide")}</button>`;
            // The severity replaces the bare ok/error tag: two words saying the
            // same thing in one cell is noise. Tooltip on the whole row, so the
            // pointer aims at the wording rather than at a 9px circle.
            if (SEV[sev]) {
                status = `<span class="sev ${SEV[sev][0]}"></span><span class="sev-label">${SEV[sev][1]}</span>`;
            }
            const perEngine = Object.entries((agg[r.host] || {}).engines || {});
            if (perEngine.length) status += '<div class="sr-desc">' + perEngine.map(([engine, severity]) =>
                esc(engine) + ': ' + esc(t(({red: "needs action", amber: "connection warning", muted: "acknowledged"})[severity] || "no recent alert"))
            ).join('<br>') + '</div>';
            // Why the row is red, in words: the same three causes the daemon
            // ranks red (api.rs tracker_severity), so the pointer says what
            // to look at instead of only that something is wrong.
            const sevWhy = [];
            if (sev === "red") {
                const vd = vv && vv.verdict;
                if (vd === "v6_missing") sevWhy.push(t("this tracker lists your IPv4 address but not your IPv6 one: it dropped one of your addresses, and IPv6-only peers cannot find you"));
                if (vd === "v4_missing") sevWhy.push(t("this tracker lists your IPv6 address but not your IPv4 one: it dropped one of your addresses, and IPv4-only peers cannot find you"));
                if (counts.some(([c]) => c === "invalid_passkey")) sevWhy.push(t("the tracker refuses the passkey"));
            }
            const rowTip = SEV[sev]
                ? esc(incoTracker(r.host) + ": " + SEV[sev][1]
                    + (sevWhy.length ? " -- " + sevWhy.join("; ") : "")
                    + (counts.length ? " (" + counts.map(([c, n]) => c + " x" + n).join(", ") + ")" : ""))
                : esc(incoMsg(trackerErrorText(r.last_error || "")));
            const errTip = counts.some(([c]) => c === "udp_proxied") ? t(UDP_PROXIED_MSG) : (incoMsg(trackerErrorText(r.last_error, true)) || "");
            return `<tr title="${rowTip}"><td><strong>${esc(incoTracker(r.host))}</strong></td><td>${r.torrents}</td><td>${status}</td><td>${passkey}</td><td>${minseed}</td><td>${ipmode}</td><td class="sr-desc" style="max-width:280px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis" title="${esc(errTip)}">${counts.length ? `<a href="#" class="trk-err-link" data-host="${esc(r.host)}" data-on-click="showTrackerErrors(this.dataset.host);return false">${err}</a>` : err}</td><td>${mute} ${hide} <button class="btn-small" data-host="${esc(r.host)}" data-cur="${esc(cur)}" data-msh="${typeof r.min_seed_hours === "number" ? r.min_seed_hours : -1}" data-on-click="editTracker(this.dataset.host,this.dataset.cur,Number(this.dataset.msh))">Edit</button></td></tr>`;
        }).join("") || (_trackerAlert ? `<tr><td colspan="8" class="empty">${esc(t(health ? "No tracker alerts." : "Tracker health unavailable."))}</td></tr>` : "");
        updateTabBadges();
        if (_thtml === _trackersSig) return;
        _trackersSig = _thtml;
        tbody.innerHTML = _thtml;
        _labelCells("trackers-table");
    } catch (e) { console.error("Failed to update trackers:", e); }
}
// --- A tracker's errors, in its own words (Trackers tab) ---
//
// The table says "other x10"; this says what the tracker wrote, about which
// torrent, and opens the list on the torrents it concerns. Fetched on the
// click, never polled: the counts refresh every few seconds, the words are
// only wanted when someone asks.
let _trkErrHost = "";

async function showTrackerErrors(host) {
    _trkErrHost = host;
    const modal = document.getElementById("trk-err-modal");
    const body = document.getElementById("trk-err-body");
    document.getElementById("trk-err-title").textContent = t("Errors in the last hour") + ": " + incoTracker(host);
    body.innerHTML = `<p class="sr-desc">${esc(t("Loading..."))}</p>`;
    modal.style.display = "";
    modal.onclick = e => { if (e.target === modal) closeTrackerErrors(); };
    let data;
    try {
        data = await api("/api/announce/errors?host=" + encodeURIComponent(host));
    } catch (e) {
        body.innerHTML = `<p class="trk-edit-msg">${esc(t("Could not load the errors") + ": " + e)}</p>`;
        return;
    }
    if (_trkErrHost !== host) return;
    // Hoard above race: the engine that seeds all the time is the one that
    // matters day to day.
    const isHoard = eng => (eng.role || eng.engine) === "hoard";
    const engines = ((data && data.engines) || [])
        .sort((a, b) => Number(isHoard(b)) - Number(isHoard(a)));
    if (!engines.length) {
        body.innerHTML = `<p class="sr-desc">${esc(t("No error left in the last hour."))}</p>`;
        return;
    }
    let html = "";
    engines.forEach(eng => {
        (eng.classes || []).forEach(c => {
            const tag = `<span class="mode-tag ${isHoard(eng) ? "mode-hoard" : "mode-race"}">${esc(eng.engine)}</span>`;
            // The list files errors under its own classes; the samples say
            // which of them finds these torrents.
            const listClasses = [...new Set((c.samples || []).map(s => s.list_class).filter(Boolean))];
            const show = isHoard(eng) && listClasses.length
                ? `<button class="btn-small" data-host="${esc(host)}" data-classes="${esc(listClasses.join(","))}" data-engine="${esc(eng.engine)}" data-on-click="showTrackerErrorTorrents(this.dataset.host,this.dataset.classes,this.dataset.engine)">${esc(t("Show the torrents"))} · ${esc(listClasses.map(k => t(ERR_CLASS_LABEL[k] || k)).join(", "))}</button>`
                : "";
            html += `<div class="trk-err-class"><div class="trk-err-head">${tag} <strong>${esc(c.class)}</strong> <span class="sr-desc">x${c.count}</span> ${show}</div>`;
            (c.samples || []).forEach(sm => {
                const when = sm.ago_mins > 0 ? t("{n} min ago").replace("{n}", sm.ago_mins) : t("just now");
                const who = incoName(sm);
                const meta = [
                    "x" + sm.count,
                    when,
                    sm.event ? "event=" + sm.event : "",
                    who,
                ].filter(Boolean).join(", ");
                html += `<div class="trk-err-msg"><code>${esc(incoMsg(trackerErrorText(_oneHalfIfSame(sm.message), true)))}</code>`
                    + `<div class="sr-desc" title="${esc(sm.info_hash || "")}">${esc(meta)}</div></div>`;
            });
            html += "</div>";
        });
    });
    body.innerHTML = html;
}

// A dual-stack announce reports both legs, and most of the time they failed
// the same way: the same sentence twice is read as two errors.
function _oneHalfIfSame(m) {
    const p = String(m || "").split(" | ");
    if (p.length === 2 && p[0].startsWith("v4: ") && p[1].startsWith("v6: ")
        && p[0].slice(4) === p[1].slice(4)) {
        return "v4 + v6: " + p[0].slice(4);
    }
    return m;
}

function closeTrackerErrors() {
    _trkErrHost = "";
    document.getElementById("trk-err-modal").style.display = "none";
}

// The whole gesture, not half of it: the Hoard list opens already narrowed to
// this tracker and these errors, every other filter cleared so nothing hides
// part of them.
function showTrackerErrorTorrents(host, listClasses, engine) {
    closeTrackerErrors();
    _hoardCatInc = []; _hoardCatExc = [];
    _hoardTagInc = []; _hoardTagExc = [];
    _hoardTrackerInc = [host]; _hoardTrackerExc = [];
    _hoardErrInc = listClasses.split(",").filter(Boolean); _hoardErrExc = [];
    _hoardStateFilter = "";
    _hoardCheckSub = "";
    _paintCheckPills();
    const box = document.getElementById("hoard-search");
    if (box) box.value = "";
    const files = document.getElementById("hoard-search-files");
    if (files) files.checked = false;
    document.querySelectorAll(".chip-state").forEach(c => {
        c.classList.toggle("active", c.dataset.state === "");
    });
    _paintChips(".chip-cat", "cat", _hoardCatInc, _hoardCatExc);
    _paintChips(".chip-tag", "tag", _hoardTagInc, _hoardTagExc);
    _paintChips(".chip-tracker", "tracker", _hoardTrackerInc, _hoardTrackerExc);
    _paintChips(".chip-err", "err", _hoardErrInc, _hoardErrExc);
    _selectHoardEngine(engine);
    activateTab("hoard");
}

document.addEventListener("keydown", e => {
    if (e.key === "Escape" && _trkErrHost) closeTrackerErrors();
});

// A tracker may omit the requesting peer: absence is not an announce failure.
function _trackerVerifyTag(vv) {
    const unconfirmed = vv.verdict === "absent" || vv.verdict === "unknown";
    const cls = vv.verdict === "ok" ? "mode-hoard" : (unconfirmed ? "" : "mode-race");
    const label = unconfirmed ? t("presence unconfirmed") : vv.verdict;
    const hint = unconfirmed
        ? t("The tracker did not confirm our address in its peer list. It may omit the requesting peer; this does not prove a seeding problem.")
        : t("Our address in the tracker's peer list");
    return `<span class="mode-tag ${cls}" title="${esc(hint)}">${esc(label)}</span>`;
}

// --- Per-tracker bench stats (Trackers tab) ---
let _trkStatsChart = null;
let _trackersSig = "";
let _trkStatsSig = "";
let _trkSelSig = "";

async function loadTrackerStats() {
    try {
        const rows = await api("/api/benchmark/trackers/current");
        _renderTrackerStatsTable(rows || []);
        _populateTrackerStatsSelect(rows || []);
    } catch (e) { console.error("Failed to load tracker stats:", e); }
}

function _renderTrackerStatsTable(rows) {
    const tbody = document.getElementById("trkstats-tbody");
    if (!tbody) return;
    if (!rows.length) {
        tbody.innerHTML = '<tr><td colspan="10" class="empty">' + t("No tracker stats yet") + '</td></tr>';
        return;
    }
    const byTracker = Object.create(null);
    rows.forEach(r => { (byTracker[r.tracker] = byTracker[r.tracker] || []).push(r); });
    const trackers = Object.keys(byTracker).sort();
    let html = "";
    trackers.forEach(trk => {
        const engs = byTracker[trk].sort((a, b) => a.engine.localeCompare(b.engine));
        engs.forEach((r, i) => {
            // The API returns engine IDs, not Race/Hoard roles. Keep custom names.
            const tag = `<span class="mode-tag">${esc(r.engine)}</span>`;
            const ratio = r.cum_downloaded > 0 ? (r.cum_uploaded / r.cum_downloaded).toFixed(2) : "∞";
            html += `<tr>` +
                // The name on every row, shown on the first only: on a phone
                // each row is its own card, and a card without its tracker
                // says nothing.
                `<td><strong${i === 0 ? "" : ' class="trk-cont"'}>${esc(trk)}</strong></td>` +
                `<td>${tag}</td>` +
                `<td>${formatSpeed(r.upload_rate)}</td>` +
                `<td>${formatSpeed(r.download_rate)}</td>` +
                `<td>${Math.round(r.peers)}</td>` +
                `<td>${Math.round(r.active)}/${Math.round(r.torrents)}</td>` +
                `<td>${formatBytes(r.seed_size || 0)}</td>` +
                `<td>${formatBytes(r.cum_uploaded)}</td>` +
                `<td>${formatBytes(r.cum_downloaded)}</td>` +
                `<td>${ratio}</td>` +
                `</tr>`;
        });
    });
    if (html === _trkStatsSig) return;
    _trkStatsSig = html;
    tbody.innerHTML = html;
    _labelCells("trkstats-table");
}

function _populateTrackerStatsSelect(rows) {
    const sel = document.getElementById("trkstats-select");
    if (!sel) return;
    const trackers = [...new Set(rows.map(r => r.tracker))].sort();
    const sig = trackers.join("|");
    const cur = sel.value;
    if (sig !== _trkSelSig) {
        _trkSelSig = sig;
        sel.innerHTML = trackers.map(t => `<option value="${esc(t)}">${esc(incoTracker(t))}</option>`).join("");
        if (trackers.includes(cur)) sel.value = cur;
    }
    if (sel.value && !_trkStatsChart) loadTrackerStatsChart(sel.value);
}

async function loadTrackerStatsChart(tracker) {
    if (!tracker) return;
    try {
        const end = Math.floor(Date.now() / 1000);
        const start = end - 24 * 3600;
        const rows = await api(`/api/benchmark/trackers/range?start=${start}&end=${end}&tracker=${encodeURIComponent(tracker)}`);
        _renderTrackerStatsChart(rows || []);
    } catch (e) { console.error("Failed to load tracker chart:", e); }
}

function _renderTrackerStatsChart(rows) {
    if (typeof Chart === "undefined") return;
    const tsSet = [...new Set(rows.map(r => r.ts))].sort((a, b) => a - b);
    const byEngine = new Map();
    rows.forEach(r => {
        if (!byEngine.has(r.engine)) byEngine.set(r.engine, new Map());
        byEngine.get(r.engine).set(r.ts, r.upload_rate);
    });
    const labels = tsSet.map(t => new Date(t * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }));
    if (!_trkStatsChart) {
        _trkStatsChart = _mkDualChart("trkstats-chart", "", "#2ea043", "", "#d29922", formatSpeed);
        _trkStatsChart.options.plugins.legend.display = true;
    }
    _trkStatsChart.data.labels = labels;
    // One series per actual engine: custom engines must neither overwrite each
    // other's samples nor be silently folded into a fictitious Race series.
    _trkStatsChart.data.datasets = [...byEngine.keys()].sort().map(engine => {
        let hash = 0;
        for (const c of engine) hash = ((hash * 31) + c.charCodeAt(0)) >>> 0;
        const color = engine === "hoard" ? "#2ea043" : engine === "race" ? "#d29922" : `hsl(${hash % 360}, 65%, 60%)`;
        return {
            label: engine + " ↑",
            data: tsSet.map(ts => byEngine.get(engine).get(ts) ?? null),
            borderColor: color, backgroundColor: color,
            borderWidth: 1.5, pointRadius: 0, pointHitRadius: 10,
            pointHoverRadius: 4, tension: 0.3, fill: false,
        };
    });
    _trkStatsChart.update();
}

function showTrackerForm(host = "", ipmode = "auto", minseed = -1) {
    document.getElementById("trk-host").value = host;
    document.getElementById("trk-passkey").value = "";
    document.getElementById("trk-ipmode").value = ipmode || "auto";
    // Blank, not 0: they mean different things. Blank is "nothing declared",
    // which PROTECTS the torrent from the drain; 0 is "this tracker asks for
    // nothing", which releases it.
    // 4.3 defaulted to 0 here, so "+ Manual host" pre-filled 0 and a Save
    // released every torrent of that tracker to the drain.
    document.getElementById("trk-minseed").value =
        typeof minseed === "number" && minseed >= 0 ? minseed : "";
    document.getElementById("trk-result").style.display = "none";
    document.getElementById("trk-form").style.display = "block";
    // The format move is only for an existing row (editTracker shows it).
    document.getElementById("trk-fmt-wrap").style.display = "none";
    document.getElementById("trk-fmt-box").style.display = "none";
    document.getElementById("trk-fmt-from").value = "";
    document.getElementById("trk-fmt-to").value = "";
    document.getElementById("trk-fmt-preview").style.display = "none";
    _trkEditing = "";
    _trkWatchMove(false);
}
function hideTrackerForm() { document.getElementById("trk-form").style.display = "none"; }
// The host the form was opened on by Edit. Changing the Host field of an
// existing row can only mean the tracker moved: Save then moves its torrents.
// "+ Manual host" leaves it empty, so typing a host there still just names
// the host the settings are for.
let _trkEditing = "";
function editTracker(host, ipmode, minseed) {
    showTrackerForm(host, ipmode, minseed);
    _trkEditing = host;
    document.getElementById("trk-fmt-wrap").style.display = "";
}
// Changing the shape of the announce URL (the passkey moving from the query to
// the path, say) rather than only its host: the same background job, with two
// templates. The old format is prefilled from a real URL of the host, the key
// replaced by {passkey}, when it can be told; the server never sends the key.
function _trkFmtOpen() { return document.getElementById("trk-fmt-box").style.display !== "none"; }
async function toggleTrackerFormat() {
    const box = document.getElementById("trk-fmt-box");
    const open = box.style.display === "none";
    box.style.display = open ? "block" : "none";
    const from = document.getElementById("trk-fmt-from");
    if (!open || from.value || !_trkEditing) return;
    try {
        const g = await api("/api/trackers/rehost/format?host=" + encodeURIComponent(_trkEditing));
        if (g.format && !from.value) from.value = g.format;
    } catch (e) { /* the operator types it */ }
}
function _trkFmtBody(dry) {
    return {
        from_template: document.getElementById("trk-fmt-from").value.trim(),
        to_template: document.getElementById("trk-fmt-to").value.trim(),
        dry_run: dry,
    };
}
function _trkFmtPost(dry) {
    return api("/api/trackers/rehost", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(_trkFmtBody(dry)) });
}
// What a dry run found, as text: counts, then samples with every value cut.
function _trkFmtSummary(d) {
    let msg = t("{n} torrents would change, {m} torrents on the old host do not match the old format and stay as they are.", { n: d.torrents, m: d.unmatched });
    for (const x of d.samples || []) msg += "\n" + x.before + "\n  -> " + x.after;
    return msg;
}
async function previewTrackerFormat() {
    const box = document.getElementById("trk-fmt-preview");
    try {
        const d = await _trkFmtPost(true);
        box.textContent = _trkFmtSummary(d);
        box.className = "result-msg " + (d.torrents ? "success" : "error");
    } catch (e) {
        box.textContent = t("Error: {msg}", { msg: e.message });
        box.className = "result-msg error";
    }
    box.style.display = "block";
}
// Ask, then start the format move. Same answers as moveTrackerTorrents, but
// "none" is a refusal here: nothing fits the old format, so there is no
// settings-only save to go on with.
async function reformatTrackerTorrents() {
    try {
        const dry = await _trkFmtPost(true);
        if (!dry.torrents) {
            _trkMoveStatus(t("No torrent has an announce URL in the old format."), "error");
            return false;
        }
        const ok = await hydraConfirm(
            t("Change the announce format"),
            _trkFmtSummary(dry) + "\n\n" + t("Rewrite {n} torrents? This runs in the background and can take several minutes.", { n: dry.torrents }),
            t("Rewrite torrents"));
        if (!ok) return false;
        await _trkFmtPost(false);
        _trkMoveStatus(t("Move started."), "");
        _trkWatchMove(true);
        return "moved";
    } catch (e) { _trkMoveStatus(t("Error: {msg}", { msg: e.message }), "error"); return false; }
}
function _trkResult(msg, ok) {
    const r = document.getElementById("trk-result");
    r.textContent = msg; r.className = "result-msg " + (ok ? "success" : "error"); r.style.display = "block";
}
// Which identity this torrent last told a tracker, and which one it will use
// next. They differ for a while after an override is saved, because the switch
// happens at the torrent's next announce -- showing both is how an operator
// tells "not applied yet" from "not applied at all".
// Pulled when a detail panel opens: the identity a torrent announced with is
// per torrent, so it cannot come from the list payload shared by all of them.
async function loadPeerIdState(infoHash, boxId, agent) {
    const box = document.getElementById(boxId);
    if (!box) return;
    box.innerHTML = "";
    try {
        const q = agent && agent !== "local" ? `?agent=${encodeURIComponent(agent)}` : "";
        const res = await api(`/api/torrents/${infoHash}/trackers${q}`);
        renderPeerIdState(res, boxId);
    } catch (e) {
        // A torrent the engine no longer holds: leave the row empty rather
        // than claiming an identity we cannot read.
    }
}

function renderPeerIdState(res, boxId) {
    const box = document.getElementById(boxId);
    if (!box) return;
    const announced = res.announced_peer_id;
    const next = res.next_peer_id;

    if (!announced) {
        box.innerHTML = '<span class="sr-desc">'
            + t("Not announced yet since this engine started.")
            + (next ? " " + t("Will announce as") + ' <code>' + esc(next) + "</code>" : "")
            + "</span>";
        return;
    }

    const when = res.announced_at ? " (" + relTime(res.announced_at) + ")" : "";
    let html = '<div class="pid-row"><span class="pid-label">' + t("Announced as") + "</span>"
        + '<code class="pid-val">' + esc(announced) + "</code>"
        + '<span class="sr-desc">' + esc(when) + "</span></div>";

    if (res.peer_id_pending && next) {
        html += '<div class="pid-row pid-pending"><span class="pid-label">' + t("Next announce") + "</span>"
            + '<code class="pid-val">' + esc(next) + "</code>"
            + '<span class="sr-desc">' + t("changes at the next announce") + "</span></div>";
    }
    box.innerHTML = html;
}

/// "2 min ago" for a unix timestamp in seconds.
function relTime(secs) {
    const d = Math.max(0, Math.floor(Date.now() / 1000 - secs));
    if (d < 60) return t("just now");
    if (d < 3600) return t("{n} min ago", { n: Math.floor(d / 60) });
    if (d < 86400) return t("{n} h ago", { n: Math.floor(d / 3600) });
    return t("{n} d ago", { n: Math.floor(d / 86400) });
}

function _trkHost() { return document.getElementById("trk-host").value.trim(); }
async function saveTracker() {
    const typed = _trkHost();
    if (!typed) { _trkResult(t("Host required"), false); return; }
    // A port typed with a new host goes into the announce URLs; the settings
    // are keyed by the host alone.
    let host = typed.replace(/:\d+$/, "");
    if (_trkEditing && _trkFmtOpen() && (document.getElementById("trk-fmt-from").value.trim() || document.getElementById("trk-fmt-to").value.trim())) {
        // A format move: the hosts come from the formats, not from the field.
        if (typed.toLowerCase() !== _trkEditing.toLowerCase()) {
            _trkResult(t("Change either the host or the announce format, not both at once."), false);
            return;
        }
        if (await reformatTrackerTorrents() === false) return;
        const m = /^[a-z]+:\/\/([^\/?#:]+)/i.exec(document.getElementById("trk-fmt-to").value.trim());
        // Started: a second Save must not ask for it again.
        document.getElementById("trk-fmt-from").value = "";
        document.getElementById("trk-fmt-to").value = "";
        document.getElementById("trk-fmt-box").style.display = "none";
        document.getElementById("trk-fmt-preview").style.display = "none";
        if (m) {
            host = m[1].toLowerCase();
            document.getElementById("trk-host").value = host;
            _trkEditing = host;
        }
    } else
    // Host names are not case-sensitive: a change of case alone moves nothing.
    if (_trkEditing && typed.toLowerCase() !== _trkEditing.toLowerCase()) {
        // Declined or failed: nothing is saved. No torrent on the old host:
        // the settings are simply saved for the new name, as before.
        if (await moveTrackerTorrents(_trkEditing, typed) === false) return;
        _trkEditing = host;
    }
    try {
        const pk = document.getElementById("trk-passkey").value.trim();
        if (pk) await api("/api/announce/passkeys", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ host, passkey: pk }) });
        await api("/api/announce/ip-modes", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ host, mode: document.getElementById("trk-ipmode").value }) });
        // An emptied field CLEARS the declaration; it used to send nothing,
        // so the old value stayed and the form lied about what was saved.
        const rawMin = document.getElementById("trk-minseed").value.trim();
        const minBody = rawMin === ""
            ? { host, clear: true }
            : { host, hours: parseInt(rawMin, 10) || 0 };
        await api("/api/announce/min-seed", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(minBody) });
        _trackersSig = "";
        // An override reaches a torrent at ITS next announce, not now. Saying
        // so here is the difference between "it did not work" and "not yet".
        _trkResult(t("Saved. Each torrent switches at its next announce, so the change spreads over one announce interval. The detail panel of a torrent shows which identity it last announced with."), true);
        await updateTrackers();
    } catch (e) { _trkResult(t("Error: {msg}", { msg: e.message }), false); }
}
// Moving every torrent of a host to a new one is a background job; this form
// starts it and shows how far it has got.
let _trkMoveWatching = false;
let _trkMoveJob = "";
function _trkMoveStatus(msg, kind) {
    const r = document.getElementById("trk-move-status");
    r.textContent = msg; r.className = "result-msg " + (kind || ""); r.style.display = msg ? "block" : "none";
}
async function _trkWatchMove(announceEnd) {
    if (_trkMoveWatching) return;
    _trkMoveWatching = true;
    const cancelRow = document.getElementById("trk-move-actions");
    try {
        for (;;) {
            const j = await api("/api/trackers/rehost");
            const live = j.state === "queued" || j.state === "running" || j.state === "cancelling";
            _trkMoveJob = live ? j.job_id : "";
            cancelRow.style.display = live ? "" : "none";
            if (live) {
                _trkMoveStatus(t("Moving torrents: {done} of {total} done.", { done: j.done, total: j.total }), "");
                await new Promise(r => setTimeout(r, 2000));
                continue;
            }
            if (!announceEnd) { if (j.state === "none") _trkMoveStatus("", ""); break; }
            if (j.state === "done") {
                const note = j.note ? " " + j.note.charAt(0).toUpperCase() + j.note.slice(1) + "." : "";
                const done = j.mode === "format"
                    ? t("Done: {changed} torrents moved to the new announce format, {unmatched} left as they were (their URL does not fit the old format), {skipped} skipped (no stored .torrent yet), {failed} failed.", { changed: j.changed, unmatched: j.unmatched || 0, skipped: j.skipped, failed: j.failed })
                    : t("Done: {changed} torrents moved to the new host, {skipped} skipped (no stored .torrent yet), {failed} failed.", { changed: j.changed, skipped: j.skipped, failed: j.failed });
                _trkMoveStatus(done + note, j.failed ? "error" : "success");
            } else {
                _trkMoveStatus(t("Stopped: {msg}", { msg: j.error || j.state }), "error");
            }
            _trackersSig = "";
            await updateTrackers();
            break;
        }
    } catch (e) {
        _trkMoveStatus(t("Error: {msg}", { msg: e.message }), "error");
    } finally {
        _trkMoveWatching = false;
    }
}
// Ask, then start the move of every torrent of `from` to `to`. "moved" once
// the job is started (the progress line follows it from there), "none" when
// no torrent announces to `from` -- a host known only by its settings, whose
// Save goes on as before the move existed -- and false when the operator
// declined or the request failed.
async function moveTrackerTorrents(from, to) {
    const post = dry => api("/api/trackers/rehost", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ from, to, dry_run: dry }) });
    try {
        const dry = await post(true);
        if (!dry.torrents) return "none";
        const ok = await hydraConfirm(
            t("Move torrents to a new host"),
            t("Move {n} torrents from {from} to {to}? Each keeps its passkey and path. This runs in the background and can take several minutes.", { n: dry.torrents, from, to }),
            t("Move torrents"));
        if (!ok) return false;
        await post(false);
        _trkMoveStatus(t("Move started."), "");
        _trkWatchMove(true);
        return "moved";
    } catch (e) { _trkMoveStatus(t("Error: {msg}", { msg: e.message }), "error"); return false; }
}
async function cancelTrackerMove() {
    if (!_trkMoveJob) return;
    try { await api("/api/jobs/" + encodeURIComponent(_trkMoveJob), { method: "DELETE" }); }
    catch (e) { _trkMoveStatus(t("Error: {msg}", { msg: e.message }), "error"); }
}
async function clearTrackerPasskey() {
    const host = _trkHost();
    if (!host) { _trkResult(t("Host required"), false); return; }
    try { await api("/api/announce/passkeys", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ host, passkey: "" }) }); hideTrackerForm(); await updateTrackers(); }
    catch (e) { _trkResult(t("Error: {msg}", { msg: e.message }), false); }
}

// Local engines are added and deleted from the Nodes screen (the engine rows
// under this node); the Agents-table copy of that button went with its table.

async function restartHydra(){
    if(!await hydraConfirm(t("Restart Hydranos to apply the changes? (~40s)"))) return;
    try{ await api("/api/restart", {method:"POST"}); }catch(err){}
    hydraNotify(t("Restarting, reconnect in ~40s."));
}


// ── Resizable torrent table columns (drag the right edge; widths persist) ──
//
// Two things have to hold for a drag to move ONE column:
//
//  1. Every column must carry a pinned width. renderTableHeader only emits
//     `data-col` for SORTABLE columns, so selecting on it missed Tags, which
//     stayed elastic and became the table's shock absorber: it soaked up each
//     resize and collapsed to zero before the real columns began to give way.
//     `data-colid` is emitted for every column, so that is the key.
//
//  2. The table must not be pinned to `width: 100%`. Under `table-layout:
//     fixed` a percentage width makes the column widths a RATIO of the
//     container, not pixels -- so widening one column necessarily takes the
//     pixels from the others. An explicit total lets the table grow instead,
//     and the page scrolls sideways as it already does when the columns are
//     naturally wider than the window.
//
// The trade this makes: shrinking columns can leave the table narrower than
// the viewport instead of stretching to fill it. Filling would mean scaling
// the columns back up, which is the very behaviour being removed.
function initResizableColumns(table, key) {
    if (!table || table._colResizeInit) return;
    // ⚠ Saved widths are DESKTOP widths, in pixels, and restoring them also
    // switches the table to `table-layout: fixed` with a pinned total. On a
    // 390px screen that pins a 1700px table and undoes the narrow column set.
    // Dragging a 6px grip with a thumb is not a gesture that exists either.
    if (_colsAreMobile()) {
        table.style.tableLayout = "";
        table.style.width = "";
        table.querySelectorAll("thead th").forEach(th => { th.style.width = ""; });
        table._colFixed = false;
        return;
    }
    table._colResizeInit = true;
    const ths = Array.from(table.querySelectorAll("thead th[data-colid], thead th[data-col]"));
    if (!ths.length) return;
    const colKey = th => th.dataset.colid || th.dataset.col;

    // Called on mousedown, so the table is on screen and measurable.
    const goFixed = () => {
        if (table._colFixed) return;
        const w = ths.map(th => th.offsetWidth);
        const total = table.offsetWidth;
        ths.forEach((th, i) => { if (!th.style.width) th.style.width = w[i] + "px"; });
        if (!table.style.width) table.style.width = total + "px";
        table.style.tableLayout = "fixed";
        table._colFixed = true;
    };

    // Restore saved widths. A column with none -- one just turned on from the
    // column menu -- gets its fitted width, and the total is recomputed from
    // the columns shown NOW. The table element outlives a header rebuild, so
    // the old pinned total used to stay: the fixed layout handed the new
    // column what was left of it, which was 0px (Save Path, Hardlinks).
    const saved = JSON.parse(localStorage.getItem(key) || "{}");
    if (ths.some(th => saved[colKey(th)])) {
        const widths = ths.map((th, i) => saved[colKey(th)] || _fitColWidth(table, th, i));
        ths.forEach((th, i) => { th.style.width = widths[i] + "px"; });
        table.style.tableLayout = "fixed";
        table.style.width = widths.reduce((a, b) => a + b, 0) + "px";
        table._colFixed = true;
    } else {
        table.style.tableLayout = "";
        table.style.width = "";
        table._colFixed = false;
    }

    // Fit every column to its content and keep the result, as a drag does.
    const fitAll = () => {
        const box = table.parentElement || table;
        // The name where there is one; otherwise the first column (a peer's IP).
        const grow = Math.max(0, ths.findIndex(th => colKey(th) === "name"));
        const widths = _fitToWidth(ths.map((th, i) => _fitColWidth(table, th, i)), box.clientWidth, grow);
        const apply = () => {
            ths.forEach((th, i) => { th.style.width = widths[i] + "px"; });
            table.style.width = widths.reduce((a, b) => a + b, 0) + "px";
        };
        table.style.tableLayout = "fixed";
        apply();
        // Measured, not computed: borders and rounding put a filled table a
        // pixel past its container, and that pixel is a horizontal scrollbar.
        const over = table.offsetWidth - box.clientWidth;
        if (grow >= 0 && over > 0 && over < widths[grow] - _FIT_MIN) {
            widths[grow] -= over;
            apply();
        }
        table._colFixed = true;
        const s = JSON.parse(localStorage.getItem(key) || "{}");
        ths.forEach((th, i) => { s[colKey(th)] = widths[i]; });
        localStorage.setItem(key, JSON.stringify(s));
    };

    ths.forEach(th => {
        if (getComputedStyle(th).position === "static") th.style.position = "relative";
        const grip = document.createElement("div");
        grip.className = "col-grip";
        grip.title = t("Drag to resize, double-click to fit every column");
        grip.addEventListener("click", e => e.stopPropagation()); // never trigger sort
        grip.addEventListener("dblclick", e => { e.preventDefault(); e.stopPropagation(); fitAll(); });
        grip.addEventListener("mousedown", e => {
            e.preventDefault();
            e.stopPropagation();
            goFixed();
            const startX = e.pageX, startW = th.offsetWidth, startTableW = table.offsetWidth;
            const move = ev => {
                const w = Math.max(40, startW + ev.pageX - startX);
                th.style.width = w + "px";
                // Give the table the same delta, so the width comes from the
                // page rather than from the neighbouring columns.
                table.style.width = (startTableW + (w - startW)) + "px";
            };
            const up = () => {
                document.removeEventListener("mousemove", move);
                document.removeEventListener("mouseup", up);
                document.body.style.cursor = "";
                // Persist every column, not just the dragged one, so the next
                // restore has a complete set and can pin the total itself.
                const s = JSON.parse(localStorage.getItem(key) || "{}");
                ths.forEach(x => { s[colKey(x)] = x.offsetWidth; });
                localStorage.setItem(key, JSON.stringify(s));
            };
            document.addEventListener("mousemove", move);
            document.addEventListener("mouseup", up);
            document.body.style.cursor = "col-resize";
        });
        th.appendChild(grip);
    });
}
/// The width column `i` needs to show its header and every rendered row whole.
///
/// Measured as TEXT on a canvas, not read back from the layout: under a fixed
/// layout a cell is as wide as it was told to be, and a table in a hidden tab
/// measures 0 everywhere. Rows are the ones on screen -- the list is paged, so
/// that is what the operator is looking at. Bounded so that one 300-character
/// release name cannot push every other column off the page.
const _FIT_MIN = 48, _FIT_MAX = 560;
let _fitCanvas = null;
function _fitColWidth(table, th, i) {
    const ctx = (_fitCanvas = _fitCanvas || document.createElement("canvas")).getContext("2d");
    const px = v => parseFloat(v) || 0;
    // An element's horizontal box around its content: padding, border, margin.
    const box = cs => px(cs.paddingLeft) + px(cs.paddingRight) + px(cs.borderLeftWidth)
        + px(cs.borderRightWidth) + px(cs.marginLeft) + px(cs.marginRight);
    // The width `el`'s content asks for, walked node by node: a badge has its
    // own font and padding, and measuring the cell's text in the cell's font
    // cut "seeding" to "seedi..." (reported 2026-10-03). Inline children sit
    // side by side and add up; block ones stack, so the widest wins.
    const contentW = el => {
        const cs = getComputedStyle(el);
        let inline = 0, block = 0;
        for (const n of el.childNodes) {
            if (n.nodeType === Node.TEXT_NODE) {
                let s = n.textContent.replace(/\s+/g, " ");
                if (!s.trim()) continue;
                // What CSS draws, not what the DOM holds: headers are
                // uppercased and letter-spaced, and measuring "Progress" for
                // "PROGRESS" cut it to "PROGRE...".
                if (cs.textTransform === "uppercase") s = s.toUpperCase();
                else if (cs.textTransform === "lowercase") s = s.toLowerCase();
                ctx.font = `${cs.fontStyle} ${cs.fontWeight} ${cs.fontSize} ${cs.fontFamily}`;
                inline += ctx.measureText(s).width + s.length * (px(cs.letterSpacing) || 0);
            } else if (n.nodeType === Node.ELEMENT_NODE) {
                const ccs = getComputedStyle(n);
                if (ccs.display === "none" || n.classList.contains("col-grip")) continue;
                const w = contentW(n) + box(ccs);
                if (ccs.display.startsWith("inline")) inline += w; else block = Math.max(block, w);
            }
        }
        return Math.max(inline, block);
    };
    const cellW = el => { const cs = getComputedStyle(el); return contentW(el) + px(cs.paddingLeft) + px(cs.paddingRight); };
    // The header also carries the sort arrow and the grip.
    let w = cellW(th) + 18;
    const cols = th.parentElement.children.length;
    for (const row of (table.tBodies[0] ? table.tBodies[0].rows : [])) {
        // Spacer and "empty list" rows span the table; their text is not a cell's.
        if (row.cells.length !== cols) continue;
        const td = row.cells[i];
        // A progress bar has no text worth measuring but needs room to read.
        const floor = td.querySelector(".progress-bar") ? 90 : 0;
        w = Math.max(w, cellW(td) + 4, floor);
    }
    return Math.round(Math.min(_FIT_MAX, Math.max(_FIT_MIN, w)));
}
/// Shrink fitted widths into `room` pixels, taking only from the long columns.
/// When they come to LESS than the room, column `grow` (the name) takes the
/// rest: a fitted table narrower than the screen left an empty band on the
/// right, and the name is the one column that always has more to show.
///
/// Every column at its content width can come to far more than the screen (a
/// name and a path at their cap alone are 1 100px). The short columns -- a
/// size, a ratio, a date -- are already as narrow as they can be read, so the
/// excess comes out of what sits above `_FIT_KEEP`, in proportion to how far
/// above it each one is. When even that is not enough the table scrolls.
const _FIT_KEEP = 200;
function _fitToWidth(widths, room, grow) {
    const total = widths.reduce((a, b) => a + b, 0);
    if (!room || total === room) return widths;
    if (total < room) {
        if (grow == null || grow < 0) return widths;
        return widths.map((w, i) => i === grow ? w + room - total : w);
    }
    const spare = widths.map(w => Math.max(0, w - _FIT_KEEP));
    const pool = spare.reduce((a, b) => a + b, 0);
    if (!pool) return widths;
    const cut = Math.min(pool, total - room);
    return widths.map((w, i) => Math.round(w - cut * spare[i] / pool));
}
function initTorrentColumnResizers() {
    initResizableColumns(document.getElementById("race-table"), "hydra_cols_race");
    initResizableColumns(document.getElementById("hoard-table"), "hydra_cols_hoard");
}
if (document.readyState !== "loading") initTorrentColumnResizers();
else document.addEventListener("DOMContentLoaded", initTorrentColumnResizers);


// ─── Piece availability map (restored: dropped by the 2026-07-10 overview
// refactor, which broke the torrent detail panel with a ReferenceError). ───
function renderPieceMap(piecesHave, piecesAvail, canvasId, infoId, cardId, piecesTotal) {
    const card = document.getElementById(cardId || "detail-pieces-card");
    const canvas = document.getElementById(canvasId);
    const info = document.getElementById(infoId);

    // Since 4.6.1 the detail carries a COUNT of held pieces, not a bitfield.
    // Read as an array it threw on `.filter`, the panel's catch swallowed it,
    // and every field drawn after the map (speeds, peers, sizes) stayed empty
    // for any torrent holding a piece. A count draws one bar, have vs missing.
    if (typeof piecesHave === "number") {
        const total = Number(piecesTotal) || 0;
        if (total <= 0) {
            if (card) card.style.display = "none";
            return;
        }
        if (card) card.style.display = "";
        const have = Math.min(piecesHave, total);
        if (info) info.textContent = t("({have}/{total}, {missing} missing)", { have: have, total: total, missing: total - have });
        if (!canvas) return;
        const ctx = canvas.getContext("2d");
        const width = canvas.parentElement.clientWidth - 16;
        canvas.width = width;
        canvas.height = 40;
        ctx.clearRect(0, 0, width, 40);
        const split = Math.round(width * have / total);
        ctx.fillStyle = "#2ecc71";
        ctx.fillRect(0, 0, split, 40);
        ctx.fillStyle = "#555";
        ctx.fillRect(split, 0, width - split, 40);
        return;
    }

    if (!piecesHave || piecesHave.length === 0) {
        if (card) card.style.display = "none";
        return;
    }
    if (card) card.style.display = "";

    const total = piecesHave.length;
    const have = piecesHave.filter(p => p === 1).length;
    const missing = total - have;
    if (info) info.textContent = t("({have}/{total}, {missing} missing)", { have: have, total: total, missing: missing });

    if (!canvas) return;
    const ctx = canvas.getContext("2d");
    const width = canvas.parentElement.clientWidth - 16;
    canvas.width = width;
    canvas.height = 40;
    ctx.clearRect(0, 0, width, 40);

    for (let x = 0; x < width; x++) {
        const startPiece = Math.floor(x * total / width);
        const endPiece = Math.floor((x + 1) * total / width);
        if (startPiece >= total) break;

        let colHave = 0;
        let colTotal = Math.max(endPiece - startPiece, 1);
        let maxAvail = 0;

        for (let p = startPiece; p < endPiece && p < total; p++) {
            if (piecesHave[p]) colHave++;
            if (piecesAvail && piecesAvail[p] !== undefined) {
                maxAvail = Math.max(maxAvail, piecesAvail[p]);
            }
        }

        const ratio = colHave / colTotal;

        if (ratio >= 1) {
            ctx.fillStyle = "#2ecc71";
        } else if (ratio > 0) {
            ctx.fillStyle = "#f39c12";
        } else {
            if (maxAvail === 0) {
                ctx.fillStyle = "#e74c3c";
            } else if (maxAvail <= 2) {
                ctx.fillStyle = "#e67e22";
            } else {
                ctx.fillStyle = "#555";
            }
        }

        ctx.fillRect(x, 0, 1, 40);
    }
}

// ─── Data-driven table columns: order (drag) + visibility + sort ────────────
// Each column: {id, label, sort (sort key or null), render(t)->"<td>..."}. The
// header and every row are rendered from this list in the user's saved order,
// so dragging a header reorders the whole column and hiding one drops it. Both
// are persisted per-table in localStorage (hydra_colcfg_<table>).
//
// `hidden: true` marks an optional column: off until the operator turns it on
// from the column menu, including for a saved config that predates it -- a new
// column must not widen every existing table on upgrade.
function PEER_COLS() {
    return [
        { id: "ip", label: "IP", sort: "ip", mobile: true, render: p => `<td title="${esc(incoIP(p.ip) + ":" + p.port)}">${esc(incoIP(p.ip))}:${esc(p.port)}</td>` },
        { id: "client", label: "Client", sort: "client", render: p => `<td>${esc(p.client || "-")}</td>` },
        { id: "progress", label: "Progress", sort: "progress", mobile: true, render: p => `<td>${((p.progress || 0) * 100).toFixed(0)}%</td>` },
        { id: "dl", label: "Down", sort: "dl", mobile: true, render: p => `<td>${formatSpeed(peerRate(p, "dl"))}</td>` },
        { id: "ul", label: "Up", sort: "ul", mobile: true, render: p => `<td>${formatSpeed(peerRate(p, "ul"))}</td>` },
        { id: "downloaded", label: "Downloaded", sort: "downloaded", render: p => `<td>${formatBytes(p.total_download || 0)}</td>` },
        { id: "uploaded", label: "Uploaded", sort: "uploaded", render: p => `<td>${formatBytes(p.total_upload || 0)}</td>` },
        { id: "flags", label: "Flags", sort: "flags", render: p => `<td>${peerFlags(p) || "-"}</td>` },
        { id: "ban", label: "Ban", sort: null, render: p => `<td><button class="btn-small" title="${esc(t("Ban this address: disconnected now, refused from now on"))}" data-ip="${esc(p.ip)}" data-on-click="banPeer(this.dataset.ip)">${esc(t("Ban"))}</button></td>` },
    ];
}
// The DHT's estimate of a swarm (BEP 33): "-" when there is none, "≥ N" when
// the filter is full and N is only a floor.
function _dhtEstimateText(n, saturated) {
    if (n === null || n === undefined) return "\u2014";
    return (saturated ? "\u2265 " : "") + n;
}

// A Seeds / Leechers cell of the torrent list. The trackers' figure, always;
// the DHT's estimate only when no tracker has answered with a count (a tracker
// that said 0 is a real 0), marked with an asterisk, "≥2000*" when saturated.
// The sort stays on the trackers' figures.
function _swarmCell(t, which) {
    const own = t["swarm_" + which];
    const est = t["dht_swarm_" + which];
    if (est !== null && est !== undefined && t.swarm_counted === false) {
        return `<td title="DHT estimate (no tracker count)">${esc((t.dht_swarm_saturated ? "\u2265" : "") + est)}*</td>`;
    }
    return `<td>${esc(own ?? "-")}</td>`;
}

const TABLE_COLS = {
    "hoard-table": [
        { id: "name", label: "Name", sort: "name", mobile: true, render: t => `<td title="${esc(t.torrent_error ? (t.torrent_error_msg || 'Torrent error') : (t.tracker_error ? incoMsg(trackerErrorText(t.tracker_error_msg || 'Tracker error')) : t.info_hash))}">${esc(incoName(t))}${t.tracker_error ? ' <span class="tracker-warn">!</span>' : ''}${t.torrent_error ? ' <span class="torrent-err-badge">ERR</span>' : ''}${(() => {
            // The reason under the name, so a torrent in error is readable
            // without hovering; a torrent error outranks a tracker one.
            const m = t.torrent_error ? (t.torrent_error_msg || 'Torrent error') : (t.tracker_error ? incoMsg(trackerErrorText(t.tracker_error_msg || 'Tracker error')) : '');
            return m ? `<div class="name-err${t.torrent_error ? '' : ' tracker'}" title="${esc(m)}">${esc(m)}</div>` : '';
        })()}</td>` },
        { id: "total_size", label: "Size", sort: "total_size", render: t => `<td>${t.total_size ? formatBytes(t.total_size) : "-"}</td>` },
        { id: "state", label: "State", sort: "state", mobile: true, render: t => { const d = displayState(t); return `<td><span class="state-badge ${d.cls}" title="${esc(d.title)}">${esc(d.label)}</span></td>`; } },
        { id: "progress", label: "Progress", sort: "progress", mobile: true, render: t => { const pct = _pctText(_barProgress(t)); return `<td><div class="progress-bar"><div class="progress-fill" style="width:${pct}%"></div></div><div class="progress-text">${pct}%</div></td>`; } },
        { id: "swarm_seeds", label: "Seeds", sort: "swarm_seeds", render: t => _swarmCell(t, "seeds") },
        { id: "swarm_leechers", label: "Leechers", sort: "swarm_leechers", render: t => _swarmCell(t, "leechers") },
        { id: "download_rate", label: "Down", sort: "download_rate", render: t => `<td>${formatSpeed(t.download_rate ?? 0)}</td>` },
        { id: "upload_rate", label: "Up", sort: "upload_rate", mobile: true, render: t => `<td>${formatSpeed(t.upload_rate)}</td>` },
        { id: "total_upload", label: "Uploaded", sort: "total_upload", mobile: true, render: t => `<td>${t.total_upload == null ? "-" : formatBytes(t.total_upload)}</td>` },
        { id: "ratio", label: "Ratio", sort: "ratio", render: t => `<td>${displayRatio(t).toFixed(2)}</td>` },
        { id: "tracker_host", label: "Tracker", sort: "tracker_host", render: t => `<td>${esc(incoTracker(t.tracker_host) || "-")}</td>` },
        { id: "category", label: "Category", sort: "category", render: t => `<td>${esc(incoCat(t.category))}</td>` },
        { id: "save_path", label: "Save Path", sort: null, hidden: true, render: t => `<td class="col-path" title="${esc(t.save_path || "")}">${esc(t.save_path || "-")}</td>` },
        // Every other name of these files, our own cross-seeds included: the raw
        // `link_count` (nlink) minus the file itself. Says "shared", not "safe".
        { id: "link_count", label: "Hardlinks", sort: "link_count", hidden: true, render: _allLinksCell },
        // The link index's answer, as the workflows read it (`external_links`):
        // names of these files held outside the client. null = never measured,
        // which is not 0 -- 0 means only the client holds the data.
        { id: "external_links", label: "External hardlinks", sort: "external_links", hidden: true, render: _hardlinksCell },
        { id: "links_checked_at", label: "Checked", sort: "links_checked_at", hidden: true, render: _linksCheckedCell },
        { id: "tags", label: "Tags", sort: null, render: t => `<td>${(t.tags && t.tags.length) ? esc(t.tags.join(", ")) : "-"}</td>` },
        { id: "added_time", label: "Added", sort: "added_time", render: t => `<td>${formatDate(t.added_time)}</td>` },
        { id: "completed_time", label: "Completed", sort: "completed_time", render: t => `<td>${formatDate(t.completed_time)}</td>` },
        // "Location", not "Agent": the value is `local-<engine>` for a row held here
        // and the NODE name for one held elsewhere, so it answers "where does this
        // torrent live" across both levels of the model. Unifying the two spellings
        // is a separate decision -- a node does not know its own name today.
        { id: "agent", label: "Location", sort: "agent", render: t => `<td>${esc(_locationLabel(t.agent))}</td>` },
    ],
    // The detail panels' peer lists. `p` is the peer: `t` is the translation
    // function and must not be shadowed.
    "detail-peers-table": PEER_COLS(),
    "h-detail-peers-table": PEER_COLS(),
    "race-table": [
        { id: "name", label: "Name", sort: "name", mobile: true, render: t => `<td title="${esc(t.info_hash)}">${esc(incoName(t))}${t.tracker_error ? ' <span class="tracker-warn" title="Tracker error">!</span>' : ''}${t.injected_peers ? ` <span class="uploader-badge ${t.injection_hit ? 'injection-hit' : ''}" title="Uploader: ${esc(t.uploader)} - ${esc(t.injected_peers)} peers injected${t.injection_hit ? ' HIT' : ''}">${t.injection_hit ? '&#9889;&#10003;' : '&#9889;'}${esc(t.injected_peers)}</span>` : ''}</td>` },
        { id: "total_size", label: "Size", sort: "total_size", render: t => `<td>${t.total_size ? formatBytes(t.total_size) : "-"}</td>` },
        { id: "progress", label: "Progress", sort: "progress", mobile: true, render: t => { const pct = _pctText(_barProgress(t)); return `<td><div class="progress-bar"><div class="progress-fill" style="width:${pct}%"></div></div><div class="progress-text">${pct}%</div></td>`; } },
        { id: "swarm_seeds", label: "Seeds", sort: "swarm_seeds", render: t => _swarmCell(t, "seeds") },
        { id: "swarm_leechers", label: "Leechers", sort: "swarm_leechers", render: t => _swarmCell(t, "leechers") },
        { id: "download_rate", label: "Down", sort: "download_rate", mobile: true, render: t => `<td>${formatSpeed(t.download_rate)}</td>` },
        { id: "upload_rate", label: "Up", sort: "upload_rate", mobile: true, render: t => `<td>${formatSpeed(t.upload_rate)}</td>` },
        { id: "total_upload", label: "Uploaded", sort: "total_upload", mobile: true, render: t => `<td>${t.total_upload == null ? "-" : formatBytes(t.total_upload)}</td>` },
        { id: "ratio", label: "Ratio", sort: "ratio", render: t => `<td>${displayRatio(t).toFixed(2)}</td>` },
        { id: "tracker_host", label: "Tracker", sort: "tracker_host", render: t => `<td>${esc(incoTracker(t.tracker_host) || "-")}</td>` },
        { id: "save_path", label: "Save Path", sort: null, hidden: true, render: t => `<td class="col-path" title="${esc(t.save_path || "")}">${esc(t.save_path || "-")}</td>` },
        { id: "added_time", label: "Added", sort: "added_time", render: t => `<td>${formatDate(t.added_time)}</td>` },
        { id: "completed_time", label: "Completed", sort: "completed_time", render: t => `<td>${formatDate(t.completed_time)}</td>` },
        // "Location", not "Agent": the value is `local-<engine>` for a row held here
        // and the NODE name for one held elsewhere, so it answers "where does this
        // torrent live" across both levels of the model. Unifying the two spellings
        // is a separate decision -- a node does not know its own name today.
        { id: "agent", label: "Location", sort: "agent", render: t => `<td>${esc(_locationLabel(t.agent))}</td>` },
    ],
};
// A header sorts through the function its table names, found from the header
// itself: the attribute carries nothing but the element.
function _sortColumn(th) {
    for (let el = th; el; el = el.parentElement) {
        const fn = _COL_SORTFN[el.id];
        if (fn) { window[fn](th); return; }
    }
}
const _COL_SORTFN = { "hoard-table": "sortHoard", "race-table": "sortRace", "detail-peers-table": "sortPeers", "h-detail-peers-table": "sortPeers" };

// "Hardlinks" cell. 0 gets its own class: it is the one value that says
// "deleting this torrent loses nothing", and it should not read like any
// other count. "-" when never measured, like every other empty cell.
function _hardlinksCell(r) {
    const n = r.external_links;
    if (typeof n !== "number") return `<td title="${esc(t("Not measured yet"))}">-</td>`;
    if (n === 0) return `<td class="hl-zero" title="${esc(t("Only Hydranos holds these files"))}">0</td>`;
    return `<td title="${esc(t("Names of these files outside Hydranos"))}">${n}</td>`;
}

// "Hardlinks" cell: the other names of the most-linked file, ours included.
// The raw nlink would read 1 for a file with no hardlink at all.
function _allLinksCell(r) {
    const n = r.link_count;
    if (typeof n !== "number") return `<td title="${esc(t("Not measured yet"))}">-</td>`;
    return `<td title="${esc(t("Other names of these files, Hydranos cross-seeds included"))}">${Math.max(0, n - 1)}</td>`;
}

// "Checked" cell: how old the hardlink measurement is, the date in the tooltip.
function _linksCheckedCell(r) {
    const at = r.links_checked_at;
    if (typeof at !== "number" || at <= 0) return `<td title="${esc(t("Not measured yet"))}">-</td>`;
    return `<td title="${esc(formatDate(at))}">${esc(relTime(at))}</td>`;
}

function _colCfg(tableId) {
    const ids = TABLE_COLS[tableId].map(c => c.id);
    let cfg = null;
    try { cfg = JSON.parse(localStorage.getItem("hydra_colcfg_" + tableId) || "null"); } catch (_) { }
    const optional = TABLE_COLS[tableId].filter(c => c.hidden).map(c => c.id);
    if (!cfg || !Array.isArray(cfg.order)) cfg = { order: [], hidden: optional.slice() };
    const known = new Set(ids);
    cfg.order = cfg.order.filter(id => known.has(id));
    cfg.hidden = Array.isArray(cfg.hidden) ? cfg.hidden.filter(id => known.has(id)) : [];
    ids.forEach(id => {
        if (cfg.order.includes(id)) return;
        if (id === "total_upload" && cfg.order.includes("ratio")) cfg.order.splice(cfg.order.indexOf("ratio"), 0, id);
        else cfg.order.push(id);
        if (optional.includes(id) && !cfg.hidden.includes(id)) cfg.hidden.push(id);
    });
    return cfg;
}
function _colSaveCfg(tableId, cfg) { localStorage.setItem("hydra_colcfg_" + tableId, JSON.stringify(cfg)); }
/// The width below which a torrent table keeps only its `mobile` columns.
///
/// Matches the CSS breakpoint: two thresholds that drift apart would hide a
/// column while its header stayed, or the reverse.
const MOBILE_COLS_Q = "(max-width: 768px)";
function _colsAreMobile() {
    return typeof window.matchMedia === "function" && window.matchMedia(MOBILE_COLS_Q).matches;
}

function _visibleCols(tableId) {
    const cfg = _colCfg(tableId);
    const hidden = new Set(cfg.hidden);
    const byId = {}; TABLE_COLS[tableId].forEach(c => byId[c.id] = c);
    const cols = cfg.order.map(id => byId[id]).filter(c => c && !hidden.has(c.id));
    // ⚠ The narrow set is applied HERE and never written back to the saved
    // config: it is a rendering decision, not a preference. Persisting it would
    // silently drop the operator's desktop columns the first time they opened
    // the page on a phone.
    //
    // It also replaces the old CSS, which hid columns by POSITION
    // (`#hoard-table th:nth-child(5)`). That could not work: this table is
    // reorderable by drag and drop and its order is restored from
    // localStorage, so the nth-child rules hid whichever column happened to
    // sit in that slot -- and they still counted twelve columns after three
    // more were added. Measured 2026-09-17 at 390px: the table came to 1702px
    // wide, with `Location`, `Added` and `Completed` fully visible.
    if (!_colsAreMobile()) return cols;
    const narrow = cols.filter(c => c.mobile);
    // A table with nothing marked would render as an empty row rather than a
    // narrow one; falling back to the full set at least keeps it readable by
    // scrolling.
    return narrow.length ? narrow : cols;
}
// Crossing the breakpoint changes which columns exist, and the tables are only
// built when their data arrives -- so a phone turned sideways kept the narrow
// set until the next poll, with a header that no longer matched its rows.
// Listening to the query itself, not to `resize`, fires once per crossing
// instead of on every pixel of a desktop window drag.
if (typeof window.matchMedia === "function") {
    const _mq = window.matchMedia(MOBILE_COLS_Q);
    const _onCross = () => {
        for (const id of ["hoard-table", "race-table", ...PEER_TABLES]) {
            const table = document.getElementById(id);
            if (!table) continue;
            // The resizer caches "already wired" on the element; the column set
            // is about to change under it, so it has to be re-run.
            table._colResizeInit = false;
        }
        // `_rerenderTable` redraws the HEADER as well as the body. Redrawing
        // only the body would leave a header with the old column count over
        // rows with the new one.
        for (const id of ["hoard-table", "race-table", ...PEER_TABLES]) {
            try { _rerenderTable(id); } catch (e) {}
        }
    };
    if (typeof _mq.addEventListener === "function") _mq.addEventListener("change", _onCross);
    else if (typeof _mq.addListener === "function") _mq.addListener(_onCross);
}

// Row cells for a torrent in the current column order (used by the renderers).
function renderRowCells(tableId, row) {
    return _rowCellHtml(tableId, row).join("");
}
function _rowCellHtml(tableId, row) {
    // Each cell carries its column label. On a phone the table turns into one
    // card per torrent (see style.css) and the header is gone, so without this
    // a card would read "61.6%  2.8 MiB/s  0 B/s" with nothing saying which is
    // which. The parameter is `row`, not `t`: `t` is the translation function,
    // and naming the torrent `t` shadowed it here.
    return _visibleCols(tableId).map(c => {
        const html = c.render(row);
        return html.replace("<td", `<td data-label="${esc(t(c.label))}"`);
    });
}

// Draw the torrent rows into a tbody without throwing the old ones away: a row
// is reused when its torrent is still listed, and only the cells whose markup
// changed are replaced. A stream tick that moves a few figures then costs a few
// cell swaps, not 500 rows of innerHTML, and a selected row, a link or a focus
// survives it.
function _patchRows(tbody, rows, mode, tableId) {
    const key = (agent, hash) => (agent || "local") + "|" + hash;
    const old = new Map();
    for (const tr of tbody.children) if (tr.dataset && tr.dataset.hash) old.set(key(tr.dataset.agent, tr.dataset.hash), tr);
    const wanted = new Set();
    rows.forEach((torrent, index) => {
        const k = key(torrent.agent, torrent.info_hash);
        wanted.add(k);
        let tr = old.get(k);
        const cells = _rowCellHtml(tableId, torrent);
        if (!tr) {
            tr = document.createElement("tr");
            tr.className = "t-row clickable";
            tr.dataset.hash = torrent.info_hash;
            tr.dataset.agent = torrent.agent || "local";
            tr.dataset.mode = mode;
            tr.onclick = ev => handleRowClick(ev, tr.dataset.hash, mode);
            tr.oncontextmenu = ev => handleRowContextMenu(ev, tr.dataset.hash, mode);
            tr.innerHTML = cells.join("");
        } else if (tr._cells && tr._cells.length === cells.length) {
            cells.forEach((html, i) => { if (tr._cells[i] !== html) tr.children[i].outerHTML = html; });
        } else {
            tr.innerHTML = cells.join("");
        }
        tr._cells = cells;
        if (tbody.children[index] !== tr) tbody.insertBefore(tr, tbody.children[index] || null);
    });
    for (const [k, tr] of old) if (!wanted.has(k)) tr.remove();
    // Anything left that is not a torrent row (a "no match" placeholder).
    for (let i = tbody.children.length - 1; i >= rows.length; i--) tbody.children[i].remove();
}
function renderTableHeader(tableId, sortCol, sortAsc) {
    const thead = document.querySelector("#" + tableId + " thead");
    if (!thead) return;
    thead.innerHTML = "<tr>" + _visibleCols(tableId).map(c => {
        const sortable = c.sort ? ` data-col="${esc(c.sort)}" data-on-click="_sortColumn(this)"` : "";
        const cls = (c.sort && c.sort === sortCol) ? (sortAsc ? " sort-asc" : " sort-desc") : "";
        return `<th class="col-drag${cls}" draggable="true" data-colid="${c.id}"${sortable}>${esc(t(c.label))}</th>`;
    }).join("") + "</tr>";
    _wireHeaderDnD(tableId);
    // Re-attach the column-width resizers (the innerHTML rebuild dropped them).
    const _rt = document.getElementById(tableId);
    if (_rt) {
        _rt._colResizeInit = false;
        const key = { "hoard-table": "hydra_cols_hoard", "race-table": "hydra_cols_race" }[tableId] || "hydra_cols_" + tableId;
        initResizableColumns(_rt, key);
    }
}
let _colDragId = null;
function _wireHeaderDnD(tableId) {
    const thead = document.querySelector("#" + tableId + " thead");
    if (!thead) return;
    thead.querySelectorAll("th").forEach(th => {
        th.addEventListener("dragstart", e => { _colDragId = th.dataset.colid; e.dataTransfer.effectAllowed = "move"; });
        th.addEventListener("dragover", e => { e.preventDefault(); e.dataTransfer.dropEffect = "move"; th.classList.add("col-drop"); });
        th.addEventListener("dragleave", () => th.classList.remove("col-drop"));
        th.addEventListener("drop", e => {
            e.preventDefault(); th.classList.remove("col-drop");
            const target = th.dataset.colid;
            if (!_colDragId || _colDragId === target) return;
            const cfg = _colCfg(tableId);
            const from = cfg.order.indexOf(_colDragId), to = cfg.order.indexOf(target);
            if (from < 0 || to < 0) return;
            cfg.order.splice(to, 0, cfg.order.splice(from, 1)[0]);
            _colSaveCfg(tableId, cfg);
            _rerenderTable(tableId);
        });
    });
}
function _rerenderTable(tableId) {
    if (tableId === "hoard-table") { renderTableHeader("hoard-table", _hoardSortCol, _hoardSortAsc); renderHoardTable(); }
    else if (tableId === "race-table") { renderTableHeader("race-table", _raceSortCol, _raceSortAsc); updateRaceTorrents(); }
    else if (PEER_TABLES.includes(tableId)) { renderPeerHeader(tableId); renderPeerRows(tableId, _peerLast[tableId]); }
}
function showColumnMenu(ev, tableId) {
    ev.preventDefault();
    document.querySelectorAll(".col-menu").forEach(m => m.remove());
    const cfg = _colCfg(tableId);
    const hidden = new Set(cfg.hidden);
    const byId = {}; TABLE_COLS[tableId].forEach(c => byId[c.id] = c);
    const menu = document.createElement("div");
    menu.className = "col-menu ctx-menu";
    menu.style.display = "block"; menu.style.position = "fixed"; menu.style.zIndex = "9999";
    menu.innerHTML = `<div class="ctx-label">${t("Columns")}</div><div class="ctx-separator"></div><div class="ctx-scroll">` +
        cfg.order.map(id => {
            const col = byId[id]; if (!col) return "";
            const on = !hidden.has(id);
            return `<div class="ctx-item" data-table="${esc(tableId)}" data-col="${esc(id)}" data-on-click="toggleColumn(this.dataset.table,this.dataset.col,this)"><span class="col-chk">${on ? "✓" : ""}</span>${esc(t(col.label))}</div>`;
        }).join("") + `</div>`;
    document.body.appendChild(menu);
    menu.style.left = Math.min(ev.clientX, window.innerWidth - 240) + "px";
    menu.style.top = Math.min(ev.clientY, window.innerHeight - menu.offsetHeight - 8) + "px";
}
function toggleColumn(tableId, id, el) {
    const cfg = _colCfg(tableId);
    const set = new Set(cfg.hidden);
    if (set.has(id)) set.delete(id); else set.add(id);
    cfg.hidden = [...set];
    _colSaveCfg(tableId, cfg);
    _rerenderTable(tableId);
    if (el) { const chk = el.querySelector(".col-chk"); if (chk) chk.textContent = set.has(id) ? "" : "✓"; }
}
document.addEventListener("click", e => {
    if (!e.target.closest(".col-menu")) document.querySelectorAll(".col-menu").forEach(m => m.remove());
});
(function initTableColumns() {
    const wire = () => {
        renderTableHeader("hoard-table", _hoardSortCol, _hoardSortAsc);
        renderTableHeader("race-table", _raceSortCol, _raceSortAsc);
        PEER_TABLES.forEach(renderPeerHeader);
        ["hoard-table", "race-table", ...PEER_TABLES].forEach(tid => {
            const thead = document.querySelector("#" + tid + " thead");
            if (thead && !thead.dataset.colMenuWired) {
                thead.dataset.colMenuWired = "1";
                thead.addEventListener("contextmenu", e => showColumnMenu(e, tid));
            }
        });
    };
    if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", wire);
    else wire();
})();

// ─── Changelog (renders the repo CHANGELOG.md, single source) ───────────────
function _renderMarkdown(md) {
    // Quotes too: a link target goes inside an attribute.
    const esc = t => t.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
        .replace(/"/g, "&quot;").replace(/'/g, "&#39;");
    // http(s) or relative. Read with the browser's own parser, which sees
    // "javascript:" through the tabs and capitals a pattern would miss.
    const safe = href => {
        try { return /^https?:$/.test(new URL(href, "https://relative.invalid/").protocol); }
        catch (_) { return false; }
    };
    const unescape = t => t.replace(/\\([\\`*_[\]()#+\-.!])/g, "$1");
    // The target is unescaped BEFORE it is checked: `ms\-foo:` has no scheme
    // until the backslash is gone. A backslash left over is written as an
    // entity, so the pass over the whole line cannot change what was checked.
    const link = (_, text, target) => {
        const href = unescape(target);
        return safe(href)
            ? `<a href="${href.replace(/\\/g, "&#92;")}" target="_blank" rel="noopener">${text}</a>`
            : text;
    };
    const inline = t => unescape(esc(t)
        .replace(/`([^`]+)`/g, "<code>$1</code>")
        .replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>")
        .replace(/\[([^\]]+)\]\(([^)]+)\)/g, link));

    // Fold soft-wrapped lines into their block BEFORE formatting anything. A
    // paragraph or a list item written across several lines is one block, and
    // rendering line by line broke both halves of that: the continuation lines
    // escaped their <li> and became loose paragraphs, and emphasis opened at the
    // end of one line never found its closing ** on the next, so the markers
    // showed up as literal text. Any changelog wrapped at 80 columns hit this.
    const blocks = [];
    for (const raw of md.split("\n")) {
        const line = raw.replace(/\s+$/, "").trim();
        if (line === "") { blocks.push({ type: "blank" }); continue; }
        if (/^#{1,6} /.test(line)) { blocks.push({ type: "head", text: line }); continue; }
        if (/^---+$/.test(line)) { blocks.push({ type: "hr" }); continue; }
        if (/^[-*] /.test(line)) { blocks.push({ type: "li", text: line.slice(2) }); continue; }
        const prev = blocks[blocks.length - 1];
        if (prev && (prev.type === "li" || prev.type === "p")) { prev.text += " " + line; continue; }
        blocks.push({ type: "p", text: line });
    }

    const out = [];
    let inList = false;
    const closeList = () => { if (inList) { out.push("</ul>"); inList = false; } };
    for (const b of blocks) {
        if (b.type === "li") {
            if (!inList) { out.push("<ul>"); inList = true; }
            out.push("<li>" + inline(b.text) + "</li>");
            continue;
        }
        // A blank line between two bullets is a loose list, not two lists —
        // only a heading, rule or paragraph actually ends one.
        if (b.type === "blank") { continue; }
        closeList();
        if (b.type === "head") {
            const lvl = b.text.match(/^#+/)[0].length;
            out.push("<h" + lvl + ">" + inline(b.text.slice(lvl + 1)) + "</h" + lvl + ">");
        } else if (b.type === "hr") { out.push("<hr>"); }
        else if (b.type === "p") { out.push("<p>" + inline(b.text) + "</p>"); }
    }
    closeList();
    return out.join("\n");
}
async function loadChangelog() {
    const el = document.getElementById("changelog-body");
    if (!el || el.dataset.loaded) return;
    try {
        const res = await fetch("/changelog.md", { cache: "no-cache" });
        if (!res.ok) throw new Error("HTTP " + res.status);
        el.innerHTML = _renderMarkdown(await res.text());
        el.dataset.loaded = "1";
    } catch (e) { el.textContent = t("Failed to load changelog: {msg}", { msg: e.message }); }
}

let _lastUpdateCheck = 0;
async function checkForUpdate() {
    const el = document.getElementById("update-badge");
    if (!el) return;
    // Server caches the GitHub lookup 6h, so polling it every health tick is
    // pointless, throttle the client to once per 30 min.
    if (_lastUpdateCheck && Date.now() - _lastUpdateCheck < 1800000) return;
    _lastUpdateCheck = Date.now();
    try {
        const d = await api("/api/update-check");
        if (d && d.enabled && d.update_available) {
            el.innerHTML = ` <a href="${esc(d.url || '#')}" target="_blank" rel="noopener" class="update-badge" title="${t("A newer version ({v}) is available", { v: esc(d.latest) })}">${t("update {v}", { v: esc(d.latest) })}</a>`;
        } else {
            el.innerHTML = "";
        }
    } catch (_) {}
}


// ─── Logs tab (in-process hub: filter, live-tail SSE, copy/export/issue) ────
let logsEntries = [];
let logsTailSource = null;
let _logsInit = false;

// The seq of the newest line the server had when the list was loaded: the
// live tail starts after it, so nothing is shown twice or skipped.
let _logsLastSeq = 0;
let _logsTyping = null;

function logsFilters() {
    return {
        module: document.getElementById("logs-source").value,
        level: document.getElementById("logs-level").value,
        since: document.getElementById("logs-since").value,
        q: document.getElementById("logs-q").value.trim(),
    };
}
function fmtLogLine(e) {
    const ts = String(e.ts || "").replace("T", " ").replace("Z", "").slice(0, 23);
    // The module, short: "announce::runner" says where a line came from;
    // "rust" (the 3.x source field) said nothing.
    const mod = String(e.module || "").replace(/^hydranos::/, "");
    return `${ts}  ${String(e.level || "").padEnd(5)} ${mod.padEnd(20)} ${e.msg || ""}`;
}
// The module list comes from the lines the server holds, so it only offers
// filters that can match.
function _fillLogModules(modules) {
    const sel = document.getElementById("logs-source");
    if (!sel || !Array.isArray(modules)) return;
    const cur = sel.value;
    const opts = [`<option value="">${esc(t("All modules"))}</option>`]
        .concat(modules.map(m => `<option value="${esc(m)}">${esc(m.replace(/^hydranos::/, ""))}</option>`));
    sel.innerHTML = opts.join("");
    if (cur && !modules.includes(cur)) sel.insertAdjacentHTML("beforeend", `<option value="${esc(cur)}">${esc(cur)}</option>`);
    sel.value = cur;
}
function renderLogs() {
    const el = document.getElementById("logs-body");
    if (!el) return;
    const atBottom = el.scrollTop + el.clientHeight >= el.scrollHeight - 20;
    el.textContent = logsEntries.length ? logsEntries.map(fmtLogLine).join("\n") : t("(no matching entries)");
    if (atBottom) el.scrollTop = el.scrollHeight;
    updateIssueLink();
}
function logsQuery() {
    const f = logsFilters();
    const qs = new URLSearchParams();
    if (f.module) qs.set("module", f.module);
    if (f.level) qs.set("level", f.level);
    if (f.since) qs.set("since", f.since);
    if (f.q) qs.set("q", f.q);
    return qs;
}
async function loadLogs() {
    if (!_logsInit) {
        _logsInit = true;
        ["logs-source", "logs-level", "logs-since"].forEach(id =>
            document.getElementById(id).addEventListener("change", onLogsFilterChange));
        // A pause in typing, not every keystroke: each reload is a request.
        document.getElementById("logs-q").addEventListener("input", () => {
            clearTimeout(_logsTyping);
            _logsTyping = setTimeout(onLogsFilterChange, 300);
        });
        document.getElementById("logs-tail").addEventListener("change", (ev) => {
            if (ev.target.checked) startLogsTail(); else stopLogsTail();
        });
    }
    const qs = logsQuery();
    qs.set("limit", "3000");
    try {
        const d = await api("/api/logs?" + qs.toString());
        logsEntries = d.entries || [];
        _logsLastSeq = d.last_seq || 0;
        _fillLogModules(d.modules);
        renderLogs();
    } catch (e) {
        const el = document.getElementById("logs-body");
        if (el) el.textContent = t("Failed to load logs: {msg}", { msg: e.message });
    }
}
function onLogsFilterChange() {
    loadLogs().then(() => { if (document.getElementById("logs-tail").checked) startLogsTail(); });
}
async function startLogsTail() {
    stopLogsTail();
    const qs = logsQuery();
    // Every line the tail sends is new: a period filter would only hide them.
    qs.delete("since");
    qs.set("after", String(_logsLastSeq));
    await ensureSession(true);
    // Another start, or the box being unticked, may have come in while the
    // session was being opened.
    stopLogsTail();
    const box = document.getElementById("logs-tail");
    if (box && !box.checked) return;
    logsTailSource = new EventSource("/api/logs/stream?" + qs.toString());
    // The server names its events "log". `onmessage` only receives unnamed
    // ones, which is why Live never showed a line in 4.3.
    logsTailSource.onerror = () => {
        // As the hoard stream: a refusal closes it, a restart took the session.
        if (logsTailSource && logsTailSource.readyState === EventSource.CLOSED) {
            logsTailSource = null;
            setTimeout(() => {
                ensureSession(true).then(ok => {
                    const b = document.getElementById("logs-tail");
                    if (ok && b && b.checked && !logsTailSource) startLogsTail();
                });
            }, 3000);
        }
    };
    logsTailSource.addEventListener("log", (ev) => {
        try {
            const e = JSON.parse(ev.data);
            _logsLastSeq = Math.max(_logsLastSeq, e.seq || 0);
            logsEntries.push(e);
            if (logsEntries.length > 5000) logsEntries.splice(0, logsEntries.length - 5000);
            renderLogs();
        } catch {}
    });
}
function stopLogsTail() {
    if (logsTailSource) { logsTailSource.close(); logsTailSource = null; }
}
function logsText() { return logsEntries.map(fmtLogLine).join("\n"); }
function copyLogs() {
    navigator.clipboard.writeText(logsText());
    const el = document.getElementById("logs-body");
    if (el) { const p = el.style.borderColor; el.style.borderColor = "#3fb950"; setTimeout(() => el.style.borderColor = p, 400); }
}
function exportLogs() {
    const blob = new Blob([logsText()], { type: "text/plain" });
    const a = document.createElement("a");
    a.href = URL.createObjectURL(blob);
    a.download = "hydra-logs.txt";
    a.click();
    URL.revokeObjectURL(a.href);
}
function updateIssueLink() {
    const a = document.getElementById("logs-issue");
    if (!a) return;
    const body = "**Describe the issue**\n\n\n**Version:** (see the startup banner)\n\n**Logs** (paste from the Logs tab, check for your public IP before posting):\n```\n\n```\n";
    a.href = "https://github.com/Kheopsian/Hydranos/issues/new?title=" + encodeURIComponent("[bug] ") + "&body=" + encodeURIComponent(body);
}

// ─── Startup pause ──────────────────────────────────────
//
// While `start_paused` holds an engine, Hydranos sends no announces and dials no
// peers. That is indistinguishable from a broken daemon from the outside, so
// the banner is permanent and undismissable for as long as the hold lasts.
// The hold is process-level: releasing it does not touch any torrent's own
// paused state, so torrents the user paused by hand stay paused.

let _startupPauseTimer = null;

async function refreshStartupPause() {
    const el = document.getElementById("startup-pause-banner");
    if (!el) return;
    let st;
    try {
        st = await api("/api/startup-pause");
    } catch (_) {
        // Daemon unreachable: leave whatever is on screen rather than implying
        // the hold was lifted.
        return;
    }
    if (!st || !st.holding) {
        el.style.display = "none";
        if (_startupPauseTimer) { clearInterval(_startupPauseTimer); _startupPauseTimer = null; }
        return;
    }
    const engines = (st.held || []).join(", ");
    // textContent, so no esc(): escaping here would put the entities on screen.
    document.getElementById("startup-pause-title").textContent =
        window.t("Startup pause: {engines} not announcing", { engines: engines });
    document.getElementById("startup-pause-text").textContent =
        window.t("No announces or peer connections are leaving Hydranos. Adjust your rate limits now if you need to, then start. Torrents you paused yourself stay paused.");
    el.style.display = "block";
    // Another browser tab, or the API, can release it: keep checking so this
    // banner cannot outlive the hold it describes.
    if (!_startupPauseTimer) _startupPauseTimer = setInterval(refreshStartupPause, 10000);
}

async function releaseStartupPause() {
    const btn = document.getElementById("startup-pause-release");
    if (btn) { btn.disabled = true; btn.textContent = window.t("Starting…"); }
    try {
        await api("/api/startup-pause/release", { method: "POST" });
    } catch (e) {
        if (btn) { btn.disabled = false; btn.textContent = window.t("Start now"); }
        hydraNotify(window.t("Error: {msg}", { msg: e.message }));
        return;
    }
    await refreshStartupPause();
    if (btn) { btn.disabled = false; btn.textContent = window.t("Start now"); }
}

window.addEventListener("DOMContentLoaded", refreshStartupPause);

// ---- Network mode tab ------------------------------------------------------
// The flat settings list cannot say the one thing that matters about these
// keys: the setups are mutually exclusive. Nobody runs a VPN and a SOCKS5
// relay at once, but the config file holds the keys of both, so an abandoned
// attempt looks exactly like a deliberate setup. Here you pick one, you see
// only its fields, and saving clears the others.
const NET_MODES = [
    { id: "direct", label: "Direct",
      blurb: "No proxy. Each engine leaves by the interface you give it, or by the host's default route when you give it none. Use this when you build the tunnels yourself." },
    { id: "wireguard", label: "WireGuard, managed by Hydranos",
      blurb: "Give each engine a provider .conf. Hydranos creates the tunnel, pins the engine to it and asks the provider for an incoming port. Nothing to set up on the host." },
    { id: "gluetun", label: "Gluetun",
      blurb: "A gluetun container holds the tunnel and hands out a forwarded port. Hydranos reads that port and follows it." },
    { id: "socks5", label: "SOCKS5 proxy",
      blurb: "Outgoing connections go through a SOCKS5 proxy: peer dials and tracker announces both. Nobody can connect to you from outside." },
    { id: "proxy_v2", label: "SOCKS5 + PROXY-v2 relay",
      blurb: "As above, plus a relay that forwards incoming peers with their real address in a PROXY-v2 header." },
];

let _netState = null;
// `trusted_proxies` as the daemon's file holds it: null (absent), [] or a list.
let _netTrustedFile = null;

// The daemon's own words (tracker::udp::UDP_PROXIED_REFUSAL), byte for byte:
// the Network tab warns with them when a proxy is saved, and the Trackers tab
// files the refused UDP announces under them.
const UDP_PROXIED_MSG = "UDP trackers do not go through a SOCKS5 proxy (no UDP ASSOCIATE): they will not be announced while this proxy is active";

// The fields each mode owns. A save sends the others EMPTY, so nothing typed
// while trying another mode goes out with this one; the daemon removes the
// keys of the modes not chosen. Ports, IPv6 and interfaces belong to all.
const _NET_MODE_FIELDS = {
    socks: ["socks5_host", "socks5_port", "socks5_user", "socks5_pass", "announce_proxy", "announce_ip"],
    proxy_v2: ["race_proxy_v2_port", "hoard_proxy_v2_port", "proxy_v2_listen_addr", "proxy_v2_trusted_sources", "trusted_proxies"],
    gluetun: ["gluetun_port_forward", "gluetun_url", "gluetun_api_key", "gluetun_port_engine"],
};
function _netOwnedFields(mode, fields) {
    const owns = {
        socks: mode === "socks5" || mode === "proxy_v2",
        proxy_v2: mode === "proxy_v2",
        gluetun: mode === "gluetun",
    };
    const out = Object.assign({}, fields);
    for (const [group, keys] of Object.entries(_NET_MODE_FIELDS)) {
        if (owns[group]) continue;
        for (const k of keys) {
            out[k] = Array.isArray(out[k]) ? [] : (typeof out[k] === "number" ? 0 : (typeof out[k] === "boolean" ? false : ""));
        }
    }
    return out;
}

function _netField(id, label, type, value, hint, extra) {
    const attrs = extra || "";
    const v = value === undefined || value === null ? "" : String(value);
    return `<div class="settings-row">
        <div class="sr-label"><span class="sr-key">${esc(t(label))}</span>${hint ? `<span class="sr-desc">${esc(t(hint))}</span>` : ""}</div>
        <div class="sr-field"><input type="${type}" class="sr-input" id="${id}" value="${esc(v)}" ${attrs}></div>
    </div>`;
}

function _netSelect(id, label, value, options, hint) {
    // Keep a configured value that no longer matches any interface: dropping it
    // would silently rewrite the config the moment the page is saved.
    const opts = options.slice();
    if (value && !opts.includes(value)) opts.push(value);
    let html = `<option value=""${value ? "" : " selected"}>${esc(t("Select an interface"))}</option>`;
    for (const o of opts) html += `<option value="${esc(o)}"${o === value ? " selected" : ""}>${esc(_ifaceName(o))}</option>`;
    return `<div class="settings-row">
        <div class="sr-label"><span class="sr-key">${esc(t(label))}</span>${hint ? `<span class="sr-desc">${esc(t(hint))}</span>` : ""}</div>
        <div class="sr-field"><select class="sr-input" id="${id}">${html}</select></div>
    </div>`;
}

function _netEngineSelect(id, label, value, hint) {
    // Two fixed choices, so no empty option: there is no such thing as
    // "no agent" once the forwarded port is being followed.
    const cur = value === "race" ? "race" : "hoard";
    let html = "";
    for (const o of [["hoard", "Hoard"], ["race", "Race"]]) {
        html += `<option value="${o[0]}"${o[0] === cur ? " selected" : ""}>${esc(t(o[1]))}</option>`;
    }
    return `<div class="settings-row">
        <div class="sr-label"><span class="sr-key">${esc(t(label))}</span>${hint ? `<span class="sr-desc">${esc(t(hint))}</span>` : ""}</div>
        <div class="sr-field"><select class="sr-input" id="${id}">${html}</select></div>
    </div>`;
}

// _netOptionSelect is _netSelect for lists whose value is not its label: a
// provider id is "proton", what the operator reads is "Proton VPN".
function _netOptionSelect(id, label, value, options, hint, wgAgent) {
    let html = "";
    for (const o of options) {
        html += `<option value="${esc(o.value)}"${o.value === value ? " selected" : ""}>${esc(t(o.label))}</option>`;
    }
    return `<div class="settings-row">
        <div class="sr-label"><span class="sr-key">${esc(t(label))}</span>${hint ? `<span class="sr-desc">${esc(t(hint))}</span>` : ""}</div>
        <div class="sr-field"><select class="sr-input" id="${id}"${wgAgent ? ` data-agent="${esc(wgAgent)}" data-on-change="netWgProviderChanged(this.dataset.agent)"` : ""}>${html}</select></div>
    </div>`;
}

function _netCheckbox(id, label, checked, hint) {
    return `<div class="settings-row">
        <div class="sr-label"><span class="sr-key">${esc(t(label))}</span>${hint ? `<span class="sr-desc">${esc(t(hint))}</span>` : ""}</div>
        <div class="sr-field"><label class="toggle"><input type="checkbox" id="${id}" ${checked ? "checked" : ""}><span class="toggle-track"></span></label></div>
    </div>`;
}

function _netPortsHTML(f, skip) {
    // skip names the agents whose listen port is not the operator's to choose:
    // behind a provider that forwards one, the number in this box is replaced
    // at every boot by the one the provider grants. Showing it anyway was the
    // first thing anyone asked about -- a field that looks like a setting and
    // is really a leftover.
    const hidden = skip || {};
    let out = "";
    if (!hidden["race"]) {
        out += _netField("net-race-port", "Race listen port", "number", f.race_listen_port, "Port the race engine accepts peers on.");
    }
    if (!hidden["hoard"]) {
        out += _netField("net-hoard-port", "Hoard listen port", "number", f.hoard_listen_port, "Port the hoard engine accepts peers on. It has to differ from the race one.");
    }
    for (const e of _netExtras()) {
        if (hidden[e.id]) continue;
        out += _netField("net-extra-port-" + e.id, t("{id} listen port", { id: e.id }), "number", e.listen_port,
            t("Port this engine accepts peers on. It has to differ from every other engine's."));
    }
    // IPv6 is never hidden: it is the operator's choice in every mode.
    return out + _netCheckbox("net-ipv6", "Listen over IPv6 too", f.enable_ipv6, "Only if this host really has working IPv6. Announcing an address nobody can reach costs you peers.");
}

// _wgProviderPorts maps each agent to whether its port comes from the provider.
// Read from the live tunnels first and the saved config second, because an
// agent can be configured for a provider whose tunnel is not up yet.
function _wgAgentsWithProviderPort() {
    const out = {};
    if (!_wgState) return out;
    const provs = {};
    for (const p of (_wgState.providers || [])) provs[p.ID || p.id] = p.PortForward || p.port_forward;
    for (const [id, cfg] of Object.entries(_wgState.engines || {})) {
        if (!cfg || !cfg.enabled) continue;
        const mode = (cfg.port_forward || "").toLowerCase();
        if (mode === "manual" || mode === "off") continue;
        const kind = provs[cfg.provider];
        if (kind === "natpmp" || kind === "gluetun") out[id] = true;
    }
    for (const tn of (_wgState.tunnels || [])) {
        if (tn.forwarded_port > 0) out[tn.engine] = true;
    }
    return out;
}

// _netExtras are this node's engines beyond the two primaries. The page showed
// exactly two rows, so an engine added from the Agents menu had nowhere to be
// configured: it ran on a copy of its role's primary and could never be given a
// tunnel of its own, which was the whole point of a per-engine interface.
function _netExtras() {
    return (_netState && _netState.extra_engines) || [];
}

function _netSocksHTML(f) {
    return `<div class="settings-section"><div class="settings-section-title">${t("SOCKS5 proxy")}</div>
        <p class="sr-desc" style="margin:.2em 0 .8em">${t("This proxy carries the connections to peers, the announces to trackers and the webseed downloads. A peer the proxy cannot reach is not dialled at all, never directly.")}</p>
        <p class="sr-desc" style="margin:.2em 0 .8em">${t("UDP cannot go through it: UDP trackers are not announced while the proxy is active, and the DHT, if on, still shows this host's address to DHT nodes.")}</p>
        ${_netField("net-socks-host", "Proxy host", "text", f.socks5_host, "IP or hostname of the SOCKS5 server.")}
        ${_netField("net-socks-port", "Proxy port", "number", f.socks5_port || "", "")}
        ${_netField("net-socks-user", "Username", "text", f.socks5_user, "Leave both credentials empty for an open proxy.")}
        ${_netField("net-socks-pass", "Password", "password", f.socks5_pass, "")}
        ${_netField("net-announce-proxy", "Announce proxy (optional)", "text", f.announce_proxy, "Empty: announces go through the SOCKS5 proxy above. Set a proxy URL (socks5h://user:pass@host:port) only to send them another way.")}
        ${_netField("net-announce-ip", "Address announced to trackers (optional)", "text", f.announce_ip, "Sent as ip= to the trackers. Empty: the tracker records the address the announce comes from, which is right for almost every setup.")}
    </div>`;
}

function netModePanelHTML() {
    return `<div class="settings-panel" data-domain="__network">
        <div id="net-mode-body"><p class="sr-desc">${t("Loading…")}</p></div>
    </div>`;
}

async function netModeInit() {
    const body = document.getElementById("net-mode-body");
    if (!body) return;
    try {
        _netState = await api("/api/network/mode");
    } catch (e) {
        body.innerHTML = `<div class="result-msg error">${esc(t("Error: {msg}", { msg: e.message }))}</div>`;
        return;
    }
    _netTrustedFile = _netState.fields.trusted_proxies || null;
    _netOrig = _stableJson({ mode: _netState.mode, fields: _netOwnedFields(_netState.mode, _netState.fields) });
    netModeRender();
}

// _netWgRefusal is the daemon's reason this host cannot bring a tunnel up
// (no NET_ADMIN, not Linux, no `wg`), or "" when it can. The card is greyed
// with that sentence on it: picking it would only earn the same refusal at
// save time, after the operator had filled in the rest.
function _netWgRefusal() {
    const wg = (_netState && _netState.wireguard) || {};
    return wg.supported === false ? (wg.reason || "Managed WireGuard is not available on this host.") : "";
}

function netModeSelect(mode) {
    if (!_netState) return;
    if (mode === "wireguard" && _netWgRefusal() && _netState.mode !== "wireguard") return;
    _netState.fields = netModeCollect() || _netState.fields;
    _netState.mode = mode;
    netModeRender();
}

function netModeRender() {
    const body = document.getElementById("net-mode-body");
    if (!body || !_netState) return;
    const f = _netState.fields || {};
    const mode = _netState.mode;

    let cards = "";
    for (const m of NET_MODES) {
        const refused = m.id === "wireguard" ? _netWgRefusal() : "";
        cards += `<button type="button" class="net-mode-card${m.id === mode ? " active" : ""}" data-mode="${esc(m.id)}" data-on-click="netModeSelect(this.dataset.mode)"${
            refused ? ` aria-disabled="true" title="${esc(t(refused))}" style="opacity:.55;cursor:not-allowed"` : ""}>
            <span class="nm-title">${esc(t(m.label))}</span>
            <span class="nm-blurb">${esc(t(refused || m.blurb))}</span>
        </button>`;
    }

    let fields = "";
    if (mode === "wireguard") {
        // Deliberately no interface picker and no gluetun block. The interface
        // is created by Hydranos and named by Hydranos; offering a box to type one
        // in would offer a value that is overwritten at the next boot.
        fields += `<div id="net-wg-body"><p class="sr-desc">${t("Loading…")}</p></div>`;
    }
    if ((mode === "direct" || mode === "gluetun" || mode === "socks5" || mode === "proxy_v2") && !_bindIfaceOK()) {
        // Linux only: no field, the reason instead (the daemon refuses the key).
        fields += `<div class="settings-section"><div class="settings-section-title">${t("Interface per engine")}</div>
            <p class="sr-desc net-warn">${esc(_bindIfaceWhy())}</p></div>`;
    } else if (mode === "direct" || mode === "gluetun" || mode === "socks5" || mode === "proxy_v2") {
        // One interface per engine. The two engines are independent network
        // identities, and a single shared field could not say so: it put both
        // on one tunnel while the page implied otherwise. Shown with a proxy
        // too: the connection TO the proxy is pinned to it, and the field was
        // hidden while still in force.
        const list = (_detectedIfaces || []).map(i => (i.name || i));
        const hint = (mode === "socks5" || mode === "proxy_v2")
            ? "The interface this engine reaches the proxy by. Empty means the host's default route."
            : "The interface this engine leaves by. Peer connections AND tracker announces are both bound to it, so neither can travel outside it. Empty means the host's default route.";
        fields += `<div class="settings-section"><div class="settings-section-title">${t("Interface per engine")}</div>
            ${_netSelect("net-race-iface", "Race engine interface", f.race_bind_interface, list, hint)}
            ${_netSelect("net-hoard-iface", "Hoard engine interface", f.hoard_bind_interface, list, hint)}
            ${_netExtras().map(e => _netSelect("net-extra-iface-" + e.id,
                t("{id} engine interface ({role})", { id: e.id, role: e.role }), e.bind_interface, list, hint)).join("")}
            <p class="sr-desc">${t("Give the engines different tunnels to spread them across several exit addresses, or the same one to keep them together. Leave them empty on a host with no VPN.")}</p>
        </div>`;
    }
    if (mode === "gluetun") {
        fields += `<div class="settings-section"><div class="settings-section-title">${t("Gluetun")}</div>
            ${_netCheckbox("net-gluetun", "Take the listen port from gluetun", f.gluetun_port_forward, "Gluetun asks your provider for a forwarded port and that port changes with the lease. Hydranos reads it, listens there, and follows it. Announces are held at startup until it knows the port, so no tracker is ever handed the wrong one.")}
            ${_netField("net-gluetun-url", "Gluetun control server", "text", f.gluetun_url, "Empty means http://127.0.0.1:8000, which is right when Hydranos shares gluetun's network.")}
            ${_netField("net-gluetun-key", "Gluetun API key", "password", f.gluetun_api_key, "Recent gluetun versions refuse every request without one. The role needs the route GET /v1/portforward.")}
            ${_netEngineSelect("net-gluetun-engine", "Engine that takes the port", f.gluetun_port_engine, "A provider forwards a single port, so one engine gets it. Hoard seeds around the clock, so being reachable pays off continuously; race needs peers fast on a fresh torrent.")}
            <p class="sr-desc">${t("The other engines keep their own listen port and stay unreachable.")}</p>
        </div>`;
    }
    if (mode === "socks5" || mode === "proxy_v2") fields += _netSocksHTML(f);
    if (mode === "proxy_v2") {
        fields += `<div class="settings-section"><div class="settings-section-title">${t("Incoming relay")}</div>
            <p class="sr-desc" style="margin:.2em 0 .8em">${t("Your relay forwards peers to these ports with a PROXY-v2 header, so the real peer address survives the hop.")}</p>
            ${_netField("net-race-pv2", "Race PROXY-v2 port", "number", f.race_proxy_v2_port || "", "0 to leave this agent without a PROXY-v2 listener.")}
            ${_netField("net-hoard-pv2", "Hoard PROXY-v2 port", "number", f.hoard_proxy_v2_port || "", "")}
            ${_netField("net-pv2-addr", "Bind address", "text", f.proxy_v2_listen_addr, "Empty means every address.")}
            ${_netField("net-pv2-trusted", "Trusted sources", "text", (f.proxy_v2_trusted_sources || []).join(", "), "Addresses allowed to send PROXY-v2 headers, comma separated. Loopback and private ranges are always trusted; a relay on a public address must be listed, or every peer it forwards is refused.")}
            ${_netField("net-pv2-trusted-proxies", "Trusted proxies (exclusive)", "text", (f.trusted_proxies || []).join(", "), "Addresses or ranges (192.0.2.0/24), comma separated. Empty: the list above and the private ranges apply, as before. When filled, only these sources are believed and the private ranges no longer are. A file that says trusted_proxies = [] (trust no one) stays so until you change this box.")}
        </div>`;
    }
    const wgAuto = mode === "wireguard" ? _wgAgentsWithProviderPort() : {};
    const portsBody = _netPortsHTML(f, wgAuto);
    fields += `<div class="settings-section"><div class="settings-section-title">${t("Ports")}</div>${portsBody}${
        mode === "wireguard" && Object.keys(wgAuto).length
            ? `<p class="sr-desc">${t("The engines not listed here take their port from their provider and follow it when the lease rotates; it is shown with their tunnel above.")}</p>`
            : ""
    }</div>`;

    let warn = "";
    // The config was written from the template: engines of an install that has
    // torrents are held off the network until this tab is saved.
    if (_netState.mode_unconfirmed) warn += `<div class="result-msg error" style="margin:.3em 0">${esc(t("The network mode was never chosen. If this install already has torrents, its engines stay off the network until you pick a mode below and save it. Direct counts as a choice."))}</div>`;
    for (const w of (_netState.warnings || [])) warn += `<div class="result-msg info" style="margin:.3em 0">${esc(t(w))}</div>`;

    let env = "";
    if ((_netState.env_overrides || []).length) {
        let rows = "";
        for (const e of _netState.env_overrides) {
            rows += `<div class="settings-row"><div class="sr-label"><span class="sr-key">${esc(e.name)}</span><span class="sr-desc">${esc(t(e.effect))}</span></div><div class="sr-field"><code>${esc(e.value)}</code></div></div>`;
        }
        env = `<div class="settings-section"><div class="settings-section-title">${t("Set in the environment")}</div>
            <p class="sr-desc" style="margin:.2em 0 .8em">${t("These come from the container or service environment, not from this page, and they take precedence over it.")}</p>${rows}</div>`;
    }

    body.innerHTML = `<div class="net-mode-cards">${cards}</div>
        ${warn}
        ${fields}
        ${env}
        <div id="net-egress-body"></div>
        <div style="margin:1em 0;display:flex;gap:8px;flex-wrap:wrap">
            <button class="btn-primary" data-on-click="netModeSave()">${t("Save this mode")}</button>
            <button class="btn-small" id="net-check-btn" data-on-click="netModeCheck()">${t("Check what actually happens")}</button>
        </div>
        <div id="net-mode-result"></div>`;
    // The WireGuard half loads on its own: it asks the daemon what the tunnels
    // are doing right now, which is a different question from what the config
    // file says, and the two are worth seeing side by side.
    if (mode === "wireguard") netWgLoad();
    netEgressLoad();
}

// --- The daemon's own traffic and the kill switch ---------------------------
//
// Its own card, saved on its own and applied at once: the daemon's client is
// rebuilt at the next request, nothing restarts. Shown in every mode, because
// tracker lists and webhooks leave the same way whatever the engines do.

let _egress = null;
// The block as loaded (`netEgressCollect`), for the unsaved-changes check.
let _egressOrig = null;

async function netEgressLoad() {
    const body = document.getElementById("net-egress-body");
    if (!body) return;
    try {
        _egress = await api("/api/network/egress");
    } catch (e) {
        body.innerHTML = `<div class="result-msg error">${esc(t("Error: {msg}", { msg: e.message }))}</div>`;
        return;
    }
    netEgressRender();
}

// The daemon's way out in the page's own words, from the kind the daemon
// resolved (`egress::resolve`), not from its English sentence.
function _egressVia(d) {
    const e = d.via_engine || "";
    switch (d.via_kind) {
        case "direct": return t("direct (the host's default route)") + (d.bind_interface ? " · " + d.bind_interface : "");
        case "proxy": return t("the [proxy] SOCKS5 proxy");
        case "engine_tunnel": return t("the WireGuard tunnel of engine {e}", { e });
        case "engine_proxy": return t("the proxy of engine {e}", { e });
        case "engine_interface": return t("the interface of engine {e}", { e });
        case "engine_direct": return t("direct, like engine {e}", { e });
        case "gluetun": return t("direct, inside gluetun's network");
        default: return t("nothing (refused)");
    }
}

const _EGRESS_STATE = {
    covered: ["net-ok", "covered"],
    direct: ["net-warn", "direct on purpose"],
    blocked: ["net-fail", "BLOCKED"],
    uncovered: ["net-fail", "NOT covered"],
};

function netEgressRender() {
    const body = document.getElementById("net-egress-body");
    if (!body || !_egress) return;
    const d = _egress.daemon || {};
    const list = (_detectedIfaces || []).map(i => (i.name || i));
    const mode = _egress.mode || "direct";
    // allow_direct is a choice per engine in the modes that block; in
    // WireGuard mode it is the "Direct" entry of each engine's selector.
    const directBox = mode !== "wireguard" && mode !== "gluetun";
    let cover = "";
    for (const e of (_egress.engines || [])) {
        const st = _EGRESS_STATE[e.state] || ["", e.state];
        const gaps = (e.gaps || []).map(g => `<span class="sr-desc net-warn">${esc(t(g))}</span>`).join("");
        const pending = e.blocked_now !== null && e.blocked_now !== undefined && e.blocked_now !== e.blocked
            ? `<span class="sr-desc net-warn">${esc(t("takes effect at the next restart"))}</span>` : "";
        const box = directBox
            ? `<div class="sr-field"><label class="sr-desc" style="display:flex;gap:6px;align-items:center"><input type="checkbox" id="net-eg-direct-${esc(e.engine)}" ${e.allow_direct ? "checked" : ""}> ${esc(t("Direct on purpose"))}</label></div>` : "";
        cover += `<div class="settings-row"><div class="sr-label"><span class="sr-key ${st[0]}">${esc(e.engine)}: ${esc(t(st[1]))}</span>
            <span class="sr-desc">${esc(t(e.how))}</span>${gaps}${pending}</div>${box}</div>`;
    }
    const engines = (_egress.engines || []).map(e => e.engine);
    const egOpts = [
        { value: "auto", label: "Follow the network mode" },
        { value: "direct", label: "Direct (default interface)" },
        { value: "proxy", label: "The [proxy] SOCKS5 proxy below" },
    ].concat(engines.map(id => ({ value: "engine:" + id, label: t("Same way out as engine {e}", { e: id }) })));
    const ksVal = _egress.kill_switch === true ? "true" : _egress.kill_switch === false ? "false" : "";
    const ksOpts = [
        { value: "", label: "Follow the network mode" },
        { value: "false", label: "Disarmed: leaks accepted" },
        { value: "true", label: "Armed, even in direct mode" },
    ];
    const daemonLine = `<p class="sr-key" style="margin:.4em 0">${esc(t("External requests of the daemon: via {via}", { via: _egressVia(d) }))}</p>` +
        (d.error ? `<div class="result-msg error" style="margin:.3em 0">${esc(t("The daemon's own requests are refused: {msg}", { msg: d.error }))}</div>` : "");
    const outside = (_egress.not_covered || []).map(g => `<li>${esc(t(g))}</li>`).join("");
    const blocked = (_egress.blocked || []).length
        ? `<div class="result-msg error" style="margin:.3em 0">${esc(t("Blocked by the kill switch, kept off the network: {list}", { list: _egress.blocked.join(", ") }))}</div>` : "";
    body.innerHTML = `<div class="settings-section"><div class="settings-section-title">${t("Kill switch and the daemon's own requests")}</div>
        <p class="sr-desc" style="margin:.2em 0 .6em">${esc(t(_egress.armed ? "Kill switch armed" : "Kill switch disarmed"))} — ${esc(t(_egress.armed_why || ""))}</p>
        ${blocked}
        ${cover}
        ${daemonLine}
        ${_netOptionSelect("net-eg-egress", "External requests of the daemon", _egress.egress || "auto", egOpts,
            "Where the daemon's own requests (tracker lists, IP filter lists, update check, webhooks, .torrent URLs) go. Applied at once.")}
        ${_netOptionSelect("net-eg-kill", "Kill switch", ksVal, ksOpts,
            "Follows the mode unless set: off in direct mode, on in every other. Armed, an engine with no tunnel, no interface and no proxy is kept off the network unless it is marked direct, and the daemon's requests are refused when their way out is not usable.")}
        ${_netField("net-eg-host", "Proxy host", "text", d.socks5_host, "SOCKS5 server used when the daemon's requests go through [proxy] (names are resolved by the proxy). Empty: no proxy.")}
        ${_netField("net-eg-port", "Proxy port", "number", d.socks5_port || "", "")}
        ${_netField("net-eg-user", "Username", "text", d.socks5_user, "Leave both credentials empty for an open proxy.")}
        ${_netField("net-eg-pass", "Password", "password", d.socks5_pass, "")}
        ${_netSelect("net-eg-iface", "Daemon interface", d.bind_interface, list, "The interface the daemon's requests (or its connection to the proxy) are bound to when they go direct or through [proxy]. Empty means the host's default route.")}
        ${_netField("net-eg-bypass", "Bypass the VPN for", "text", (d.bypass || []).join(", "),
            "Networks and hosts the daemon's own requests (RSS feeds, .torrent URLs, webhooks, tracker and IP filter lists) reach by the host's default route, outside the tunnel or the proxy, even with the kill switch armed. Comma separated: 192.168.1.0/24, 10.0.0.5, prowlarr. A name listed here is resolved by the host's own DNS; a name not listed never is. Redirects are followed only to destinations on this list.")}
        <details style="margin:.5em 0"><summary class="sr-desc">${t("What the kill switch does not cover")}</summary><ul class="sr-desc">${outside}</ul></details>
        <button class="btn-small" data-on-click="netEgressSave()">${t("Save daemon traffic")}</button>
        <div id="net-egress-result"></div>
    </div>`;
    _egressOrig = _stableJson(netEgressCollect());
}

// The block's form as `POST /api/network/egress` takes it; null when the
// block is not on the page.
function netEgressCollect() {
    if (!document.getElementById("net-eg-egress")) return null;
    const val = id => { const el = document.getElementById(id); return el ? el.value.trim() : ""; };
    const ks = val("net-eg-kill");
    const payload = {
        egress: val("net-eg-egress") || "auto",
        socks5_host: val("net-eg-host"),
        socks5_port: Number(val("net-eg-port") || 0),
        socks5_user: val("net-eg-user"),
        socks5_pass: (document.getElementById("net-eg-pass") || {}).value || "",
        bind_interface: val("net-eg-iface"),
        // null: follow the network mode (the key is removed).
        kill_switch: ks === "true" ? true : ks === "false" ? false : null,
        bypass: val("net-eg-bypass").split(/[\s,]+/).filter(Boolean),
    };
    const direct = {};
    for (const e of ((_egress && _egress.engines) || [])) {
        const box = document.getElementById("net-eg-direct-" + e.engine);
        if (box) direct[e.engine] = !!box.checked;
    }
    if (Object.keys(direct).length) payload.allow_direct = direct;
    return payload;
}

// True once saved.
async function netEgressSave() {
    const out = document.getElementById("net-egress-result");
    const payload = netEgressCollect();
    if (!payload) return true;
    try {
        _egress = await api("/api/network/egress", {
            method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(payload),
        });
        netEgressRender();
        const r = document.getElementById("net-egress-result");
        if (r) r.innerHTML = `<div class="result-msg success" style="margin:.3em 0">${esc(t(_egress.restart_required
            ? "Saved. The daemon's requests follow it now; which engines are blocked changes at the next restart."
            : "Saved and applied, no restart needed."))}</div>`;
        if (_egress.restart_required) {
            _setRestartBanner(t("Saved. Which engines the kill switch blocks changes at the next restart.") +
                ` <button class="btn-small btn-danger" data-on-click="restartDaemon()" style="margin-left:8px">${t("Apply and restart")}</button>`);
        }
        return true;
    } catch (e) {
        if (out) out.innerHTML = `<div class="result-msg error">${esc(t("Error: {msg}", { msg: e.message }))}</div>`;
        return false;
    }
}

// Compare two shapes by CONTENT, not by the order their keys happen to be in.
//
// The unsaved-changes check compared `JSON.stringify` of the server's payload
// against `JSON.stringify` of an object this file builds by hand. Same keys,
// same values, different order -- serde sorts them, the literal below does not
// -- so opening Config reported unsaved changes before anything was touched,
// and the leave prompt fired on the way out. Sorting first makes the comparison
// about the values, and keeps it right if either side gains a key later.
function _stableJson(v) {
    if (Array.isArray(v)) return "[" + v.map(_stableJson).join(",") + "]";
    if (v && typeof v === "object") {
        return "{" + Object.keys(v).sort().map(k => JSON.stringify(k) + ":" + _stableJson(v[k])).join(",") + "}";
    }
    return JSON.stringify(v);
}

function netModeCollect() {
    const num = id => { const el = document.getElementById(id); return el ? Number(el.value || 0) : 0; };
    const str = id => { const el = document.getElementById(id); return el ? el.value.trim() : ""; };
    const bool = id => { const el = document.getElementById(id); return el ? !!el.checked : false; };
    // The IPv6 box is drawn with the ports block whatever the mode; a port box
    // is not: it is hidden for an engine whose provider grants its port.
    if (!document.getElementById("net-ipv6")) return null;
    const prev = (_netState && _netState.fields) || {};
    // A hidden port box keeps the stored port. Read as 0, it made the page
    // look edited forever, and saving it was refused (port out of range).
    const port = (id, key) => document.getElementById(id) ? num(id) : (prev[key] || 0);
    return {
        race_listen_port: port("net-race-port", "race_listen_port"),
        hoard_listen_port: port("net-hoard-port", "hoard_listen_port"),
        enable_ipv6: bool("net-ipv6"),
        // Empty where the platform cannot apply it: the daemon refuses any
        // value there, so carrying an old one back would block every save.
        race_bind_interface: !_bindIfaceOK() ? "" : document.getElementById("net-race-iface") ? str("net-race-iface") : (prev.race_bind_interface || ""),
        hoard_bind_interface: !_bindIfaceOK() ? "" : document.getElementById("net-hoard-iface") ? str("net-hoard-iface") : (prev.hoard_bind_interface || ""),
        socks5_host: document.getElementById("net-socks-host") ? str("net-socks-host") : (prev.socks5_host || ""),
        socks5_port: document.getElementById("net-socks-port") ? num("net-socks-port") : (prev.socks5_port || 0),
        socks5_user: document.getElementById("net-socks-user") ? str("net-socks-user") : (prev.socks5_user || ""),
        socks5_pass: document.getElementById("net-socks-pass") ? str("net-socks-pass") : (prev.socks5_pass || ""),
        race_proxy_v2_port: document.getElementById("net-race-pv2") ? num("net-race-pv2") : (prev.race_proxy_v2_port || 0),
        hoard_proxy_v2_port: document.getElementById("net-hoard-pv2") ? num("net-hoard-pv2") : (prev.hoard_proxy_v2_port || 0),
        proxy_v2_listen_addr: document.getElementById("net-pv2-addr") ? str("net-pv2-addr") : (prev.proxy_v2_listen_addr || ""),
        gluetun_port_forward: document.getElementById("net-gluetun") ? bool("net-gluetun") : !!prev.gluetun_port_forward,
        gluetun_url: document.getElementById("net-gluetun-url") ? str("net-gluetun-url") : (prev.gluetun_url || ""),
        gluetun_api_key: document.getElementById("net-gluetun-key") ? str("net-gluetun-key") : (prev.gluetun_api_key || ""),
        gluetun_port_engine: document.getElementById("net-gluetun-engine") ? str("net-gluetun-engine") : (prev.gluetun_port_engine || "hoard"),
        announce_proxy: document.getElementById("net-announce-proxy") ? str("net-announce-proxy") : (prev.announce_proxy || ""),
        announce_ip: document.getElementById("net-announce-ip") ? str("net-announce-ip") : (prev.announce_ip || ""),
        proxy_v2_trusted_sources: document.getElementById("net-pv2-trusted")
            ? str("net-pv2-trusted").split(",").map(s => s.trim()).filter(Boolean)
            : (prev.proxy_v2_trusted_sources || []),
        // The stored value (null, [] or a list) comes back untouched while the
        // box still says what it said: only a typed change replaces it.
        trusted_proxies: (function () {
            const el = document.getElementById("net-pv2-trusted-proxies");
            if (!el) return prev.trusted_proxies === undefined ? null : prev.trusted_proxies;
            const list = el.value.split(",").map(x => x.trim()).filter(Boolean);
            const was = prev.trusted_proxies || [];
            return JSON.stringify(list) === JSON.stringify(was) ? (prev.trusted_proxies === undefined ? null : prev.trusted_proxies) : list;
        })(),
    };
}

// netModeCollectExtras reads the per-engine rows back. Absent inputs mean the
// mode does not show them, so the engine keeps what it has rather than being
// silently blanked by a save made from another mode.
function netModeCollectExtras() {
    return _netExtras().map(function (e) {
        const iface = document.getElementById("net-extra-iface-" + e.id);
        const port = document.getElementById("net-extra-port-" + e.id);
        return {
            id: e.id,
            role: e.role,
            bind_interface: !_bindIfaceOK() && e.bind_interface !== _NO_WAY_OUT ? "" : iface ? iface.value.trim() : (e.bind_interface || ""),
            listen_port: port ? Number(port.value || 0) : (e.listen_port || 0),
        };
    });
}

// True once saved. The daemon-traffic block sits above this button, so the
// button saves it too when it was edited: it said "saved" while that block's
// edit, which has its own small button, was quietly left behind.
async function netModeSave(opts) {
    const withEgress = !opts || opts.withEgress !== false;
    const out = document.getElementById("net-mode-result");
    const collected = netModeCollect();
    if (!collected) return true;
    // What the chosen mode owns, and nothing of the others: netModeCollect
    // keeps every value typed so far so that flicking between cards loses
    // nothing, and posting that whole set is how a SOCKS5 host used to
    // survive a switch to Direct.
    const fields = _netOwnedFields(_netState.mode, collected);
    _netState.fields = fields;
    // Left out when unchanged: the daemon then keeps the key as the file has
    // it (absent, or an explicit empty list), instead of rewriting it.
    const sentFields = Object.assign({}, fields);
    if (_netState.mode !== "proxy_v2" || _stableJson(fields.trusted_proxies) === _stableJson(_netTrustedFile)) delete sentFields.trusted_proxies;
    const extra_engines = netModeCollectExtras();
    _netState.extra_engines = extra_engines;
    try {
        const r = await api("/api/network/mode", {
            method: "POST", headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ mode: _netState.mode, fields: sentFields, extra_engines }),
        });
        let extra = "";
        for (const w of (r.warnings || [])) extra += `<div class="result-msg info" style="margin:.3em 0">${esc(t(w))}</div>`;
        _netState.warnings = r.warnings || [];
        if ("trusted_proxies" in sentFields) {
            // What the daemon now holds: an emptied box removed the key.
            const was = sentFields.trusted_proxies && sentFields.trusted_proxies.length ? sentFields.trusted_proxies : null;
            _netTrustedFile = was;
            fields.trusted_proxies = was;
        }
        _netOrig = _stableJson({ mode: _netState.mode, fields: fields });
        // The daemon compares the file with what each engine was started
        // with, so this is exact: every key on this page is read when an
        // engine joins the network, and a save that changes none of them
        // (the same values, or a change undone) needs no restart.
        if (r.restart_required) {
            _setRestartBanner(t("Saved. The engines need a restart to apply the new network settings.") +
                ` <button class="btn-small btn-danger" data-on-click="restartDaemon()" style="margin-left:8px">${t("Apply &amp; restart")}</button>`);
        } else {
            // A listen port moved on the running listener says so; the
            // other keys are read at boot, so "applied" is for the ports.
            const live = (r.applied_live || []).length > 0;
            extra = `<div class="result-msg success" style="margin:.3em 0">${esc(live ? t("Applied live, no restart needed") : t("Saved and applied, no restart needed."))}</div>` + extra;
        }
        out.innerHTML = extra;
    } catch (e) {
        out.innerHTML = `<div class="result-msg error">${esc(t("Error: {msg}", { msg: e.message }))}</div>`;
        return false;
    }
    if (withEgress && _egressDirty()) return await netEgressSave();
    return true;
}

async function netModeCheck() {
    const out = document.getElementById("net-mode-result");
    const btn = document.getElementById("net-check-btn");
    // The probes take tens of seconds. Without the button changing, the click
    // looks like it did nothing at all, so freeze it for the whole run.
    const label = btn ? btn.textContent : "";
    if (btn) { btn.disabled = true; btn.textContent = t("Checking…"); }
    out.innerHTML = `<div class="result-msg info">${t("Measuring… this takes up to a minute: it asks an outside service what address the default route shows, then what each engine's trackers and peers see, and compares them. Inbound comes from the peers that actually connected.")}</div>`;
    out.scrollIntoView({ block: "nearest" });
    try {
        const r = await api("/api/network/check", {
            method: "POST", headers: { "Content-Type": "application/json" }, body: "{}",
        });
        let rows = "";
        for (const res of (r.results || [])) {
            const cls = res.status === "ok" ? "net-ok" : (res.status === "fail" ? "net-fail" : "net-warn");
            rows += `<div class="settings-row"><div class="sr-label"><span class="sr-key ${cls}">${esc(t(res.label))}</span></div>
                <div class="sr-field"><span class="${cls}">${esc(t(res.detail))}</span></div></div>`;
        }
        out.innerHTML = `<div class="settings-section"><div class="settings-section-title">${t("What actually happens")}</div>${rows}</div>`;
    } catch (e) {
        out.innerHTML = `<div class="result-msg error">${esc(t("Error: {msg}", { msg: e.message }))}</div>`;
    } finally {
        if (btn) { btn.disabled = false; btn.textContent = label; }
    }
}


// --- Jobs tab -------------------------------------------------------------
//
// A move can run for hours, so the one thing this view must get right is
// telling a job that is progressing apart from one that is stuck. It polls
// while it is on screen and stops when it is not: there is no point refreshing
// a table nobody is looking at, and a finished list does not change.

let _jobsTimer = null;

function startJobsPolling() {
    loadJobs();
    if (_jobsTimer === null) _jobsTimer = setInterval(loadJobs, 2000);
}

function stopJobsPolling() {
    if (_jobsTimer !== null) {
        clearInterval(_jobsTimer);
        _jobsTimer = null;
    }
}

// The torrent's name as the job recorded it. Jobs created before the name was
// stored fall back to the last path segment of the destination, which for a
// move is the release folder and so usually reads the same.
function jobName(j) {
    const p = j.params || {};
    if (p.name) return p.name;
    const target = p.target || "";
    const seg = target.split("/").filter(Boolean).pop();
    return seg || "-";
}

function _jobStateLabel(state) {
    switch (state) {
        case "pending": return t("Queued");
        case "running": return t("Running");
        // A move to a node, waiting for the node to hold a full copy.
        case "waiting": return t("Waiting for the node");
        case "verifying": return t("Verifying");
        case "done": return t("Done");
        case "failed": return t("Failed");
        case "cancelled": return t("Cancelled");
        default: return state;
    }
}

async function loadJobs() {
    const tbody = document.getElementById("jobs-tbody");
    if (!tbody) return;
    let jobs = [];
    try {
        jobs = await api("/api/jobs?limit=200");
    } catch (err) {
        tbody.innerHTML = `<tr><td colspan="7">${t("Could not load jobs")}: ${esc(err.message)}</td></tr>`;
        return;
    }
    if (!Array.isArray(jobs)) jobs = [];
    const activeOnly = document.getElementById("jobs-active-only");
    if (activeOnly && activeOnly.checked) {
        // "queued" is what the daemon calls a job waiting its turn; 4.3
        // looked for "pending" and hid every queued job.
        jobs = jobs.filter(j => ["queued", "pending", "running", "verifying", "cancelling", "waiting"].includes(j.state));
    }
    if (jobs.length === 0) {
        tbody.innerHTML = `<tr><td colspan="7">${t("Nothing running.")}</td></tr>`;
        return;
    }
    const esc = s => String(s == null ? "" : s).replace(/[&<>"']/g, ch =>
        ({"&":"&amp;","<":"&lt;",">":"&gt;","\"":"&quot;","'":"&#39;"}[ch]));
    tbody.innerHTML = jobs.map(j => {
        const pct = Math.min(100, Math.max(0, j.percent || 0));
        const running = ["queued", "pending", "running", "verifying", "waiting"].includes(j.state);
        const target = (j.params && j.params.target) || "";
        // The error is the whole story on a failed job, so it replaces the
        // progress bar rather than hiding in a tooltip.
        const progressCell = j.state === "failed"
            ? `<td class="job-error">${esc(j.error)}</td>`
            : `<td><div class="progress-bar"><div class="progress-fill${running ? " downloading" : ""}" style="width:${pct.toFixed(1)}%"></div></div>` +
              `<div class="progress-text">${pct.toFixed(1)}% ${!j.total_bytes ? "" : j.type === "tracker_rehost"
                  // A tracker host move counts torrents, not bytes.
                  ? "(" + t("{done} / {total} torrents", { done: j.progress_bytes, total: j.total_bytes }) + ")"
                  : "(" + formatBytes(j.progress_bytes) + " / " + formatBytes(j.total_bytes) + ")"}</div></td>`;
        const action = running
            ? `<td><button class="btn btn-small" data-id="${esc(j.id)}" data-on-click="cancelJob(this.dataset.id)">${t("Cancel")}</button></td>`
            : "<td></td>";
        return `<tr>` +
            `<td>${esc(_jobStateLabel(j.state))}</td>` +
            `<td>${esc(j.type)}</td>` +
            `<td class="job-torrent"><div class="job-name">${esc(jobName(j))}</div>` +
            `<div class="job-hash">${esc(j.info_hash)}</div></td>` +
            progressCell +
            `<td title="${esc(target)}">${esc(target)}</td>` +
            `<td>${j.created_at ? new Date(j.created_at * 1000).toLocaleString() : ""}</td>` +
            action +
            `</tr>`;
    }).join("");
}

async function cancelJob(id) {
    if (!await hydraConfirm(t("Cancel this job? A waiting job is dropped. A move to another engine stops after the current file and is put back as it was; another running move cannot be interrupted and finishes. A move to a node stops waiting: both copies are kept."))) return;
    try {
        const r = await fetch(`/api/jobs/${encodeURIComponent(id)}`, {
            method: "DELETE",
            headers: { "X-Api-Key": API_KEY },
        });
        if (!r.ok) {
            let msg = `HTTP ${r.status}`;
            try { const j = await r.json(); if (j && j.error) msg = j.error; } catch (_) { /* empty */ }
            hydraNotify(msg);
        }
    } catch (err) {
        hydraNotify(err.message);
    }
    loadJobs();
}

// ── Launch notices ──────────────────────────────────────────────────────────
//
// What changed, take care: the daemon lists them from its own state at
// /api/notices ([{id, level, title, body}]), in English, and the page
// translates them by their text. A notice the person acknowledged is kept by
// id in localStorage (hydranos.notice.<id>) and does not come back; one whose
// condition has ended is no longer listed. Everything the server sent goes
// through esc().
const NOTICE_ACK_PREFIX = "hydranos.notice.";

function _noticeAcked(id) {
    try { return localStorage.getItem(NOTICE_ACK_PREFIX + id) !== null; } catch (_) { return false; }
}

function _noticeAck(id) {
    try { localStorage.setItem(NOTICE_ACK_PREFIX + id, "1"); } catch (_) { /* private mode: it shows again */ }
}

async function showLaunchNotices() {
    let list;
    try { list = await api("/api/notices"); } catch (_) { return; }
    if (!Array.isArray(list)) return;
    const pending = list.filter(n => n && typeof n.id === "string" && n.id && !_noticeAcked(n.id));
    if (!pending.length) return;
    const overlay = document.getElementById("notices-modal");
    const box = document.getElementById("notices-list");
    if (!overlay || !box) return;
    box.innerHTML = pending.map(n => {
        const level = /^[a-z]+$/.test(n.level || "") ? n.level : "info";
        return '<div class="notice notice-' + level + '"><h4>' + esc(t(String(n.title || ""))) +
            "</h4><p>" + esc(t(String(n.body || ""))) + "</p></div>";
    }).join("");
    const ok = document.getElementById("notices-ok");
    ok.textContent = t("Got it");
    ok.onclick = () => {
        pending.forEach(n => _noticeAck(n.id));
        overlay.style.display = "none";
    };
    overlay.style.display = "";
}
window.addEventListener("DOMContentLoaded", () => { showLaunchNotices(); });
// end of the launch notices

// ── Dialogs ─────────────────────────────────────────────────────────────────
//
// Hydranos's own modal, never native hydraNotify()/await hydraConfirm(): those cannot be styled,
// they freeze the page, and an alert gives the reader no way out but OK, which
// is wrong for anything they might want to back out of.

let _hydraModalResolve = null;

function _hydraModalClose(value) {
    document.getElementById("hydra-modal").style.display = "none";
    const done = _hydraModalResolve;
    _hydraModalResolve = null;
    if (done) done(value);
}

// hydraDialog renders a title, a body and a set of buttons. Each button is
// {label, value, kind} where kind maps to the existing modal button styles.
// Returns the chosen value; Escape and a click on the backdrop resolve to null.
function hydraDialog(title, body, buttons) {
    return new Promise(resolve => {
        // A dialog opening over another must not strand the first one's caller.
        if (_hydraModalResolve) _hydraModalClose(null);
        _hydraModalResolve = resolve;

        document.getElementById("hydra-modal-title").textContent = title || "";
        const bodyEl = document.getElementById("hydra-modal-body");
        bodyEl.textContent = body || "";
        // Multi-line messages keep their line breaks rather than running on.
        bodyEl.style.whiteSpace = "pre-line";

        const actions = document.getElementById("hydra-modal-actions");
        actions.innerHTML = "";
        (buttons || [{ label: t("OK"), value: true, kind: "keep" }]).forEach(b => {
            const el = document.createElement("button");
            el.className = "btn-modal btn-" + (b.kind || "keep");
            el.textContent = b.label;
            el.onclick = () => _hydraModalClose(b.value);
            actions.appendChild(el);
        });

        const overlay = document.getElementById("hydra-modal");
        overlay.style.display = "";
        overlay.onclick = e => { if (e.target === overlay) _hydraModalClose(null); };
        document.addEventListener("keydown", function esc(e) {
            if (e.key === "Escape") {
                document.removeEventListener("keydown", esc);
                _hydraModalClose(null);
            }
        });
    });
}

// hydraNotify states something that has already happened: one way out.
// Called with a single argument it is a drop-in for hydraNotify().
function hydraNotify(title, body) {
    if (body === undefined) { body = title; title = t("Hydranos"); }
    return hydraDialog(title, body, [{ label: t("OK"), value: true, kind: "keep" }]);
}

// hydraConfirm asks before acting, and can always be declined. Called with a
// single argument it is a drop-in for await hydraConfirm() -- except that it returns a
// promise, so every caller must await it.
function hydraConfirm(title, body, okLabel, danger) {
    if (body === undefined) { body = title; title = t("Confirm"); }
    return hydraDialog(title, body, [
        { label: okLabel || t("Confirm"), value: true, kind: danger ? "delete" : "keep" },
        { label: t("Cancel"), value: false, kind: "cancel" },
    ]).then(v => v === true);
}

// hydraPrompt asks for one line of text. Resolves to the text, or null when
// the dialog is cancelled or dismissed.
function hydraPrompt(title, body, value, okLabel) {
    const shown = hydraDialog(title, body, [
        { label: okLabel || t("OK"), value: true, kind: "keep" },
        { label: t("Cancel"), value: false, kind: "cancel" },
    ]);
    // hydraDialog has drawn the body by now; the field goes under the text.
    const input = document.createElement("input");
    input.type = "text";
    input.value = value || "";
    input.spellcheck = false;
    input.style.cssText = "display:block;width:100%;box-sizing:border-box;margin-top:10px;font-family:monospace";
    input.addEventListener("keydown", e => { if (e.key === "Enter") { e.preventDefault(); _hydraModalClose(true); } });
    document.getElementById("hydra-modal-body").appendChild(input);
    input.focus();
    input.select();
    return shown.then(v => v === true ? input.value : null);
}


// ── Live refresh for agent rows ─────────────────────────────────────────────
//
// SSE carries this node's engines only, so rows on agents never move between
// hydrations. A short poll of the agent slice alone keeps them current without
// bringing back the full-list fetch that hydration replaced.
// The remote-row poller is gone: `/api/hoard/page` merges the fleet
// server-side now, so the browser is handed one list that already holds every
// node's rows.
//
// Leaving it in would have been worse than redundant. It read
// `/api/agents/torrents` -- an `empty_list_route!` that always answers `[]` --
// and then DROPPED every row whose agent was not local and not in that answer,
// which is exactly the merged remote rows. It never ran only because its guard
// tested a list that was always empty; pointing that guard at the real node
// list would have made it delete the fleet from the table every five seconds.


// ── The engines' network: one polygon, one vertex per engine ────────────────
//
// Two labelled dots said "Race" and "Hoard" because a node was those two
// engines. It is now one agent per engine, each with its own interface and its
// own exit address, so the shape has to grow: N vertices on a circle, joined by
// a neutral ring. The ring is deliberately neutral -- an edge coloured like a
// link would suggest the engines talk to each other, and they do not.
const NET_STATE_COLOR = { ok: "#3ddc84", warn: "#f5a524", bad: "#f2555a", off: "#4a5568" };

function _netPolyMarkup(engines, size) {
    const n = engines.length;
    if (!n) return "";
    const r = size / 2 - 4, cx = size / 2, cy = size / 2;
    const pts = engines.map((e, i) => {
        // First vertex at the top, so the same fleet always draws the same way.
        const a = -Math.PI / 2 + i * 2 * Math.PI / n;
        return n === 1 ? [cx, cy] : [cx + r * Math.cos(a), cy + r * Math.sin(a)];
    });
    const d = pts.map((p, i) => (i ? "L" : "M") + p[0].toFixed(1) + "," + p[1].toFixed(1)).join(" ") + (n > 2 ? " Z" : "");
    const ring = n > 1 ? `<path class="np-edge" d="${d}"/>` : "";
    const rr = n <= 3 ? 4.6 : (n <= 6 ? 4 : 3.4);
    const dots = pts.map((p, i) => {
        const e = engines[i];
        const cls = e.state === "warn" ? "np-node np-warn" : "np-node";
        return `<g class="${cls}"><title>${esc(_netRowName(e) + " — " + _netStateWord(e.state))}</title>` +
            `<circle cx="${p[0].toFixed(1)}" cy="${p[1].toFixed(1)}" r="${rr}" fill="${NET_STATE_COLOR[e.state] || NET_STATE_COLOR.off}"/></g>`;
    }).join("");
    return `<svg width="${size}" height="${size}" viewBox="0 0 ${size} ${size}">${ring}${dots}</svg>`;
}

// What the colour means, said exactly: it is the OUTBOUND exit probe (an echo
// service asked "what address do you see"), not inbound reachability. 4.3 said
// "reachable" for a probe that answered, which no peer had tested; inbound is
// the header's health dot (`/api/port-forward`).
function _netStateWord(s) {
    return s === "ok" ? t("exit probe answered")
        : s === "bad" ? t("exit probe got no answer")
        : s === "off" ? t("offline")
        : s === "unknown" ? t("exit address unknown (exit probe off)")
        : t("no answer yet from its interface");
}

// A row's name: the engine id (4.3 printed "local" on every row).
function _netRowName(e) {
    return e.local === false ? (e.agent || "") : (e.engine || e.agent || "");
}

async function updateNetPoly() {
    const el = document.getElementById("net-poly");
    if (!el) return;
    let d;
    try { d = await api("/api/network/engines"); } catch (e) { return; }
    _netEngines = (d && d.engines) || [];
    el.innerHTML = _netPolyMarkup(_netEngines, 30);
    const worst = _netEngines.some(e => e.state === "bad") ? "bad"
        : _netEngines.some(e => e.state === "off") ? "off"
        : _netEngines.some(e => e.state === "unknown") ? "unknown"
        : _netEngines.some(e => e.state === "warn") ? "warn" : "ok";
    // "engine", not "agent". The dots ARE the engines -- one vertex each --
    // and this panel lists them by engine id, so the tooltip was the only
    // place still using the 3.x word for them.
    el.title = tp(_netEngines.length, "{n} engine", "{n} engines", { n: _netEngines.length })
        + " — " + _netStateWord(worst);

    // The address only when there is ONE. Several engines behind several
    // tunnels have several exits, and printing one of them would name an
    // address most of the traffic does not leave by.
    const exits = (d && d.exits && d.exits.length) ? d.exits
        : [...new Set(_netEngines.filter(e => e.local !== false && e.network !== "i2p").map(e => e.exit_ip || e.exit_ip_v6).filter(Boolean))];
    if (exits.length === 1) {
        if (exits[0].includes(":")) _renderHeaderIP("", exits[0]);
        else _renderHeaderIP(exits[0], d.exit_ip_v6 || "");
    } else if (exits.length > 1) {
        const hdr = document.getElementById("header-exit-ip");
        if (hdr) {
            hdr.textContent = tp(exits.length, "{n} exit", "{n} exits", { n: exits.length });
        }
    }
    if (!exits.length) {
        const hdr = document.getElementById("header-exit-ip");
        if (hdr) { hdr.textContent = _netEngines.length && _netEngines.every(e => e.network === "i2p") ? "I2P" : t("Exit address unknown"); hdr.title = ""; }
    }
    const hdr = document.getElementById("header-exit-ip");
    if (hdr) hdr.title = _netEngines.map(e => _netRowName(e) + " · " + _netRouteLabel(e) + ": "
        + (e.network === "i2p" ? t("No public IP (I2P)") : [e.exit_ip, e.exit_ip_v6].filter(Boolean).map(incoExitIP).join(" / ") || t("Exit address unknown"))).join("\n");
    if (document.getElementById("net-panel")?.classList.contains("open")) _renderNetPanelRows();
}

// The API reports the configured route alongside each measurement. Older
// servers can only identify I2P and an explicit interface; do not infer a VPN.
function _netRouteLabel(e) {
    if (e.network === "i2p") return "I2P";
    switch (e.route_kind) {
        case "wireguard": return t("VPN") + " · WireGuard";
        case "gluetun": return t("VPN") + " · Gluetun";
        case "proxy": return t("Proxy") + " · SOCKS5";
        case "announce_proxy": return t("Proxy") + " · " + t("HTTP/announces");
        case "direct": return t("Direct route");
        case "interface": return t("Interface");
        default: return e.bind_interface ? t("Interface") : t("Path unknown");
    }
}

function _netPanelRowsMarkup(engines) {
    return engines.map(e => {
        const i2p = e.network === "i2p";
        const addresses = i2p ? esc(t("No public IP (I2P)"))
            : [e.exit_ip, e.exit_ip_v6].filter(Boolean).map(ip => esc(incoExitIP(ip))).join("<br>") || esc(t("Exit address unknown"));
        const where = e.bind_interface ? " · " + esc(_ifaceName(e.bind_interface)) : "";
        const port = e.listen_port ? " · " + esc(t("port {port}", {port: e.listen_port})) : "";
        const state = i2p ? (e.state === "ok" ? t("I2P session active") : t("I2P session unavailable")) : _netStateWord(e.state);
        return `<div class="net-row">
            <div class="nr-dot" style="background:${NET_STATE_COLOR[e.state] || NET_STATE_COLOR.off}" title="${esc(state)}"></div>
            <div><div class="nr-name">${esc(_netRowName(e))} <span class="nr-route">${esc(_netRouteLabel(e))}</span></div>
            <div class="nr-sub">${esc(e.role || "")}${where}${port} · ${esc(state)}</div></div>
            <div class="nr-ip">${addresses}</div>
        </div>`;
    }).join("") || `<div class="net-row"><div></div><div class="nr-sub">${esc(t("No engine measured yet"))}</div><div></div></div>`;
}

function _renderNetPanelRows() {
    const rows = document.getElementById("net-panel-rows");
    if (rows) rows.innerHTML = _netPanelRowsMarkup(_netEngines);
}
let _netPanelFrom = null;

// The panel grows out of the polygon: same object, one opening it, the other
// being it. transform-origin is the polygon's centre expressed in the panel's
// own box, so the animation starts exactly where the click landed.
function openNetPanel(from) {
    const panel = document.getElementById("net-panel");
    const scrim = document.getElementById("net-panel-scrim");
    if (!panel || !from) return;
    panel.inert = false;
    _renderNetPanelRows();
    _netPanelFrom = from;
    from.setAttribute("aria-expanded", "true");

    const r = from.getBoundingClientRect();
    panel.style.visibility = "hidden";
    panel.classList.add("open");
    const h = panel.offsetHeight, w = panel.offsetWidth;
    panel.classList.remove("open");
    panel.style.visibility = "";
    const top = Math.max(12, Math.min(r.bottom + 10, window.innerHeight - h - 12));
    const left = Math.min(Math.max(12, r.right - w), window.innerWidth - w - 12);
    panel.style.top = top + "px";
    panel.style.left = left + "px";
    panel.style.transformOrigin = `${(r.left + r.width / 2 - left).toFixed(0)}px ${(r.top + r.height / 2 - top).toFixed(0)}px`;
    requestAnimationFrame(() => { panel.classList.add("open"); scrim.classList.add("open"); panel.querySelector("button")?.focus(); });
}

function closeNetPanel() {
    if (_netPanelFrom) { _netPanelFrom.setAttribute("aria-expanded", "false"); _netPanelFrom.focus(); }
    const panel = document.getElementById("net-panel");
    const scrim = document.getElementById("net-panel-scrim");
    if (panel) { panel.classList.remove("open"); panel.inert = true; }
    if (scrim) scrim.classList.remove("open");
}
document.addEventListener("keydown", e => {
    const panel = document.getElementById("net-panel");
    if (!panel?.classList.contains("open")) return;
    if (e.key === "Escape") closeNetPanel();
    if (e.key === "Tab") {
        const buttons = panel.querySelectorAll("button");
        const first = buttons[0], last = buttons[buttons.length - 1];
        if (e.shiftKey && document.activeElement === first) { e.preventDefault(); last.focus(); }
        else if (!e.shiftKey && document.activeElement === last) { e.preventDefault(); first.focus(); }
    }
});

// --- WireGuard, managed by Hydranos ------------------------------------------
//
// One engine, one configuration file, one tunnel. The page is built around
// that: there is no global tunnel to turn on, only a row per engine, because
// two engines sharing a tunnel leave by the same address with the same
// forwarded port, which is the arrangement this feature exists to replace.
//
// The .conf files are uploaded, never displayed. They hold a private key, and
// nothing here asks the API for their contents.

let _wgState = null;

async function netWgLoad() {
    const body = document.getElementById("net-wg-body");
    if (!body) return;
    const first = !_wgState;
    try {
        _wgState = await api("/api/network/wireguard");
    } catch (e) {
        body.innerHTML = `<div class="result-msg error">${esc(t("Error: {msg}", { msg: e.message }))}</div>`;
        return;
    }
    // The first answer decides which listen ports are the operator's to set,
    // and that section is drawn outside this one. Redraw the panel once --
    // only once, since the second pass finds _wgState already there.
    if (first) {
        netModeRender();
        return;
    }
    netWgRender();
}

function _wgEngineRows() {
    const rows = [{ id: "race", role: "race" }, { id: "hoard", role: "hoard" }];
    for (const e of _netExtras()) rows.push({ id: e.id, role: e.role });
    return rows;
}

// _wgAgentName is what the operator calls this thing everywhere else in the
// UI. The block header used to print "id . role", which on the two primaries
// is "race . race": twice the same word, neither of them the name.
function _wgAgentName(id) { return "local-" + id; }

function _wgTunnelFor(engineId) {
    return ((_wgState && _wgState.tunnels) || []).find(x => x.engine === engineId) || null;
}

function _wgAge(seconds) {
    if (!seconds && seconds !== 0) return t("never");
    if (seconds < 90) return t("{n}s ago", { n: Math.round(seconds) });
    return t("{n} min ago", { n: Math.round(seconds / 60) });
}

function netWgRender() {
    const body = document.getElementById("net-wg-body");
    if (!body || !_wgState) return;
    if (!_wgState.supported) {
        body.innerHTML = `<p class="sr-desc">${esc(t(_wgState.unsupported_reason || ""))}</p>`;
        return;
    }
    const files = _wgState.configs || [];
    const providers = (_wgState.providers || []).map(p => ({
        value: p.ID || p.id, label: p.Label || p.label,
        note: p.Note || p.note, kind: p.PortForward || p.port_forward,
    }));

    let status = "";
    if ((_wgState.tunnels || []).length) {
        let rows = "";
        for (const tn of _wgState.tunnels) {
            const cls = tn.up ? "net-ok" : "net-fail";
            const facts = [
                tn.forwarded_port ? t("port {p}", { p: tn.forwarded_port }) : t("no incoming port"),
                tn.endpoint || "",
                t("handshake {age}", { age: _wgAge(tn.handshake_age_seconds) }),
            ].filter(Boolean).join(" · ");
            // The degradation is one word with the explanation behind it. It
            // is permanent on this platform, and four lines of it per row
            // buried everything that actually changes.
            const degraded = tn.degraded
                ? ` <span class="net-warn" title="${esc(tn.degraded)}">${esc(t("IPv4 only"))}</span>` : "";
            // Where the tracker names are asked: the file's DNS through the
            // tunnel, or -- with no DNS line -- the host's resolver, which
            // tells the host's DNS provider every tracker this engine uses.
            const dns = tn.dns_leak
                ? `<span class="sr-desc net-warn" title="${esc(t("Add a DNS = line to this WireGuard file to resolve tracker names inside the tunnel."))}">${esc(t("tracker names resolved by the host's DNS (name leak)"))}</span>`
                : ((tn.dns || []).length ? `<span class="sr-desc">${esc(t("DNS {servers} through the tunnel", { servers: tn.dns.join(", ") }))}</span>` : "");
            rows += `<div class="settings-row">
                <div class="sr-label"><span class="sr-key">${esc(_wgAgentName(tn.engine))}</span>
                <span class="sr-desc">${esc(tn.device)} · ${esc(tn.provider_label || tn.provider || "")}</span></div>
                <div class="sr-field" style="flex-direction:column;align-items:flex-end;gap:2px">
                    <span class="${cls}">${esc(tn.up ? t("carrying traffic")
                        : (tn.created === false || tn.present === false) ? t("down: this engine reaches nobody")
                        : t("no recent handshake"))}${degraded}</span>
                    <span class="sr-desc">${esc(facts)}</span>
                    ${dns}
                    ${tn.last_error ? `<span class="sr-desc net-fail" title="${esc(tn.last_error)}">${esc(t("last attempt failed"))}</span>` : ""}
                </div>
            </div>`;
        }
        status = `<div class="settings-section"><div class="settings-section-title">${t("Live tunnels")}</div>${rows}</div>`;
    }

    let fileRows = "";
    for (const f of files) {
        fileRows += `<div class="settings-row">
            <div class="sr-label"><span class="sr-key">${esc(f.name)}</span>
            <span class="sr-desc">${f.error ? esc(f.error) : esc((f.address || "") + (f.endpoint ? " to " + f.endpoint : ""))}</span></div>
            <div class="sr-field"><button class="btn-small btn-danger" data-name="${esc(f.name)}" data-on-click="netWgDeleteConfig(this.dataset.name)">${t("Remove")}</button></div>
        </div>`;
    }
    if (!fileRows) fileRows = `<p class="sr-desc">${t("No configuration file yet. Download one from your provider and add it here.")}</p>`;

    // One labelled block per agent. The controls used to sit on a single line
    // with no labels at all, and the provider menu -- the field that decides
    // whether an incoming port can be had -- was indistinguishable from the
    // rest of the row.
    let agentBlocks = "";
    for (const e of _wgEngineRows()) {
        const cur = _wgCurrentFor(e.id);
        // One choice per agent, three kinds: a tunnel (a file), "Direct" (the
        // default route, on purpose) or nothing -- which the kill switch
        // blocks, so it says so in the option itself.
        const outOpts = [
            { value: "", label: "Not assigned (blocked by the kill switch)" },
            { value: "direct", label: "Direct (default interface)" },
        ].concat(files.map(f => ({ value: f.name, label: f.name })));
        const outVal = cur.assignment === "tunnel" ? cur.config_file : cur.assignment === "direct" ? "direct" : "";
        const prov = providers.find(p => p.value === cur.provider) || {};
        const manual = prov.kind === "manual" || (cur.port_forward || "").toLowerCase() === "manual";
        agentBlocks += `<div class="settings-section">
            <div class="settings-section-title">${esc(_wgAgentName(e.id))}${e.role && e.role !== e.id ? " · " + esc(e.role) : ""}</div>
            ${_netOptionSelect("wg-file-" + e.id, "Way out", outVal, outOpts,
                "A .conf from your provider brings a tunnel up for this agent (one file per agent: two agents on one file share one address and one port). Direct: it leaves by the host's default interface, on purpose. Not assigned: the kill switch keeps it off the network.")}
            ${_netOptionSelect("wg-prov-" + e.id, "Provider", cur.provider, providers,
                prov.note || "Who the configuration comes from. This is what says whether an incoming port can be asked for at all.",
                e.id)}
            <div id="wg-manual-${esc(e.id)}" style="${manual ? "" : "display:none"}">
                ${_netField("wg-port-" + e.id, "Port given by the provider", "number", cur.manual_port || "",
                    "This provider assigns the port on its own website, so Hydranos cannot ask for it. Type the one you were given.")}
            </div>
        </div>`;
    }

    body.innerHTML = `${status}
        <div class="settings-section"><div class="settings-section-title">${t("Configuration files")}</div>
            <p class="sr-desc" style="margin:.2em 0 .8em">${t("A file is stored on this node and never shown again: it carries the tunnel's private key. Hydranos reads the address, the peer and the keys from it, and decides the routing itself, so your host keeps its own default route.")}</p>
            ${fileRows}
            <div class="settings-row"><div class="sr-label"><span class="sr-key">${t("Add a file")}</span></div>
            <div class="sr-field"><input type="file" id="wg-upload" accept=".conf"> <button class="btn-small" data-on-click="netWgUpload()">${t("Upload")}</button></div></div>
        </div>
        ${agentBlocks}
        <div style="margin:.6em 0"><button class="btn-primary" data-on-click="netWgSave()">${t("Save the tunnels")}</button></div>
        <div id="net-wg-result"></div>`;
}

// netWgProviderChanged swaps the hint and shows the manual port box only for
// the providers that need one. A number box on a NAT-PMP provider is an
// invitation to type a port that will be replaced within the minute.
function netWgProviderChanged(agentId) {
    const sel = document.getElementById("wg-prov-" + agentId);
    if (!sel) return;
    const p = ((_wgState && _wgState.providers) || []).find(x => (x.ID || x.id) === sel.value) || {};
    const row = sel.closest(".settings-row");
    const desc = row ? row.querySelector(".sr-desc") : null;
    if (desc) desc.textContent = t(p.Note || p.note || "");
    const box = document.getElementById("wg-manual-" + agentId);
    if (box) box.style.display = ((p.PortForward || p.port_forward) === "manual") ? "" : "none";
}

// _wgCurrentFor reads what an engine runs today. The live tunnel is the truth
// when there is one: the config file may have been edited since.
function _wgCurrentFor(engineId) {
    const tn = _wgTunnelFor(engineId);
    const cfg = ((_wgState && _wgState.engines) || {})[engineId] || {};
    return {
        enabled: !!tn || !!cfg.enabled,
        assignment: tn ? "tunnel" : (cfg.assignment || (cfg.enabled ? "tunnel" : "none")),
        provider: (tn && tn.provider) || cfg.provider || "proton",
        config_file: cfg.config_file || "",
        manual_port: cfg.manual_port || 0,
    };
}


async function netWgUpload() {
    const out = document.getElementById("net-wg-result");
    const input = document.getElementById("wg-upload");
    if (!input || !input.files || !input.files[0]) {
        out.innerHTML = `<div class="result-msg error">${t("Pick a .conf file first.")}</div>`;
        return;
    }
    const fd = new FormData();
    fd.append("file", input.files[0]);
    try {
        const r = await api("/api/network/wireguard/configs", { method: "POST", body: fd });
        out.innerHTML = `<div class="result-msg success">${esc(t(r.note || "Stored."))}</div>`;
        await netWgLoad();
    } catch (e) {
        out.innerHTML = `<div class="result-msg error">${esc(t("Error: {msg}", { msg: e.message }))}</div>`;
    }
}

async function netWgDeleteConfig(name) {
    const out = document.getElementById("net-wg-result");
    if (!confirm(t("Remove {name}? The engine using it will not come up until another file is chosen.", { name }))) return;
    try {
        await api("/api/network/wireguard/configs/" + encodeURIComponent(name), { method: "DELETE" });
        await netWgLoad();
    } catch (e) {
        out.innerHTML = `<div class="result-msg error">${esc(t("Error: {msg}", { msg: e.message }))}</div>`;
    }
}

async function netWgSave() {
    const out = document.getElementById("net-wg-result");
    const engines = _wgEngineRows().map(function (e) {
        const file = document.getElementById("wg-file-" + e.id);
        const prov = document.getElementById("wg-prov-" + e.id);
        const port = document.getElementById("wg-port-" + e.id);
        const out = file ? file.value : "";
        const assignment = out === "direct" ? "direct" : out ? "tunnel" : "none";
        return {
            engine_id: e.id,
            assignment,
            enabled: assignment === "tunnel",
            config_file: assignment === "tunnel" ? out : "",
            provider: prov ? prov.value : "",
            manual_port: port ? Number(port.value || 0) : 0,
            // Empty means "whatever this provider does", which is the honest
            // default: the provider table is what knows, and a mode written
            // here would freeze today's answer into the config.
            port_forward: "",
        };
    });
    try {
        const r = await api("/api/network/wireguard/engines", {
            method: "POST", headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ engines }),
        });
        let extra = "";
        for (const w of (r.warnings || [])) extra += `<div class="result-msg info" style="margin:.3em 0">${esc(t(w))}</div>`;
        out.innerHTML = extra + `<div class="result-msg success">${esc(t(r.note || "Saved."))}</div>`;
        if (r.restart_required) {
            _setRestartBanner(t("Saved. The tunnels come up at the next restart, before the engines start.") +
                ` <button class="btn-small btn-danger" data-on-click="restartDaemon()" style="margin-left:8px">${t("Apply and restart")}</button>`);
        }
    } catch (e) {
        out.innerHTML = `<div class="result-msg error">${esc(t("Error: {msg}", { msg: e.message }))}</div>`;
    }
}

// ---------------------------------------------------------------------------
// Workflows
// ---------------------------------------------------------------------------
//
// Conditions in, actions out. The field catalogue is fetched from the daemon
// rather than duplicated here: rules::FIELDS is the one source, so a field
// cannot exist in the editor and be rejected on save.
//
// ⚠️ Every value below is interpolated through esc(), including inside
// attributes. Torrent names and tracker messages are hostile input -- a table
// column once grew to 1798px because a tracker error closed an attribute and
// the rest was reinjected as markup.

let _wfFields = null;
let _wfGroups = [];
let _wfEditing = null;
let _wfEditingEnabled = false;

async function loadWorkflowFields() {
    if (_wfFields) return _wfFields;
    const d = await api("/api/workflows/fields");
    _wfFields = d.fields || [];
    _wfGroups = d.groups || [];
    return _wfFields;
}

async function updateWorkflows() {
    // Both before anything is drawn: a row built before the lists arrive would
    // fall back to a free-text box and stay one.
    await Promise.all([loadWorkflowFields(), _loadWfChoices()]);
    const body = document.getElementById("wf-list");
    try {
        const rows = await api("/api/workflows");
        if (!rows.length) {
            body.innerHTML = `<tr><td colspan="6" class="sr-desc">${t("No workflow yet.")}</td></tr>`;
        } else {
            body.innerHTML = rows.map(w => {
                const acts = (w.then || []).map(a => a.type).join(", ");
                const onEvent = w.trigger === "completed" || w.trigger === "added";
                // An event workflow has no last pass: what it did is in the
                // activity below, one line per download.
                const last = onEvent ? "" : (w.last_run ? new Date(w.last_run * 1000).toLocaleString() : "never");
                // No run buttons on an event workflow: running it "now" would
                // mean inventing a completion. Preview, in Edit, shows which
                // downloads it would act on.
                const runs = onEvent ? "" : `
                        <button class="btn-small" data-id="${esc(w.id)}" data-on-click="runWorkflow(this.dataset.id, true)">${t("Dry-run")}</button>
                        <button class="btn-small" data-id="${esc(w.id)}" data-on-click="runWorkflow(this.dataset.id, false)">${t("Run now")}</button>`;
                return `<tr>
                    <td><input type="checkbox" ${w.enabled ? "checked" : ""}
                        data-id="${esc(w.id)}" data-on-change="toggleWorkflow(this.dataset.id, this.checked)"></td>
                    <td><strong>${esc(w.name)}</strong>${_wfProblemHtml(w.problem)}</td>
                    <td>${w.trigger === "added" ? esc(t("when added")) : onEvent ? esc(t("on completion")) : `${esc(String(w.interval_secs))}s`}</td>
                    <td>${esc(last)}</td>
                    <td>${esc(acts)}</td>
                    <td>${runs}
                        <button class="btn-small" data-id="${esc(w.id)}" data-on-click="editWorkflow(this.dataset.id)">${t("Edit")}</button>
                        <button class="btn-small" data-id="${esc(w.id)}" data-on-click="deleteWorkflow(this.dataset.id)">${t("Delete")}</button>
                    </td>
                </tr>`;
            }).join("");
        }
    } catch (e) {
        body.innerHTML = `<tr><td colspan="6">${esc(e.message)}</td></tr>`;
    }
    loadWorkflowActivity();
    loadLinkIndexStatus();
}

// Hardlink conditions read an index a background thread keeps; a rule on them
// only sees the torrents it has measured, so say how far it has got.
async function loadLinkIndexStatus() {
    const el = document.getElementById("wf-links");
    if (!el) return;
    try {
        const d = await api("/api/workflows/links");
        const parts = [];
        const pct = d.catalogue ? Math.floor(100 * d.measured / d.catalogue) : 0;
        parts.push(`Hardlink index: ${fmtInt(d.measured)} of ${fmtInt(d.catalogue)} torrents measured (${pct}%). ` +
                   `Hardlink conditions only match measured torrents.`);
        if (d.data_missing) parts.push(`${fmtInt(d.data_missing)} with their files missing`);
        if (d.partly_missing) parts.push(`${fmtInt(d.partly_missing)} with some files missing`);
        const sw = d.sweep || {};
        if (sw.total && sw.done < sw.total) {
            parts.push(`measuring ${fmtInt(sw.done)} / ${fmtInt(sw.total)} (${fmtInt(sw.files_per_sec)} files/s)`);
        }
        el.textContent = parts.join(" · ");
    } catch (e) {
        el.textContent = "";
    }
}

async function loadWorkflowActivity() {
    const body = document.getElementById("wf-activity");
    try {
        const d = await api("/api/workflows/activity");
        const rows = d.activity || [];
        if (!rows.length) {
            body.innerHTML = `<tr><td colspan="6" class="sr-desc">${t("Nothing yet.")}</td></tr>`;
            return;
        }
        body.innerHTML = rows.map(e => `<tr>
            <td>${esc(new Date(e.at * 1000).toLocaleString())}</td>
            <td>${esc(e.workflow_name)}</td>
            <td title="${esc(e.torrent_name)}">${esc((e.torrent_name || "").substring(0, 48))}</td>
            <td>${esc(e.action)}</td>
            <td>${esc(e.outcome)}</td>
            <td>${esc(e.detail)}</td>
        </tr>`).join("");
    } catch (e) {
        body.innerHTML = `<tr><td colspan="6">${esc(e.message)}</td></tr>`;
    }
}

function newWorkflow() {
    _wfEditingEnabled = false;
    _wfEditing = null;
    document.getElementById("wf-name").value = "";
    document.getElementById("wf-trigger").value = "schedule";
    _wfSyncTrigger();
    document.getElementById("wf-interval").value = 900;
    document.getElementById("wf-cap").value = 500;
    wfRootGroup();
    document.getElementById("wf-actions").innerHTML = "";
    const _r = document.getElementById("wf-result");
    _r.textContent = "";
    _r.className = "result-msg";
    addCondRow();
    addActionRow();
    document.getElementById("wf-form").style.display = "";
}

// The timer's settings mean nothing to an event workflow, and showing them
// invites the question of which one wins.
function _wfSyncTrigger() {
    const trig = document.getElementById("wf-trigger").value;
    const onEvent = trig !== "schedule";
    document.querySelectorAll("#wf-form .wf-schedule-only").forEach(el => { el.style.display = onEvent ? "none" : ""; });
    document.querySelectorAll("#wf-form .wf-completed-only").forEach(el => { el.style.display = trig === "completed" ? "" : "none"; });
    document.querySelectorAll("#wf-form .wf-added-only").forEach(el => { el.style.display = trig === "added" ? "" : "none"; });
}

function hideWorkflowForm() {
    document.getElementById("wf-form").style.display = "none";
}

// The value lists the editor offers, fetched once when the tab opens. Typing a
// category by hand is how a rule ends up pointing at one that does not exist:
// it matches nothing and looks perfectly correct doing it.
let _wfChoices = null;

async function _loadWfChoices() {
    if (_wfChoices) return _wfChoices;
    const grab = async (url, pick) => {
        try { return pick(await api(url)) || []; } catch (e) { return []; }
    };
    const [categories, tags, engines, trackers] = await Promise.all([
        grab("/api/categories", d => (d || []).map(c => c.name)),
        grab("/api/tags", d => Array.isArray(d) ? d.map(t => t.name || t) : []),
        grab("/api/engines", d => (d || []).map(e => e.id || e.name)),
        grab("/api/trackers", d => (d || []).map(r => r.host)),
    ]);
    _wfChoices = { categories, tags, engines, trackers };
    return _wfChoices;
}

/// The value control for a field: a list when the set of values is known, a
/// box when it is not.
// The value box follows the FIELD's kind. A free-text box for a number is how
// a rule ends up holding "2 days" where the engine wants "2d", or a category
// that does not exist: it looks right, matches nothing, and says nothing.
const WF_UNITS = {
    duration: [["s", "seconds"], ["m", "minutes"], ["h", "hours"], ["d", "days"]],
    size: [["MB", "MB"], ["GB", "GB"], ["TB", "TB"], ["MiB", "MiB"], ["GiB", "GiB"], ["TiB", "TiB"]],
};

// "500GiB" -> ["500", "GiB"] ; "2d" -> ["2", "d"]. Splitting on the number is
// enough: every unit the engine parses is a suffix.
function _wfSplitUnit(value, kind) {
    const units = WF_UNITS[kind] || [];
    const m = String(value == null ? "" : value).trim().match(/^(-?[\d.]*)\s*(.*)$/);
    const num = m ? m[1] : "";
    let unit = m ? m[2].trim() : "";
    if (!units.some(u => u[0].toLowerCase() === unit.toLowerCase())) {
        unit = kind === "duration" ? "d" : "GiB";
    } else {
        unit = units.find(u => u[0].toLowerCase() === unit.toLowerCase())[0];
    }
    return [num, unit];
}

function _wfValueControl(f, value) {
    const kind = f.kind || "text";
    // A fixed set of values the engine itself defined: state, and every bool.
    const fixed = Array.isArray(f.choices) && f.choices.length ? f.choices : null;
    const list = _wfChoiceList(f) || fixed;
    if (list) {
        return `<select class="wf-c-val">`
            + list.map(o => `<option value="${esc(o)}" ${o === value ? "selected" : ""}>${esc(o)}</option>`).join("")
            + `</select>`;
    }
    if (kind === "number" || kind === "percent") {
        const extra = kind === "percent" ? ` min="0" max="100"` : "";
        // Strip any unit carried over from a size or duration field: a number
        // input silently shows nothing when its value will not parse.
        const num = (String(value == null ? "" : value).match(/^-?[\d.]*/) || [""])[0];
        return `<input type="number" step="any" class="wf-c-val" placeholder="0"`
            + `${extra} value="${esc(num)}" autocomplete="off">`;
    }
    if (kind === "duration" || kind === "size") {
        const [num, unit] = _wfSplitUnit(value, kind);
        // Two controls, one value: the unit is part of what gets sent, and
        // typing it by hand is the mistake this is here to remove.
        return `<input type="number" step="any" min="0" class="wf-c-val" placeholder="0"`
            + ` value="${esc(num)}" autocomplete="off">`
            + `<select class="wf-c-unit">`
            + WF_UNITS[kind].map(([u, lbl]) =>
                `<option value="${esc(u)}" ${u === unit ? "selected" : ""}>${esc(lbl)}</option>`).join("")
            + `</select>`;
    }
    return `<input type="text" class="wf-c-val" placeholder="value" value="${esc(value == null ? "" : value)}" autocomplete="off">`;
}

// "For at least": any condition may be required to have held this long. Empty
// is the condition as it always was, judged on the torrent as it is now.
// Hours or days only: the engine writes `36h` / `7d`, and a pass runs every
// quarter hour, so a finer unit would promise a precision it does not have.
// Hidden on an event workflow (.wf-schedule-only): an event fires once.
function _wfForControl(value) {
    let num = "", unit = "d";
    const m = String(value == null ? "" : value).trim().match(/^([\d.]+)\s*([smhd]?)$/i);
    if (m) {
        // Seconds and minutes are valid for the engine; the box shows hours.
        const secs = parseFloat(m[1]) * ({ s: 1, m: 60, h: 3600, d: 86400 }[(m[2] || "s").toLowerCase()]);
        if (secs > 0) {
            unit = secs % 86400 === 0 ? "d" : "h";
            num = String(Math.round((secs / (unit === "d" ? 86400 : 3600)) * 100) / 100);
        }
    }
    return `<span class="wf-c-for wf-schedule-only" title="${esc(t("The condition counts only once it has held this long without a break. Empty: judged on the torrent as it is now."))}">`
        + `<span class="sr-desc">${esc(t("for at least"))}</span>`
        + `<input type="number" step="any" min="0" class="wf-c-for-n" placeholder="0" value="${esc(num)}" autocomplete="off">`
        + `<select class="wf-c-for-u">`
        + [["h", t("hours")], ["d", t("days")]].map(([u, lbl]) =>
            `<option value="${u}" ${u === unit ? "selected" : ""}>${esc(lbl)}</option>`).join("")
        + `</select></span>`;
}

function _wfChoiceList(f) {
    if (!f) return null;
    if (Array.isArray(f.choices) && f.choices.length) return f.choices;
    const src = f.choices_from;
    if (!src || !_wfChoices) return null;
    const list = _wfChoices[src];
    return list && list.length ? list : null;
}

function addCondRow(cond, wrap) {
    wrap = wrap || document.querySelector("#wf-conds .wf-kids");
    if (!wrap) { wfRootGroup(); wrap = document.querySelector("#wf-conds .wf-kids"); }
    // One <optgroup> per group, in the order the daemon gives. A field whose
    // group is not listed goes in a group of its own after those, and a field
    // with none (an older daemon) loose at the end: never dropped from the list.
    const optOf = f =>
        `<option value="${esc(f.name)}" ${cond && cond.field === f.name ? "selected" : ""}>${esc(f.label || f.name)}</option>`;
    const order = _wfGroups.slice();
    for (const f of _wfFields) if (f.group && !order.includes(f.group)) order.push(f.group);
    let opts = order.map(g => {
        const inG = _wfFields.filter(f => f.group === g);
        return inG.length ? `<optgroup label="${esc(g)}">${inG.map(optOf).join("")}</optgroup>` : "";
    }).join("");
    opts += _wfFields.filter(f => !f.group).map(optOf).join("");
    const f0 = _wfFields.find(x => x.name === (cond ? cond.field : (_wfFields[0] || {}).name));
    const div = document.createElement("div");
    div.className = "wf-row";
    div.innerHTML = `
        <select class="wf-c-field" data-on-change="syncCondOps(this)">${opts}</select>
        <select class="wf-c-op"></select>
        ${_wfValueControl(f0, cond ? cond.value : "")}
        ${_wfForControl(cond ? cond.for : "")}
        <span class="sr-desc wf-c-hint"></span>
        <button class="btn-cancel wf-row-del" data-on-click="this.parentElement.remove()" title="${t("Remove this condition")}">${t("Remove")}</button>`;
    wrap.appendChild(div);
    if (cond) div.querySelector(".wf-c-op").dataset.want = cond.op;
    if (cond && cond.tag) div.dataset.wantTag = cond.tag;
    syncCondOps(div.querySelector(".wf-c-field"));
}

// A group: its own AND/OR, its children, and the two buttons that grow it.
// The tree the engine already accepts, which the flat list could not express:
// "(tracker is A or tracker is B) and ratio >= 2" needed the ratio written
// twice, and there was no way to write it at all.
function addGroupRow(node, wrap) {
    wrap = wrap || document.querySelector("#wf-conds .wf-kids");
    const div = document.createElement("div");
    div.className = "wf-group";
    const kind = node && (node.kind === "any" || node.kind === "none") ? node.kind : "all";
    // The kind drives the colour of the rule running down the left, so the
    // operator and everything it governs are one shape rather than a select
    // sitting above an unrelated pile.
    div.dataset.kind = kind;
    div.innerHTML = `
        <div class="wf-group-head">
            <select class="wf-g-kind">
                <option value="all" ${kind === "all" ? "selected" : ""}>${esc(t("all of these (AND)"))}</option>
                <option value="any" ${kind === "any" ? "selected" : ""}>${esc(t("any of these (OR)"))}</option>
                <option value="none" ${kind === "none" ? "selected" : ""}>${esc(t("none of these (NOT)"))}</option>
            </select>
            <button class="btn-cancel wf-g-del">${esc(t("Remove"))}</button>
        </div>
        <div class="wf-kids"></div>
        <div class="wf-group-foot">
            <button class="btn-small wf-g-cond">${esc(t("+ Condition"))}</button>
            <button class="btn-small wf-g-group">${esc(t("+ Group"))}</button>
        </div>`;
    const kids = div.querySelector(".wf-kids");
    const kindSel = div.querySelector(".wf-g-kind");
    kindSel.onchange = () => { div.dataset.kind = kindSel.value; };
    div.querySelector(".wf-g-cond").onclick = () => addCondRow(null, kids);
    div.querySelector(".wf-g-group").onclick = () => addGroupRow(null, kids);
    div.querySelector(".wf-g-del").onclick = () => div.remove();
    wrap.appendChild(div);
    (node && node.of || []).forEach(c => wfRenderNode(c, kids));
    return div;
}

// The root group cannot be removed: a workflow with no condition would match
// everything, which the engine refuses anyway.
function wfRootGroup(node) {
    const host = document.getElementById("wf-conds");
    host.innerHTML = "";
    const g = addGroupRow(node, host);
    g.classList.add("wf-root");
    g.querySelector(".wf-g-del").remove();
    return g;
}

function wfRenderNode(node, wrap) {
    if (!node) return;
    if (node.kind === "all" || node.kind === "any") return addGroupRow(node, wrap);
    if (node.kind === "not") {
        // Shown as a "none of these" group. 4.3 read it back as the group it
        // wrapped and dropped the negation, so saving the form inverted the
        // rule. NOT(any of X) is "none of X"; anything else under the NOT is
        // kept whole as the one child of the group.
        const inner = node.of || {};
        const kids = inner.kind === "any" ? inner.of : [inner];
        return addGroupRow({ kind: "none", of: kids }, wrap);
    }
    return addCondRow(node, wrap);
}

// Walks the DOM the same way it was built. A group with no child is dropped
// rather than sent: `{kind:"all", of:[]}` matches every torrent in the
// catalogue, and that is not what an empty box looks like it means.
function wfCollectNode(groupEl) {
    const of = [];
    for (const el of groupEl.querySelector(".wf-kids").children) {
        if (el.classList.contains("wf-group")) {
            const sub = wfCollectNode(el);
            if (sub) of.push(sub);
        } else if (el.classList.contains("wf-row")) {
            const unit = el.querySelector(".wf-c-unit");
            const raw = el.querySelector(".wf-c-val").value;
            const cond = {
                kind: "cond",
                field: el.querySelector(".wf-c-field").value,
                op: el.querySelector(".wf-c-op").value,
                // The unit belongs to the value: the engine parses "500GiB".
                value: unit && raw !== "" ? `${raw}${unit.value}` : raw,
            };
            // Only when filled and positive: a condition without "for" is
            // sent exactly as before.
            const forN = parseFloat(el.querySelector(".wf-c-for-n")?.value);
            if (forN > 0) cond.for = `${forN}${el.querySelector(".wf-c-for-u").value}`;
            // The tag of a field that is about one (`tag_age`).
            const tagArg = el.querySelector(".wf-c-arg");
            if (tagArg && tagArg.value.trim()) cond.tag = tagArg.value.trim();
            of.push(cond);
        }
    }
    if (!of.length) return null;
    const kind = groupEl.querySelector(".wf-g-kind").value;
    if (kind === "none") return { kind: "not", of: { kind: "any", of } };
    return { kind, of };
}

// The operators offered follow the field's kind, so a duration never gets
// "contains" and a tag never gets ">=".
function syncCondOps(el) {
    const row = el && el.closest ? el.closest(".wf-row") : null;
    if (!row) return;
    const name = row.querySelector(".wf-c-field").value;
    const f = _wfFields.find(x => x.name === name);
    if (!f) return;
    const sel = row.querySelector(".wf-c-op");
    const want = sel.dataset.want || sel.value;
    const labelled = f.operators_labelled
        || f.operators.map(o => ({ op: o, label: o }));
    sel.innerHTML = labelled.map(o =>
        `<option value="${esc(o.op)}" ${o.op === want ? "selected" : ""}>${esc(o.label)}</option>`
    ).join("");
    delete sel.dataset.want;
    row.querySelector(".wf-c-hint").textContent = f.hint || "";

    // The value control belongs to the FIELD, so it is rebuilt when the field
    // changes: a free-text box left over from "torrent name" under a "category"
    // condition is exactly the typo trap the lists are here to close.
    // Rebuilt wholesale rather than patched: a number box left over from
    // "ratio" under a "category" condition is the typo trap the lists close,
    // and a unit select left over from "size" under "connected peers" would
    // append "GiB" to a peer count.
    const old = row.querySelector(".wf-c-val");
    const oldUnit = row.querySelector(".wf-c-unit");
    // ⚠️ The unit is PART of the value. Reading the box alone turned "36h"
    // into "36", which then took the default unit back: a 36 hour retention
    // rule silently became 36 days, with the form still looking right.
    const keep = old ? (oldUnit ? old.value + oldUnit.value : old.value) : "";
    const list = _wfChoiceList(f) || (Array.isArray(f.choices) && f.choices.length ? f.choices : null);
    const carried = list && !list.includes(keep) ? "" : keep;
    if (oldUnit) oldUnit.remove();
    if (old) old.outerHTML = _wfValueControl(f, carried);

    // A field with an argument (`tag_age`: which tag) draws it beside the
    // field; any other field takes it away.
    const oldArg = row.querySelector(".wf-c-arg");
    const keepArg = oldArg ? oldArg.value : (row.dataset.wantTag || "");
    if (oldArg) oldArg.remove();
    delete row.dataset.wantTag;
    if (f.arg) {
        const holder = document.createElement("span");
        holder.innerHTML = _wfCondArgControl(f, keepArg);
        row.querySelector(".wf-c-field").after(holder.firstElementChild);
    }
}

// The argument of a field: the tag of `tag_age`, from the tags that exist
// (a typed name that matches no tag is a rule that never matches).
function _wfCondArgControl(f, value) {
    const list = ((_wfChoices && _wfChoices.tags) || []).slice();
    if (value && !list.includes(value)) list.push(value);
    if (list.length) {
        return `<select class="wf-c-arg" title="${esc(t(f.arg.label || "tag"))}">`
            + list.map(o => `<option value="${esc(o)}" ${o === value ? "selected" : ""}>${esc(o)}</option>`).join("")
            + `</select>`;
    }
    return `<input type="text" class="wf-c-arg" placeholder="${esc(t(f.arg.label || "tag"))}" value="${esc(value || "")}" autocomplete="off">`;
}

const WF_ACTIONS = [
    { type: "pause", label: "stop the torrent" },
    { type: "resume", label: "start the torrent" },
    // The label only: the files stay where they are. "move files to a
    // folder" is the one that moves them -- this read "move to category" and
    // moved nothing, the opposite of what the word promised.
    { type: "set_category", label: "set category (files stay)" },
    { type: "set_location", label: "move files to a folder" },
    // The one that moves the data to ANOTHER engine and files it under a
    // category there: "set category" only writes the label.
    { type: "graduate", label: "move to another engine (graduate)" },
    { type: "add_trackers", label: "add trackers" },
    { type: "add_tags", label: "add tags" },
    { type: "remove_tags", label: "remove tags" },
    // Two entries for one action: a checkbox under "delete the torrent"
    // left the label saying nothing about the files, and the files staying
    // or going is the whole question. "delete_with_files" exists only here;
    // it is saved as delete with with_files set.
    { type: "delete", label: "delete the torrent (files stay)" },
    { type: "delete_with_files", label: "delete the torrent and its files" },
    { type: "webhook", label: "call a webhook" },
];

// The categories the node has, as a list: a name typed by hand is how a rule
// ends up pointing at a category that does not exist.
function _wfCategorySelect(value) {
    const list = (_wfChoices && _wfChoices.categories) || [];
    const opts = list.slice();
    if (value && !opts.includes(value)) opts.unshift(value);
    return `<select class="wf-a-arg">`
        + opts.map(o => `<option value="${esc(o)}" ${o === value ? "selected" : ""}>${esc(o)}</option>`).join("")
        + `</select>`;
}

/// The engine a graduation goes to: the one the category names, or one picked
/// here. A saved engine this node no longer runs stays in the list, so that a
/// save does not quietly send the torrents elsewhere.
function _wfEngineSelect(value) {
    const opts = ((_wfChoices && _wfChoices.engines) || []).slice();
    if (value && !opts.includes(value)) opts.unshift(value);
    return `<select class="wf-a-engine" aria-label="${esc(t("Engine"))}">`
        + `<option value="" ${value ? "" : "selected"}>${esc(t("engine of the category's mode"))}</option>`
        + opts.map(o => `<option value="${esc(o)}" ${o === value ? "selected" : ""}>${esc(o)}</option>`).join("")
        + `</select>`;
}

/// The argument control for an action. One box captioned
/// "category / tags / with_files" asked the operator to know which of three
/// things the action wanted, and to spell it.
function _wfArgControl(type, value, act) {
    if (type === "set_location") {
        const allow = !!(act && act.allow_breaking_hardlinks);
        return `<span class="wf-a-arg-wrap" style="display:flex;flex-direction:column;gap:4px;flex:1">`
            + `<input type="text" class="wf-a-arg" placeholder="/data/complete" value="${esc(value || "")}" autocomplete="off">`
            + `<label class="sr-desc"><input type="checkbox" class="wf-a-allow" ${allow ? "checked" : ""}> ${esc(t("copy hardlinked files across disks anyway (breaks the link, uses the space twice)"))}</label>`
            + `</span>`;
    }
    if (type === "add_trackers") {
        const urls = (act && act.urls) || [];
        const list = (act && act.list_url) || "";
        return `<span class="wf-a-arg-wrap" style="display:flex;flex-direction:column;gap:4px;flex:1">`
            + `<textarea class="wf-a-arg" rows="2" placeholder="${esc(t("one announce URL per line"))}" autocomplete="off">${esc(urls.join("\n"))}</textarea>`
            + `<input type="url" class="wf-a-arg2" placeholder="${esc(t("or the URL of a list, e.g. https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_best.txt"))}" value="${esc(list)}" autocomplete="off">`
            + `</span>`;
    }
    if (type === "set_category") return _wfCategorySelect(value);
    if (type === "graduate") {
        const allow = !!(act && act.allow_breaking_hardlinks);
        return `<span class="wf-a-arg-wrap" style="display:flex;flex-direction:column;gap:4px;flex:1 1 170px">`
            + _wfCategorySelect(value)
            + _wfEngineSelect((act && act.engine) || "")
            + `<label class="sr-desc"><input type="checkbox" class="wf-a-allow" ${allow ? "checked" : ""}> ${esc(t("copy hardlinked files across disks anyway (breaks the link, uses the space twice)"))}</label>`
            + `</span>`;
    }
    if (type === "add_tags" || type === "remove_tags") {
        return `<input type="text" class="wf-a-arg" placeholder="tag, tag, tag" value="${esc(value || "")}" autocomplete="off">`;
    }
    if (type === "webhook") {
        return `<input type="url" class="wf-a-arg" placeholder="https://discord.com/api/webhooks/..." value="${esc(value || "")}" autocomplete="off">`;
    }
    // pause and resume take nothing. An empty box invites a value that would
    // be ignored.
    return `<span class="sr-desc wf-a-arg" data-none="1"></span>`;
}

// Said where it applies and nowhere else: under "pause" a note about delete
// reads as a warning about pausing.
function _wfActionNote(type) {
    if (type === "delete") return t("delete must be the only action in a workflow");
    if (type === "delete_with_files") return t("Deletes the data on disk too, for good. Must be the only action in a workflow.");
    if (type === "webhook") return t("POSTs the torrent as JSON; Discord, Slack and Gotify read it as is. On a timer, it goes out when another action changes the torrent.");
    if (type === "set_location") return t("Moves the data as Set location does, category unchanged. Hardlinked files are not copied across disks unless the box is ticked: such a torrent is reported as failed.");
    if (type === "add_trackers") return t("Never applied to a private torrent. Every tracker added learns this node's IP for the torrent.");
    if (type === "set_category") return t("Changes the label only; use \"move files to a folder\" to move the data.");
    if (type === "graduate") return t("Moves the data to another engine and files the torrent in this category, as Graduate does. Without an engine picked, it goes to the engine of the other mode (race to hoard, or back); pick one, of the category's mode, to move between two engines of the same mode. A torrent whose graduation is refused (already in that engine, hardlinks, space, a folder outside the roots...) is reported as failed and takes no place: at most 20 graduations are queued per pass, and at most 200 are tried.");
    return "";
}

function syncActionRow(btn) {
    const row = btn.closest ? btn.closest(".wf-row") : null;
    if (!row) return;
    const type = row.querySelector(".wf-a-type").value;
    const old = row.querySelector(".wf-a-arg");
    const wrap = old && old.parentElement.classList.contains("wf-a-arg-wrap") ? old.parentElement : old;
    if (wrap) wrap.outerHTML = _wfArgControl(type, "");
    const note = row.querySelector(".wf-a-note");
    // Only where it applies. Shown under "pause" it reads as a warning about
    // pausing.
    if (note) note.textContent = _wfActionNote(type);
}

function addActionRow(act) {
    const wrap = document.getElementById("wf-actions");
    const div = document.createElement("div");
    div.className = "wf-row";
    // A saved delete that takes the files shows as its own entry.
    const shown = act && act.type === "delete" && act.with_files ? "delete_with_files" : act && act.type;
    const opts = WF_ACTIONS.map(a =>
        `<option value="${esc(a.type)}" ${shown === a.type ? "selected" : ""}>${esc(a.label)}</option>`
    ).join("");
    let arg = "";
    if (act) {
        if (act.to) arg = act.to;
        else if (act.tags) arg = act.tags.join(",");
        else if (act.url) arg = act.url;
    }
    const type = act ? shown : WF_ACTIONS[0].type;
    div.innerHTML = `
        <select class="wf-a-type" data-on-change="syncActionRow(this)">${opts}</select>
        ${_wfArgControl(type, arg, act)}
        <span class="sr-desc wf-a-note">${esc(_wfActionNote(type))}</span>
        <button class="btn-cancel wf-row-del" data-on-click="this.parentElement.remove()" title="${t("Remove this action")}">${t("Remove")}</button>`;
    wrap.appendChild(div);
}

// One action as the API takes it, from the type chosen, its main argument and
// the extra controls of the row (`allow`: the hardlink box; `list`: the second
// box of "add trackers"). Pure, so what a row sends can be tested.
function _wfActionPayload(type, arg, extra) {
    const allow = !!(extra && extra.allow);
    if (type === "delete") return { type, with_files: false };
    if (type === "delete_with_files") return { type: "delete", with_files: true };
    if (type === "set_category") return { type, to: arg };
    // The checkbox is the only way to keep this: 4.3 had no control and
    // every save through the editor reset it to false.
    if (type === "set_location") return { type, to: arg, allow_breaking_hardlinks: allow };
    if (type === "graduate") {
        const engine = (extra && extra.engine) || "";
        return { type, to: arg, ...(engine ? { engine } : {}), allow_breaking_hardlinks: allow };
    }
    if (type === "add_trackers") {
        return { type, urls: arg.split(/\s+/).map(s => s.trim()).filter(Boolean), list_url: (extra && extra.list) || "" };
    }
    if (type === "webhook") return { type, url: arg };
    if (type === "add_tags" || type === "remove_tags") {
        return { type, tags: arg.split(",").map(s => s.trim()).filter(Boolean) };
    }
    return { type };
}

// What the list says under a workflow that cannot run as written (it no
// longer compiles, or sets a label it may not): empty for a sound one.
function _wfProblemHtml(problem) {
    if (!problem) return "";
    return `<div class="sr-desc" style="color:#c0392b">${esc(t("Cannot run as written:"))} ${esc(problem)}</div>`;
}

function _wfCollect() {
    const root = document.querySelector("#wf-conds .wf-group");
    const then = [...document.getElementById("wf-actions").children].map(r => {
        const type = r.querySelector(".wf-a-type").value;
        const el = r.querySelector(".wf-a-arg");
        if (type === "delete") return { type, with_files: false };
        if (type === "delete_with_files") return { type: "delete", with_files: true };
        const arg = (el && el.value ? el.value : "").trim();
        return _wfActionPayload(type, arg, {
            allow: !!r.querySelector(".wf-a-allow")?.checked,
            list: (r.querySelector(".wf-a-arg2")?.value || "").trim(),
            engine: r.querySelector(".wf-a-engine")?.value || "",
        });
    });
    return {
        id: _wfEditing || "",
        name: document.getElementById("wf-name").value.trim(),
        // 4.3 sent false here, so saving an edit switched the workflow off.
        // A new workflow is saved off, to be previewed and switched on; an
        // edited one keeps its state.
        enabled: !!_wfEditingEnabled,
        trigger: document.getElementById("wf-trigger").value,
        interval_secs: parseInt(document.getElementById("wf-interval").value, 10) || 900,
        cap: parseInt(document.getElementById("wf-cap").value, 10) || 500,
        when: (root && wfCollectNode(root)) || { kind: "all", of: [] },
        then,
    };
}

// Preview runs the same evaluate() the pass runs, so what it shows is what
// would happen -- not a second implementation that could disagree.
async function previewWorkflow() {
    const out = document.getElementById("wf-result");
    // .result-msg is display:none until it carries success or error. Writing
    // only textContent left the answer in an element the stylesheet never
    // shows: the preview ran, the server replied, and the screen said nothing.
    _wfSay(out, t("Checking..."), "success");
    try {
        const d = await api("/api/workflows/preview", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(_wfCollect()),
        });
        const names = (d.sample || []).slice(0, 10).map(s => s.name).join(", ");
        // An event workflow is previewed on the downloads under way: those are
        // the torrents that will fire it, not the ones that finished long ago.
        let msg = d.trigger === "completed"
            ? t("{n} downloads under way: {m} would be acted on when they complete, {s} already as asked")
                .replace("{n}", d.downloading).replace("{m}", d.would_apply).replace("{s}", d.skipped)
            : d.trigger === "added"
            ? t("{n} torrents added in the last day: {m} would have been acted on, {s} already as asked")
                .replace("{n}", d.recent).replace("{m}", d.would_apply).replace("{s}", d.skipped)
            : `${d.matched} matched, ${d.would_apply} would change, ${d.skipped} already as asked`;
        if (d.capped) msg += " (capped)";
        // A "for at least" rule: the torrents that fit but whose time has not
        // come, and when the first of them will be acted on (`since` null: it
        // counts from this very moment).
        if (d.waiting > 0) {
            const next = (d.waiting_sample || []).map(w => w.fires_at).filter(x => x).sort((a, b) => a - b)[0];
            msg += " -- " + t("{n} waiting for their time").replace("{n}", d.waiting);
            if (next) msg += t(", the first on {d}").replace("{d}", new Date(next * 1000).toLocaleString());
        }
        if (d.freed_bytes > 0) msg += ` -- would free ${(d.freed_bytes / 1e9).toFixed(1)} GB`;
        // Nothing matched is a RESULT, not a failure -- but it is almost always
        // a rule that does not say what its author meant, so it does not get
        // the same green as a rule that found work to do.
        // No download under way is not a mistake in the rule, so it is not
        // painted as one; nothing matching among several downloads may be.
        const fine = d.matched > 0 || d.waiting > 0 || (d.trigger === "completed" && !d.downloading)
            || (d.trigger === "added" && !d.recent);
        _wfSay(out, msg + (names ? ` :: ${names}` : ""), fine ? "success" : "error");
    } catch (e) {
        _wfSay(out, e.message, "error");
    }
}

/// Write into a .result-msg AND make it visible. The class is what the
/// stylesheet keys on; setting the text alone is a silent no-op.
function _wfSay(el, text, cls) {
    if (!el) return;
    el.textContent = text;
    el.className = "result-msg " + (cls || "success");
}

async function saveWorkflow() {
    const out = document.getElementById("wf-result");
    try {

        await api("/api/workflows", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(_wfCollect()),
        });
        hideWorkflowForm();
        updateWorkflows();
    } catch (e) {
        _wfSay(out, e.message, "error");
    }
}

async function editWorkflow(id) {
    const rows = await api("/api/workflows");
    const w = rows.find(x => x.id === id);
    if (!w) return;
    newWorkflow();
    _wfEditing = id;
    _wfEditingEnabled = !!w.enabled;
    document.getElementById("wf-name").value = w.name;
    document.getElementById("wf-trigger").value = ["completed", "added"].includes(w.trigger) ? w.trigger : "schedule";
    _wfSyncTrigger();
    document.getElementById("wf-interval").value = w.interval_secs;
    document.getElementById("wf-cap").value = w.cap || 500;
    // A workflow saved by the old flat form is `{kind, of:[cond...]}`, which
    // is already a valid root group, so it loads with no migration.
    const when = w.when || {};
    wfRootGroup(when.kind === "any" || when.kind === "all" ? when : { kind: "all", of: when.kind ? [when] : [] });
    document.getElementById("wf-actions").innerHTML = "";
    (w.then || []).forEach(a => addActionRow(a));
}

async function toggleWorkflow(id, enabled) {
    const rows = await api("/api/workflows");
    const w = rows.find(x => x.id === id);
    if (!w) return;
    w.enabled = enabled;
    try {
        await api("/api/workflows", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(w),
        });
    } catch (e) {
        alert(e.message);
    }
    // Refused or not: the box shows what is stored.
    updateWorkflows();
}

async function runWorkflow(id, dry) {
    try {
        const d = await api(`/api/workflows/${encodeURIComponent(id)}/run${dry ? "?dry=1" : ""}`,
                            { method: "POST" });
        alert(JSON.stringify(d));
        updateWorkflows();
    } catch (e) {
        alert(e.message);
    }
}

async function deleteWorkflow(id) {
    if (!confirm("Delete this workflow?")) return;
    await api(`/api/workflows/${encodeURIComponent(id)}`, { method: "DELETE" });
    updateWorkflows();
}

// ─── RSS ────────────────────────────────────────────────

// The last GET /api/rss: feeds, folders, rules. The rule editor's feed list
// and the toggles read it rather than asking again.
let _rssState = null;
let _rssOpenFeed = null;
let _rssArticles = [];
let _rssEditingFeed = null;
let _rssEditingRule = null;

function _rssSay(el, msg, kind) {
    el.textContent = msg;
    el.className = "result-msg " + kind;
}

// An article's link comes from the feed. It is made a link only when it is an
// absolute http(s) address; anything else (javascript:, data:, a relative
// path, garbage) is shown as plain text. Returns the normalised address or "".
function _rssSafeLink(raw) {
    try {
        const u = new URL(String(raw == null ? "" : raw).trim());
        return u.protocol === "http:" || u.protocol === "https:" ? u.href : "";
    } catch (e) {
        return "";
    }
}

function _rssWhen(ts) {
    return ts ? new Date(ts * 1000).toLocaleString() : t("never");
}

async function _rssFillCategories(sel, current) {
    let cats = [];
    try { cats = (await api("/api/categories")) || []; } catch (e) { console.error("load categories", e); }
    sel.innerHTML = `<option value="">${esc(t("- none -"))}</option>` +
        cats.map(c => `<option value="${esc(c.name)}"${c.name === current ? " selected" : ""}>${esc(c.name)} (${esc(c.mode)})</option>`).join("");
}

async function updateRss() {
    const body = document.getElementById("rss-feeds");
    let d;
    try {
        d = await api("/api/rss");
    } catch (e) {
        body.innerHTML = `<tr><td colspan="6">${esc(e.message)}</td></tr>`;
        return;
    }
    _rssState = d;
    document.getElementById("rss-disabled").style.display = d.enabled ? "none" : "";
    _rssRenderFeeds(d.feeds || []);
    _rssRenderRules(d.rules || []);
    if (_rssOpenFeed !== null) rssOpenArticles(_rssOpenFeed);
}

function _rssFeedState(f) {
    if (f.loading) return `<span class="sr-desc">${esc(t("refreshing..."))}</span>`;
    if (f.blocked) return `<span style="color:var(--accent-red)" title="${esc(f.blocked)}">${esc(t("blocked by the kill switch"))}</span>`;
    if (f.last_error) return `<span style="color:var(--accent-red)" title="${esc(f.last_error)}">${esc(f.last_error)}</span>`;
    if (!f.last_refresh) return `<span class="sr-desc">${esc(t("not fetched yet"))}</span>`;
    return `<span style="color:var(--accent-green)">OK</span><div class="sr-desc">${esc(t("via {via}", { via: f.via }))}</div>`;
}

function _rssRenderFeeds(feeds) {
    const body = document.getElementById("rss-feeds");
    if (!feeds.length) {
        body.innerHTML = `<tr><td colspan="6" class="sr-desc">${esc(t("No feed yet."))}</td></tr>`;
        return;
    }
    body.innerHTML = feeds.map(f => `<tr>
        <td><strong>${esc(f.path)}</strong>
            <div class="sr-desc">${esc(f.url_masked)}${f.title ? " · " + esc(f.title) : ""}</div></td>
        <td>${_rssFeedState(f)}</td>
        <td>${esc(_rssWhen(f.last_refresh))}</td>
        <td>${esc(t("{u} unread of {n}", { u: f.unread, n: f.articles }))}</td>
        <td>${esc(t("{m} min", { m: Math.round(f.refresh_secs / 60) }))}</td>
        <td>
            <button class="btn-small" data-id="${Number(f.id)}" data-on-click="rssOpenArticles(Number(this.dataset.id))">${esc(t("Articles"))}</button>
            <button class="btn-small" data-id="${Number(f.id)}" data-on-click="rssRefresh(Number(this.dataset.id), this)">${esc(t("Refresh"))}</button>
            <button class="btn-small" data-id="${Number(f.id)}" data-on-click="rssEditFeed(Number(this.dataset.id))">${esc(t("Edit"))}</button>
            <button class="btn-small" data-id="${Number(f.id)}" data-on-click="rssDeleteFeed(Number(this.dataset.id))">${esc(t("Delete"))}</button>
        </td>
    </tr>`).join("");
}

function rssShowFeedForm(help) {
    const hd = document.querySelector("#rss-feed-form .rss-help");
    if (hd) hd.open = help === true;
    _rssEditingFeed = null;
    document.getElementById("rss-feed-url").value = "";
    document.getElementById("rss-feed-name").value = "";
    document.getElementById("rss-feed-every").value = String(Math.round(((_rssState && _rssState.default_refresh_secs) || 1800) / 60));
    document.getElementById("rss-feed-result").className = "result-msg";
    document.getElementById("rss-feed-form").style.display = "block";
}

function rssEditFeed(id) {
    const f = ((_rssState && _rssState.feeds) || []).find(x => x.id === id);
    if (!f) return;
    rssShowFeedForm();
    _rssEditingFeed = id;
    document.getElementById("rss-feed-url").value = f.url;
    document.getElementById("rss-feed-name").value = f.path;
    document.getElementById("rss-feed-every").value = String(Math.round(f.refresh_secs / 60));
}

document.addEventListener("click", function (ev) {
    const b = ev.target.closest && ev.target.closest("[data-rss-tpl]");
    if (!b) return;
    const url = document.getElementById("rss-feed-url");
    url.value = b.dataset.rssTpl;
    url.focus();
});

function rssHideFeedForm() {
    document.getElementById("rss-feed-form").style.display = "none";
    _rssEditingFeed = null;
}

async function rssSaveFeed() {
    const out = document.getElementById("rss-feed-result");
    const body = {
        url: document.getElementById("rss-feed-url").value.trim(),
        path: document.getElementById("rss-feed-name").value.trim(),
        refresh_secs: Math.max(5, parseInt(document.getElementById("rss-feed-every").value, 10) || 30) * 60,
    };
    try {
        const editing = _rssEditingFeed !== null;
        await api(editing ? `/api/rss/feeds/${encodeURIComponent(_rssEditingFeed)}` : "/api/rss/feeds", {
            method: editing ? "PATCH" : "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(body),
        });
        rssHideFeedForm();
        updateRss();
    } catch (e) {
        _rssSay(out, e.message, "error");
    }
}

async function rssRefresh(id, btn) {
    if (btn) btn.disabled = true;
    try { await api(`/api/rss/feeds/${encodeURIComponent(id)}/refresh`, { method: "POST" }); }
    catch (e) { alert(e.message); }
    updateRss();
}

async function rssRefreshAll() {
    try { await api("/api/rss/refresh", { method: "POST" }); } catch (e) { alert(e.message); return; }
    // The fetches run in the background: look again once they had time.
    setTimeout(updateRss, 3000);
    updateRss();
}

async function rssDeleteFeed(id) {
    const f = ((_rssState && _rssState.feeds) || []).find(x => x.id === id);
    if (!confirm(t("Delete the feed {name} and its articles?", { name: f ? f.path : id }))) return;
    try { await api(`/api/rss/feeds/${encodeURIComponent(id)}`, { method: "DELETE" }); } catch (e) { alert(e.message); }
    if (_rssOpenFeed === id) rssCloseArticles();
    updateRss();
}

async function rssOpenArticles(id) {
    const f = ((_rssState && _rssState.feeds) || []).find(x => x.id === id);
    if (!f) { rssCloseArticles(); return; }
    const sel = document.getElementById("rss-dl-category");
    if (_rssOpenFeed !== id || !sel.options.length) await _rssFillCategories(sel, sel.value);
    _rssOpenFeed = id;
    document.getElementById("rss-articles-box").style.display = "block";
    document.getElementById("rss-articles-title").textContent = t("Articles of {name}", { name: f.path });
    const body = document.getElementById("rss-articles");
    try {
        _rssArticles = await api(`/api/rss/feeds/${encodeURIComponent(id)}/articles`);
    } catch (e) {
        body.innerHTML = `<tr><td colspan="5">${esc(e.message)}</td></tr>`;
        return;
    }
    if (!_rssArticles.length) {
        body.innerHTML = `<tr><td colspan="5" class="sr-desc">${esc(t("No article."))}</td></tr>`;
        return;
    }
    body.innerHTML = _rssArticles.map((a, i) => {
        const link = _rssSafeLink(a.link);
        const title = link
            ? `<a href="${esc(link)}" target="_blank" rel="noopener noreferrer">${esc(a.title)}</a>`
            : esc(a.title);
        const state = a.taken
            ? esc(t("taken by {rule}: {outcome}", { rule: a.taken.rule, outcome: a.taken.outcome }))
            : a.read ? esc(t("read")) : `<strong>${esc(t("new"))}</strong>`;
        return `<tr>
            <td>${esc(_rssWhen(a.date))}</td>
            <td>${title}</td>
            <td>${a.size > 0 ? esc(formatBytes(a.size)) : ""}</td>
            <td>${state}</td>
            <td><button class="btn-small" ${a.torrent_url ? "" : "disabled"} data-i="${Number(i)}" data-on-click="rssDownload(Number(this.dataset.i), this)">${esc(t("Download"))}</button></td>
        </tr>`;
    }).join("");
}

function rssCloseArticles() {
    _rssOpenFeed = null;
    _rssArticles = [];
    document.getElementById("rss-articles-box").style.display = "none";
}

// By hand: the same add as a rule's, with the category picked above.
async function rssDownload(i, btn) {
    const a = _rssArticles[i];
    if (!a || _rssOpenFeed === null) return;
    const out = document.getElementById("rss-articles-result");
    const category = document.getElementById("rss-dl-category").value;
    if (btn) btn.disabled = true;
    try {
        const d = await api(`/api/rss/feeds/${encodeURIComponent(_rssOpenFeed)}/download`, {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ guid: a.guid, category: category }),
        });
        _rssSay(out, d.already ? t("Already in this client: {title}", { title: a.title }) : t("Added: {title}", { title: a.title }), "success");
    } catch (e) {
        _rssSay(out, e.message, "error");
    }
    rssOpenArticles(_rssOpenFeed);
}

async function rssMarkAllRead() {
    if (_rssOpenFeed === null) return;
    try {
        await api(`/api/rss/feeds/${encodeURIComponent(_rssOpenFeed)}/read`, {
            method: "POST", headers: { "Content-Type": "application/json" }, body: "{}",
        });
    } catch (e) { alert(e.message); }
    updateRss();
}

function _rssRenderRules(rules) {
    const body = document.getElementById("rss-rules");
    if (!rules.length) {
        body.innerHTML = `<tr><td colspan="7" class="sr-desc">${esc(t("No rule yet."))}</td></tr>`;
        return;
    }
    const feeds = (_rssState && _rssState.feeds) || [];
    const feedName = url => { const f = feeds.find(x => x.url === url); return f ? f.path : t("(removed feed)"); };
    body.innerHTML = rules.map((r, i) => `<tr>
        <td><input type="checkbox" ${r.enabled ? "checked" : ""} data-i="${Number(i)}" data-on-change="rssToggleRule(Number(this.dataset.i), this.checked)"></td>
        <td><strong>${esc(r.name)}</strong></td>
        <td>${esc(r.mustContain || "")}${r.mustNotContain ? `<div class="sr-desc">${esc(t("not: {x}", { x: r.mustNotContain }))}</div>` : ""}${_rssRuleSummary(r) ? `<div class="sr-desc">${esc(_rssRuleSummary(r))}</div>` : ""}</td>
        <td>${esc(r.assignedCategory || t("- none -"))}</td>
        <td>${esc((r.affectedFeeds || []).map(feedName).join(", "))}</td>
        <td>${esc(r.lastMatch ? new Date(r.lastMatch).toLocaleString() : t("never"))}</td>
        <td>
            <button class="btn-small" data-i="${Number(i)}" data-on-click="rssEditRule(Number(this.dataset.i))">${esc(t("Edit"))}</button>
            <button class="btn-small" data-i="${Number(i)}" data-on-click="rssDeleteRule(Number(this.dataset.i))">${esc(t("Delete"))}</button>
        </td>
    </tr>`).join("");
}

// The conditions editor: a tree of groups (all of / any of) and rows
// (field, operator, value). Built with the DOM API and read back from it, so
// a value never goes through innerHTML.
const _RSS_FIELDS = [
    ["title", "Title", "text"], ["category", "Category", "text"], ["author", "Author", "text"],
    ["description", "Description", "text"], ["link", "Link", "text"],
    ["size", "Size", "size"], ["age", "Age", "age"],
];
const _RSS_TEXT_OPS = [
    ["contains", "contains"], ["not_contains", "does not contain"], ["is", "is"], ["is_not", "is not"],
    ["regex", "matches regex"], ["not_regex", "does not match regex"],
];
const _RSS_NUM_OPS = [["gt", "greater than"], ["lt", "less than"], ["between", "between"]];
const _RSS_SIZE_UNITS = { b: 1, kb: 1024, kib: 1024, mb: 1048576, mib: 1048576, gb: 1073741824, gib: 1073741824, tb: 1099511627776, tib: 1099511627776 };

function _rssEl(tag, cls, text) {
    const el = document.createElement(tag);
    if (cls) el.className = cls;
    if (text != null) el.textContent = text;
    return el;
}

function _rssSelect(cls, options, value) {
    const sel = _rssEl("select", cls);
    options.forEach(([v, label]) => {
        const o = _rssEl("option", "", t(label));
        o.value = v;
        sel.appendChild(o);
    });
    if (value != null) sel.value = value;
    return sel;
}

// "1.5 GiB" / "700 MB" / 2048 (bytes) -> [number, "MB"|"GB"|...]; "12h" / "2d" for ages.
function _rssSplitNum(kind, raw) {
    const s = String(raw == null ? "" : raw).trim();
    if (kind === "age") {
        const m = /^([\d.,]+)\s*([hd]?)$/i.exec(s);
        return m ? [m[1], m[2].toLowerCase() === "d" ? "d" : "h"] : [s, "h"];
    }
    const m = /^([\d.,]+)\s*([a-z]*)$/i.exec(s);
    if (!m) return [s, "MB"];
    const mult = _RSS_SIZE_UNITS[m[2].toLowerCase() || "b"];
    if (!mult) return [s, "MB"];
    const bytes = parseFloat(m[1].replace(",", ".")) * mult;
    if (m[2] && mult >= 1048576) return [m[1], m[2].toUpperCase().replace("IB", "B")];
    // Plain bytes or KB: the nearest unit of the two the form offers.
    const gb = bytes >= 1073741824 && bytes % 1073741824 === 0;
    return [String(Math.round(bytes / (gb ? 1073741824 : 1048576) * 100) / 100), gb ? "GB" : "MB"];
}

function _rssValueSlot(kind, cls, raw) {
    if (kind === "text") {
        const inp = _rssEl("input", "rss-cr-v " + cls);
        inp.type = "text";
        inp.autocomplete = "off";
        inp.placeholder = t("value");
        inp.value = raw || "";
        return inp;
    }
    const [n, u] = _rssSplitNum(kind, raw);
    const wrap = _rssEl("span", "rss-size-input " + cls);
    const inp = _rssEl("input", "rss-cr-n");
    inp.type = "number";
    inp.min = "0";
    inp.step = "any";
    inp.value = n;
    wrap.appendChild(inp);
    const units = kind === "age" ? [["h", "hours"], ["d", "days"]] : [["MB", "MB"], ["GB", "GB"], ["TB", "TB"]];
    const sel = _rssSelect("rss-cr-u", units, u);
    if (kind !== "age") Array.from(sel.options).forEach(o => { o.textContent = o.value; });
    wrap.appendChild(sel);
    return wrap;
}

function _rssSlotValue(kind, slot) {
    if (kind === "text") return slot.value;
    const n = slot.querySelector(".rss-cr-n").value.trim();
    if (n === "") return "";
    const u = slot.querySelector(".rss-cr-u").value;
    return kind === "age" ? n + u : n + " " + u;
}

function _rssCondRow(r) {
    r = r || {};
    const row = _rssEl("div", "rss-cond-row");
    const field = _rssSelect("rss-cr-field", _RSS_FIELDS.map(f => [f[0], f[1]]), r.field || "title");
    const op = _rssEl("select", "rss-cr-op");
    const vals = _rssEl("span", "rss-cr-vals");
    const kindOf = () => (_RSS_FIELDS.find(f => f[0] === field.value) || _RSS_FIELDS[0])[2];
    const fill = (opValue, v1, v2) => {
        const kind = kindOf();
        const ops = kind === "text" ? _RSS_TEXT_OPS : _RSS_NUM_OPS;
        op.innerHTML = "";
        ops.forEach(([v, label]) => {
            const o = _rssEl("option", "", t(label));
            o.value = v;
            op.appendChild(o);
        });
        op.value = ops.some(o => o[0] === opValue) ? opValue : ops[0][0];
        vals.innerHTML = "";
        vals.appendChild(_rssValueSlot(kind, "rss-cr-1", v1));
        if (op.value === "between") {
            vals.appendChild(_rssEl("span", "sr-desc", t("and")));
            vals.appendChild(_rssValueSlot(kind, "rss-cr-2", v2));
        }
    };
    fill(r.op, r.value, r.value2);
    field.addEventListener("change", () => fill("", "", ""));
    op.addEventListener("change", () => {
        const kind = kindOf();
        const first = vals.querySelector(".rss-cr-1");
        fill(op.value, first ? _rssSlotValue(kind, first) : "", "");
    });
    const rm = _rssEl("button", "btn-small", "×");
    rm.type = "button";
    rm.title = t("Remove");
    rm.addEventListener("click", () => row.remove());
    row.append(field, op, vals, rm);
    return row;
}

function _rssCondGroup(g, root) {
    g = g || {};
    const box = _rssEl("div", "rss-cond-group");
    const head = _rssEl("div", "rss-cg-head");
    const match = _rssSelect("rss-cg-match", [["all", "All of these"], ["any", "Any of these"]],
        g.match === "any" || g.match === "or" ? "any" : "all");
    const rows = _rssEl("div", "rss-cg-rows");
    const addRow = _rssEl("button", "btn-small", t("+ condition"));
    addRow.type = "button";
    addRow.addEventListener("click", () => rows.appendChild(_rssCondRow()));
    const addGroup = _rssEl("button", "btn-small", t("+ group"));
    addGroup.type = "button";
    addGroup.addEventListener("click", () => rows.appendChild(_rssCondGroup({}, false)));
    head.append(match, addRow, addGroup);
    if (!root) {
        const rm = _rssEl("button", "btn-small", "×");
        rm.type = "button";
        rm.title = t("Remove");
        rm.addEventListener("click", () => box.remove());
        head.appendChild(rm);
    }
    (g.rows || []).forEach(x => rows.appendChild(Array.isArray(x.rows) ? _rssCondGroup(x, false) : _rssCondRow(x)));
    box.append(head, rows);
    return box;
}

function _rssCondCollect(box) {
    const rows = [];
    Array.from(box.querySelector(":scope > .rss-cg-rows").children).forEach(el => {
        if (el.classList.contains("rss-cond-group")) {
            const g = _rssCondCollect(el);
            if (g.rows.length) rows.push(g);
            return;
        }
        const field = el.querySelector(".rss-cr-field").value;
        const kind = (_RSS_FIELDS.find(f => f[0] === field) || _RSS_FIELDS[0])[2];
        const op = el.querySelector(".rss-cr-op").value;
        const s1 = el.querySelector(".rss-cr-1");
        const s2 = el.querySelector(".rss-cr-2");
        const value = s1 ? _rssSlotValue(kind, s1) : "";
        const value2 = s2 ? _rssSlotValue(kind, s2) : "";
        // An empty row says nothing; the server would refuse it, and nobody
        // means "contains nothing".
        if (value === "" || (op === "between" && value2 === "")) return;
        const out = { field: field, op: op, value: value };
        if (op === "between") out.value2 = value2;
        rows.push(out);
    });
    return { match: box.querySelector(":scope > .rss-cg-head .rss-cg-match").value, rows: rows };
}

function _rssConditions() {
    const root = document.querySelector("#rss-rule-conds > .rss-cond-group");
    const g = root ? _rssCondCollect(root) : null;
    return g && g.rows.length ? g : null;
}

// "3 conditions" for the rules table.
function _rssRuleSummary(r) {
    const count = g => (g.rows || []).reduce((n, x) => n + (Array.isArray(x.rows) ? count(x) : 1), 0);
    const n = r.conditions ? count(r.conditions) : 0;
    return !n ? "" : n === 1 ? t("1 condition") : t("{n} conditions", { n: n });
}

async function _rssShowRuleForm(r) {
    _rssEditingRule = r ? r.name : null;
    const v = (id, x) => { document.getElementById(id).value = x; };
    const c = (id, x) => { document.getElementById(id).checked = !!x; };
    v("rss-rule-name", r ? r.name : "");
    v("rss-rule-must", r ? r.mustContain || "" : "");
    v("rss-rule-mustnot", r ? r.mustNotContain || "" : "");
    v("rss-rule-episodes", r ? r.episodeFilter || "" : "");
    v("rss-rule-ignore", String(r ? r.ignoreDays || 0 : 0));
    v("rss-rule-savepath", r ? r.savePath || "" : "");
    c("rss-rule-enabled", r ? r.enabled : true);
    c("rss-rule-regex", r && r.useRegex);
    c("rss-rule-smart", r && r.smartFilter);
    c("rss-rule-paused", r && r.addPaused);
    const conds = document.getElementById("rss-rule-conds");
    conds.innerHTML = "";
    conds.appendChild(_rssCondGroup(r && r.conditions, true));
    await _rssFillCategories(document.getElementById("rss-rule-category"), r ? r.assignedCategory || "" : "");
    const chosen = new Set(r ? r.affectedFeeds || [] : []);
    const feeds = (_rssState && _rssState.feeds) || [];
    document.getElementById("rss-rule-feeds").innerHTML = feeds.length
        ? feeds.map(f => `<label style="display:block"><input type="checkbox" class="rss-rule-feed" value="${esc(f.url)}"
                ${chosen.has(f.url) ? "checked" : ""}> ${esc(f.path)}</label>`).join("")
        : `<span class="sr-desc">${esc(t("Add a feed first."))}</span>`;
    document.getElementById("rss-rule-result").className = "result-msg";
    document.getElementById("rss-rule-preview").innerHTML = "";
    document.getElementById("rss-rule-form").style.display = "block";
}

function rssNewRule() { _rssShowRuleForm(null); }

function rssEditRule(i) {
    const r = ((_rssState && _rssState.rules) || [])[i];
    if (r) _rssShowRuleForm(r);
}

function rssHideRuleForm() {
    document.getElementById("rss-rule-form").style.display = "none";
    _rssEditingRule = null;
}

// qBittorrent's rule document, plus conditions. lastMatch and previouslyMatchedEpisodes are
// left out on purpose: the server keeps the stored ones.
function _rssCollectRule() {
    const old = ((_rssState && _rssState.rules) || []).find(r => r.name === _rssEditingRule);
    return {
        enabled: document.getElementById("rss-rule-enabled").checked,
        priority: old ? old.priority || 0 : 0,
        useRegex: document.getElementById("rss-rule-regex").checked,
        mustContain: document.getElementById("rss-rule-must").value,
        mustNotContain: document.getElementById("rss-rule-mustnot").value,
        episodeFilter: document.getElementById("rss-rule-episodes").value.trim(),
        ignoreDays: Math.max(0, parseInt(document.getElementById("rss-rule-ignore").value, 10) || 0),
        smartFilter: document.getElementById("rss-rule-smart").checked,
        affectedFeeds: Array.from(document.querySelectorAll(".rss-rule-feed:checked")).map(x => x.value),
        assignedCategory: document.getElementById("rss-rule-category").value,
        savePath: document.getElementById("rss-rule-savepath").value.trim(),
        addPaused: document.getElementById("rss-rule-paused").checked,
        // Hydranos's own key, always sent (null clears it): a qBittorrent
        // client ignores it, and a save from one keeps the stored tree.
        conditions: _rssConditions(),
    };
}

// The articles the draft would take, from what the feeds already hold.
// Nothing is added.
async function rssPreviewRule() {
    const out = document.getElementById("rss-rule-result");
    const box = document.getElementById("rss-rule-preview");
    try {
        const d = await api("/api/rss/preview", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(_rssCollectRule()),
        });
        _rssSay(out, t("{n} matching articles, {m} of them would be added (unread, not taken yet)", { n: d.count, m: d.would_add }), "success");
        box.innerHTML = (d.feeds || []).filter(f => f.articles.length).map(f => `
            <h4 style="margin:12px 0 4px">${esc(f.path)}</h4>
            <ul style="margin:0; padding-left:18px">${f.articles.slice(0, 50).map(a =>
                `<li>${esc(a.title)}${a.size_unknown ? ` <span class="sr-desc">(${esc(t("size unknown"))})</span>` : ""}${a.taken ? ` <span class="sr-desc">(${esc(t("taken by {rule}", { rule: a.taken.rule }))})</span>` : a.read ? ` <span class="sr-desc">(${esc(t("read"))})</span>` : ""}</li>`).join("")}
            </ul>`).join("");
    } catch (e) {
        box.innerHTML = "";
        _rssSay(out, e.message, "error");
    }
}

async function rssSaveRule() {
    const out = document.getElementById("rss-rule-result");
    const name = document.getElementById("rss-rule-name").value.trim();
    if (!name) { _rssSay(out, t("A rule needs a name."), "error"); return; }
    try {
        const doc = _rssCollectRule();
        if (_rssEditingRule && _rssEditingRule !== name) {
            await api(`/api/rss/rules/${encodeURIComponent(_rssEditingRule)}/rename`, {
                method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ name: name }),
            });
        }
        await api(`/api/rss/rules/${encodeURIComponent(name)}`, {
            method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify(doc),
        });
        rssHideRuleForm();
        updateRss();
    } catch (e) {
        _rssSay(out, e.message, "error");
    }
}

async function rssToggleRule(i, on) {
    const r = ((_rssState && _rssState.rules) || [])[i];
    if (!r) return;
    const doc = Object.assign({}, r, { enabled: on });
    delete doc.name;
    try {
        await api(`/api/rss/rules/${encodeURIComponent(r.name)}`, {
            method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify(doc),
        });
    } catch (e) { alert(e.message); }
    updateRss();
}

async function rssDeleteRule(i) {
    const r = ((_rssState && _rssState.rules) || [])[i];
    if (!r || !confirm(t("Delete the rule {name}?", { name: r.name }))) return;
    try { await api(`/api/rss/rules/${encodeURIComponent(r.name)}`, { method: "DELETE" }); } catch (e) { alert(e.message); }
    updateRss();
}
