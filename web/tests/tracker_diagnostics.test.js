'use strict';
const assert = require('assert');
const fs = require('fs');
const src = fs.readFileSync(require('path').join(__dirname, '../static/app.js'), 'utf8');
function grab(name) {
    const start = src.indexOf('function ' + name + '(');
    assert(start >= 0);
    return src.slice(start, src.indexOf('\n}\n', start) + 2);
}
const explain = new Function('t',grab('trackerErrorText')+';return trackerErrorText;')(s=>s);
assert.equal(explain('<url>): operation timed out'),'Timed out: the tracker did not respond in time.');
assert.equal(explain('https://tracker.test/passkey-timeout: tracker: Unregistered torrent'),'tracker: Unregistered torrent');
assert.equal(explain('<url>): client error (Connect): dns error: host has no address'),'DNS error: the tracker address could not be resolved.');
assert.equal(explain('tracker: Unregistered torrent'),'tracker: Unregistered torrent');
assert.equal(explain('tracker: Backend request timed out; retry later'), 'tracker: Backend request timed out; retry later');
assert.equal(explain('v4: tracker: Request timed out | v6: tracker: Request timed out'), 'v4: tracker: Request timed out | v6: tracker: Request timed out');
assert.equal(explain('https://tracker.test/private-token: operation timed out', true), 'operation timed out');
assert.equal(explain('<url>): client error (Connect): dns error: host has no address', true), 'client error (Connect): dns error: host has no address');
assert.ok(src.includes('trackerErrorText(rawMsg, true)'), 'torrent tracker detail retains original wording');
assert.ok(src.includes('trackerErrorText(_oneHalfIfSame(sm.message), true)'), 'error samples retain original wording');
const fr = JSON.parse(fs.readFileSync(require('path').join(__dirname, '../static/i18n/fr.json'), 'utf8'));
assert.ok(!Object.hasOwn(fr, 'B'));
assert.ok(!Object.hasOwn(fr, 'Connection'));
console.log('tracker diagnostics: OK');

const aggregate = new Function(grab('_trackerHealthByHost') + '; return _trackerHealthByHost;')();
const mixed = {VPN1:{hosts:{'tracker.test':{severity:'amber', errors:[{class:'timeout',count:3}]}}}, hoard:{hosts:{'tracker.test':{severity:'none',errors:[]}}}};
for (const h of [mixed, Object.fromEntries(Object.entries(mixed).reverse())]) {
 const a = aggregate(h)['tracker.test'];
 assert.equal(a.severity, 'amber');
 assert.deepEqual(a.engines,{VPN1:'amber',hoard:'none'});
 assert.equal(a.errors.timeout,3);
}
const highest = aggregate({...mixed, Comics:{hosts:{'tracker.test':{severity:'red',errors:[]}}}});
assert.equal(highest['tracker.test'].severity,'red');
