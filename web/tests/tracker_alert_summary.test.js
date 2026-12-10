'use strict';
const assert = require('assert');
const fs = require('fs');
const src = fs.readFileSync(require('path').join(__dirname, '../static/app.js'), 'utf8');
function grab(name) {
    const start = src.indexOf('function ' + name + '(');
    assert(start >= 0);
    return src.slice(start, src.indexOf('\n}\n', start) + 2);
}
let badge = null;
const summary = {textContent:''};
const tab = {querySelector:()=>badge, appendChild(el){badge=el;}};
const document = {
    querySelector:()=>tab, getElementById:()=>summary,
    createElement:()=>({innerHTML:'', remove(){badge=null;}})
};
const t = (s, v={}) => s.replace('{n}',v.n);
const render = new Function('document','t','esc',grab('_renderTrackerAlerts')+';return _renderTrackerAlerts;')(document,t,String);
render({trackers_red:1,trackers_amber:9});
assert(badge.innerHTML.includes('Action needed: 1'));
assert(badge.innerHTML.includes('Connection: 9'));
assert(!badge.innerHTML.includes('>10<'));
assert(summary.textContent.includes('Distinct trackers'));
assert(summary.textContent.includes('last hour'));
assert(summary.textContent.includes('Hidden and muted'));
render({trackers_red:0,trackers_amber:2});
assert(!badge.innerHTML.includes('class="tab-badge red"'));
assert(badge.innerHTML.includes('Connection: 2'));
render({trackers_red:3,trackers_amber:0});
assert(badge.innerHTML.includes('Action needed: 3'));
assert(!badge.innerHTML.includes('class="tab-badge amber"'));
render({trackers_red:0,trackers_amber:0});
assert.equal(badge,null);
assert(summary.textContent.includes('No tracker alerts.'));
render({trackers_red:4});
assert(badge.innerHTML.includes('Action needed: 4'));
console.log('tracker alert summary: OK');

// The real French dictionary must not change the shared workflow column.
const fr = JSON.parse(fs.readFileSync(require('path').join(__dirname, '../static/i18n/fr.json'), 'utf8'));
const french = (s, v={}) => (fr[s] || s).replace('{n}', v.n);
assert.equal(french('Action'), 'Action');
const renderFrench = new Function('document','t','esc',grab('_renderTrackerAlerts')+';return _renderTrackerAlerts;')(document,french,String);
renderFrench({trackers_red:1,trackers_amber:9});
assert(badge.innerHTML.includes('À corriger : 1'));
assert(summary.textContent.includes('À corriger:'));
assert(!summary.textContent.includes('Action:'));

assert(summary.textContent.includes('Alertes de connexion:'));
