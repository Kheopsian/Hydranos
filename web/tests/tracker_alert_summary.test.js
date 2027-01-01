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
function checkBadge(color, label, count) {
    const button = badge.innerHTML.split('</button>').find(s => s.includes('data-alert="' + color + '"'));
    assert(button && button.startsWith('<button '));
    assert(button.includes('aria-label="' + label + '"'));
    assert(button.includes('title="' + label + '. '));
    assert.equal(button.slice(button.indexOf('>') + 1), String(count));
}
checkBadge('red', 'Action needed: 1', 1);
checkBadge('amber', 'Connection: 9', 9);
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
checkBadge('red', 'À corriger : 1', 1);
checkBadge('amber', french('Connection: {n}', {n:9}), 9);
assert(summary.textContent.includes('À corriger:'));
assert(!summary.textContent.includes('Action:'));

const aggregate = new Function(grab('_trackerHealthByHost') + ';return _trackerHealthByHost;')();
const visible = new Function(grab('_visibleTrackers') + ';return _visibleTrackers;')();
const health = aggregate({
    hoard: {hosts: {a:{severity:'amber'}, b:{severity:'amber'}, c:{severity:'muted'}, d:{severity:'red'}}},
    VPN1: {hosts: {a:{severity:'red'}}}
});
const rows = ['a','b','c','d','e'].map(host => ({host, hidden:host==='d'}));
const hosts = severity => visible(rows, health, severity).map(r => r.host);
assert.deepEqual(hosts('red'), ['a']);
assert.deepEqual(hosts('amber'), ['b']);
assert.deepEqual(hosts(''), ['a','b','c','e']);
assert.deepEqual(visible(rows, {}, 'red'), []);

const matches = new Function(src.match(/const _SEARCH_SEP = .*;/)[0] + grab('_searchMatches') + ';return _searchMatches;')();
const row = {name:'Episode_07.mkv', tags:['Favoris'], category:'Films', tracker_host:'tracker.example'};
assert(matches(row, 'films EXAMPLE fav 07.mkv'));
assert(!matches(row, 'films musique'));

const filters = new Function('document', `
    const _hoardEngine = "", _hoardStateFilter = "";
    const _hoardCatInc=[], _hoardCatExc=[], _hoardTagInc=[], _hoardTagExc=[],
          _hoardTrackerInc=[], _hoardTrackerExc=[], _hoardErrInc=[], _hoardErrExc=[];
    ${grab('_hoardFilterParams')}
    return () => _hoardFilterParams(new URLSearchParams());
`);
const searchBox = {value:'episode'}, filesBox = {checked:false};
const query = filters({getElementById: id => id === 'hoard-search' ? searchBox : filesBox});
assert.equal(query().get('search_files'), null);
filesBox.checked = true;
assert.equal(query().get('search_files'), '1');
searchBox.value = '';
assert.equal(query().get('search_files'), null);
