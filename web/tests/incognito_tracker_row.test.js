'use strict';
const assert = require('assert');
const fs = require('fs');
const src = fs.readFileSync(require('path').join(__dirname, '../static/app.js'), 'utf8');
function grab(name) {
 const start = src.search(new RegExp('(?:async )?function '+name+'\\('));
 assert(start >= 0, name);
 return src.slice(start,src.indexOf('\n}\n',start)+2);
}
const names = ['_incoHash','incoTracker','incoAnnounce','incoMsg','trackerRowHtml'];
function row(incognito) {
 const make = new Function('_incognito','t','esc','trackerErrorText','fmtCountdown','formatAgo',
  names.map(grab).join('\n')+';return trackerRowHtml;');
 return make(incognito, v=>v, v=>String(v), v=>v, v=>v, ()=>'-')(
  {url:'https://private-tracker.test/announce?passkey=SECRETKEY', endpoints:[]});
}
assert(row(false).includes('private-tracker.test'));
assert(row(false).includes('SECRETKEY'));
const masked = row(true);
assert(!masked.includes('private-tracker.test'), masked);
assert(!masked.includes('SECRETKEY'), masked);
console.log('incognito tracker row: OK');
