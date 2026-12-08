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
