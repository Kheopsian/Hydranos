"use strict";
const fs = require("fs"), path = require("path"), vm = require("vm"), assert = require("assert");
const src = fs.readFileSync(path.join(__dirname, "../static/app.js"), "utf8");
const start = src.indexOf("function _netRouteLabel(");
const end = src.indexOf("function _renderNetPanelRows(", start);
let masked = false;
const ctx = { t: x => x, _netRowName: e => e.engine, _netStateWord: x => x,
    NET_STATE_COLOR: {ok: "green", bad:"red", off:"gray"},
    esc: s => String(s).replace(/[&<>"']/g, c => ({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;","'":"&#39;"}[c])),
    incoExitIP: ip => masked ? "hidden" : ip };
vm.createContext(ctx); vm.runInContext(src.slice(start, end), ctx);
const engines = [
    {engine:"vpn", route_kind:"wireguard", state:"ok", exit_ip:"203.0.113.1", exit_ip_v6:"2001:db8::1"},
    {engine:"proxy", route_kind:"proxy", state:"ok", exit_ip:"198.51.100.2"},
    {engine:"direct", route_kind:"direct", state:"ok", exit_ip:"198.51.100.2"},
    {engine:"i2p", network:"i2p", state:"ok", exit_ip:"must-not-show"},
    {engine:"down", route_kind:"wireguard", state:"bad"},
    {engine:'<img src=x onerror=alert(1)>', bind_interface:'<unsafe>'}
];
let html = ctx._netPanelRowsMarkup(engines);
for (const text of ["VPN · WireGuard", "Proxy", "Direct route", "I2P session active", "No public IP (I2P)", "Exit address unknown", "2001:db8::1"]) assert.ok(html.includes(text), text);
assert.equal(html.split("198.51.100.2").length-1, 2, "shared IP stays attributed to both engines");
assert.ok(!html.includes("must-not-show")); assert.ok(!html.includes("<img")); assert.ok(html.includes("&lt;unsafe&gt;"));
assert.equal(ctx._netRouteLabel({bind_interface:"wg-guessed"}), "Interface");
assert.equal(ctx._netRouteLabel({}), "Path unknown");
assert.equal(ctx._netRouteLabel({route_kind:"announce_proxy"}), "Proxy · HTTP/announces");
assert.equal(ctx._netRouteLabel({route_kind:"gluetun"}), "VPN · Gluetun");
masked = true; html = ctx._netPanelRowsMarkup(engines);
assert.ok(!html.includes("203.0.113.1") && !html.includes("2001:db8::1") && !html.includes("198.51.100.2"), "incognito masks both families");
assert.ok(ctx._netPanelRowsMarkup([]).includes("No engine measured yet"));
console.log("exit_ip_routes: ok");

(async () => {
    const header = {textContent:"old", title:"old"}, polygon = {};
    let data, rendered;
    Object.assign(ctx, {
        document: {getElementById: id => id === "net-poly" ? polygon : id === "header-exit-ip" ? header : null},
        api: async () => data, _netEngines: [], _netPolyMarkup: () => "dots",
        tp: (n, one, many) => (n === 1 ? one : many).replace("{n}", n),
        _renderHeaderIP: (v4, v6) => { rendered = [v4, v6]; }
    });
    const begin = src.indexOf("async function updateNetPoly(");
    vm.runInContext(src.slice(begin, src.indexOf("\n}\n", begin) + 3), ctx);
    masked = false;
    data = {engines: engines.slice(0, 3), exits:["203.0.113.1", "198.51.100.2"]};
    await ctx.updateNetPoly();
    assert.equal(header.textContent, "2 exits");
    assert.ok(header.title.includes("vpn · VPN · WireGuard: 203.0.113.1 / 2001:db8::1"));
    masked = true; await ctx.updateNetPoly();
    assert.ok(!header.title.includes("203.0.113.1") && !header.title.includes("2001:db8::1"));
    data = {engines:[{engine:"ipv6", local:true, route_kind:"direct", exit_ip_v6:"2001:db8::9"}], exits:[]};
    await ctx.updateNetPoly();
    assert.deepEqual(rendered, ["", "2001:db8::9"], "IPv6-only exit renders as IPv6");
    data = {engines:[{engine:"I2P1", network:"i2p"}], exits:[]}; await ctx.updateNetPoly();
    assert.equal(header.textContent, "I2P");
    assert.ok(header.title.includes("No public IP (I2P)"));
    data = {engines:[], exits:[]}; await ctx.updateNetPoly();
    assert.equal(header.textContent, "Exit address unknown", "removing engines clears previous exit");
    assert.equal(header.title, "");
    console.log("exit_ip_routes header: ok");
})().catch(err => { console.error(err); process.exitCode = 1; });
