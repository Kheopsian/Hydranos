'use strict';
const assert = require('assert');
const fs = require('fs');
const src = fs.readFileSync(require('path').join(__dirname, '../static/app.js'), 'utf8');
function grab(name) {
    const start = src.indexOf('function ' + name + '(');
    assert(start >= 0);
    return src.slice(start, src.indexOf('\n}\n', start) + 2);
}
const sort = new Function(grab('_sortTrackerRows') + '; return _sortTrackerRows;')();
const rows = [{host:'a',torrents:2,status:'ok'}, {host:'c',torrents:10,status:'ok'}, {host:'b',torrents:2,status:'error'}];
assert.deepEqual(sort(rows, {}, 'torrents', false).map(r=>r.host), ['c','a','b']);
assert.deepEqual(sort(rows, {}, 'torrents', true).map(r=>r.host), ['a','b','c']);
const health = {a:{severity:'amber',errors:{timeout:5}},c:{severity:'red',errors:{auth:1}}};
assert.deepEqual(sort(rows, health, 'status', true).map(r=>r.host), ['c','a','b']);
assert.deepEqual(sort(rows, health, 'errors', false).map(r=>r.host), ['a','c','b']);
assert.deepEqual(rows.map(r=>r.host), ['a','c','b']);

console.log('tracker sort: OK');
const html = fs.readFileSync(require('path').join(__dirname, '../templates/index.html'), 'utf8');
assert.equal((html.match(/data-on-click="sortTrackers\(this.closest\('th'\)\)"/g)||[]).length, 7);
assert(!html.includes('onclick="sortTrackers'));
