'use strict';
const assert = require('assert');
const fs = require('fs');
const src = fs.readFileSync(require('path').join(__dirname, '../static/app.js'), 'utf8');
function grab(name) {
    const start = src.indexOf('function ' + name + '(');
    assert(start >= 0);
    return src.slice(start, src.indexOf('\n}\n', start) + 2);
}
const esc = s => String(s).replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;').replaceAll('"', '&quot;');
const verify = new Function('t', 'esc', grab('_trackerVerifyTag') + '; return _trackerVerifyTag;')(s => s, esc);
for (const verdict of ['absent', 'unknown']) {
    const html = verify({verdict});
    assert(html.includes('presence unconfirmed'));
    assert(html.includes('may omit the requesting peer'));
    assert(!html.includes('mode-race'), 'inconclusive presence must not look like a failure');
}
assert(verify({verdict:'v4_missing'}).includes('mode-race'));
assert(verify({verdict:'v6_missing'}).includes('mode-race'));
assert(verify({verdict:'ok'}).includes('mode-hoard'));
const tbody = {innerHTML:''};
const table = new Function('document', 'esc', 'formatSpeed', 'formatBytes', '_labelCells', 't',
    'let _trkStatsSig="";' + grab('_renderTrackerStatsTable') + '; return _renderTrackerStatsTable;')(
    {getElementById:()=>tbody}, esc, String, String, ()=>{}, s=>s);
const row = {tracker:'example.test', upload_rate:0, download_rate:0, peers:0, active:0, torrents:1, cum_uploaded:0, cum_downloaded:0};
table([{...row,engine:'Library'}, {...row,engine:'Archive <B>'}, {...row,engine:'hoard'}]);
assert(tbody.innerHTML.includes('Library'));
assert(tbody.innerHTML.includes('Archive &lt;B&gt;'));
assert(!tbody.innerHTML.includes('>race<'));
const chart = {data:{}, options:{plugins:{legend:{}}}, update(){}};
const render = new Function('Chart', '_mkDualChart', 'formatSpeed',
    'let _trkStatsChart=null;' + grab('_renderTrackerStatsChart') + '; return _renderTrackerStatsChart;')({},()=>chart,String);
render([
    {engine:'Library',ts:1,upload_rate:10}, {engine:'Archive',ts:1,upload_rate:20},
    {engine:'Library',ts:2,upload_rate:0}, {engine:'hoard',ts:2,upload_rate:30}
]);
assert.deepEqual(chart.data.datasets.map(d=>[d.label,d.data]),[
    ['Archive ↑',[20,null]], ['Library ↑',[10,0]], ['hoard ↑',[null,30]]
]);
render([{engine:'race',ts:3,upload_rate:40}]);
assert.deepEqual(chart.data.datasets.map(d=>[d.label,d.data]),[['race ↑',[40]]]);
render([]);
assert.deepEqual(chart.data.datasets,[]);
console.log('tracker status and engine statistics: OK');
