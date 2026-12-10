"use strict";
// The Hoard strip shows the engine the tabs pick, and the sum of every hoard
// engine on "All". Counters add; Ratio, Announced and Avg Share are rebuilt
// from their numerators and denominators, never added or averaged as percentages.
const fs = require("fs"), path = require("path"), assert = require("assert");
const src = fs.readFileSync(path.join(__dirname, "../static/app.js"), "utf8");
const grab = n => { const m = new RegExp("^function " + n + "\\(", "m").exec(src); assert.ok(m, n + " is defined"); return src.slice(m.index, src.indexOf("\n}\n", m.index) + 2); };
const make = () => new Function(`
  let _hoardEngine = "", _hoardEngineList = [];
  const painted = [];
  const _paintEngineStrip = (p, d) => painted.push(d);
  ${grab("_hoardStripFigures")}
  ${grab("_paintHoardStrip")}
  return { set: (sel, list) => { _hoardEngine = sel; _hoardEngineList = list; }, paint: _paintHoardStrip, painted, figures: _hoardStripFigures };`)();
const eng = (id, o) => ({ id, role: "hoard", torrents: o.n,
  stats: { uploading: o.up, upload_rate: o.rate, with_peers: o.wp, states: { downloading: o.dl } },
  figures: { announced: o.ann, swarm_leechers: o.sw, unseeded_peers: o.peers, grabbed: o.gr,
    ratio_uploaded: o.ru, ratio_base: o.rb, share_sum: o.ss, share_count: o.sc } });
const A = eng("hoard", { n: 1000, up: 10, rate: 500, wp: 40, dl: 3, ann: 900, sw: 200, peers: 30, gr: 5, ru: 3000, rb: 1000, ss: 2.0, sc: 4 });
const B = eng("vpn", { n: 10, up: 1, rate: 50, wp: 2, dl: 0, ann: 1, sw: 20, peers: 3, gr: 1, ru: 100, rb: 1000, ss: 0.5, sc: 1 });
const race = { id: "race", role: "race", torrents: 99, stats: {}, figures: {} };
const m = make();

// One engine picked: that engine alone, the other engine and race left out.
let d = m.figures([race, A, B], "vpn");
assert.strictEqual(d.total, 10);
assert.strictEqual(d.uploading, 1);
assert.strictEqual(d.downloading, 0);
assert.strictEqual(d.upload_rate, 50);
assert.strictEqual(d.ratio, 0.1);
assert.strictEqual(d.announced, 1);
assert.strictEqual(d.avg_share, 0.5);
assert.strictEqual(d.grabbed, 1);

// All: counters are sums, the others come from the parts.
d = m.figures([race, A, B], "");
assert.strictEqual(d.total, 1010);
assert.strictEqual(d.uploading, 11);
assert.strictEqual(d.downloading, 3);
assert.strictEqual(d.upload_rate, 550);
assert.strictEqual(d.peers, 33);
assert.strictEqual(d.swarm, 220);
assert.strictEqual(d.with_peers, 42);
assert.strictEqual(d.announced, 901, "announced is a count over the sum of torrents, not a mean of percentages");
assert.strictEqual(d.ratio, 3100 / 2000, "the ratio of the sums, not the mean of 3.0 and 0.1");
assert.strictEqual(d.avg_share, 2.5 / 5, "the mean over every torrent, not the mean of the engines' means");
assert.strictEqual(d.grabbed, 6);

// A single hoard engine on "All" is that engine exactly.
assert.deepStrictEqual(m.figures([race, A], ""), m.figures([race, A], "hoard"));

// An empty engine beside a full one changes nothing on "All".
const empty = eng("spare", { n: 0, up: 0, rate: 0, wp: 0, dl: 0, ann: 0, sw: 0, peers: 0, gr: 0, ru: 0, rb: 0, ss: 0, sc: 0 });
assert.deepStrictEqual(m.figures([A, empty], ""), m.figures([A], ""));
assert.strictEqual(m.figures([A, empty], "spare").ratio, null, "nothing to divide by: a dash");

// A figure an engine does not give is a dash for the whole cell, not a partial sum.
const noParts = { ...B, figures: { ...B.figures, ratio_uploaded: null, ratio_base: null, share_count: 0, share_sum: 0 } };
d = m.figures([A, noParts], "");
assert.strictEqual(d.ratio, null);
assert.strictEqual(d.avg_share, 2.0 / 4, "an engine with no qualifying torrent adds nothing");
d = m.figures([A, { ...B, figures: undefined }], "");
assert.strictEqual(d.announced, null);
assert.strictEqual(d.peers, null);
assert.strictEqual(m.figures([race], ""), null, "no hoard engine: nothing to paint");

// The strip follows the pick at once, and a late list repaints for the pick
// in force, not for the one it was asked under.
m.set("hoard", [A, B]); m.paint();
assert.strictEqual(m.painted.at(-1).total, 1000);
m.set("vpn", [A, B]); m.paint();
assert.strictEqual(m.painted.at(-1).total, 10);
const late = [{ ...A, torrents: 1001 }, B];   // answer to a request made while "hoard" was picked
m.set("vpn", late); m.paint();
assert.strictEqual(m.painted.at(-1).total, 10, "a late list does not bring the old engine back");
console.log("hoard_strip_figures: ok");
