"use strict";
const fs = require('fs');
const assert = require('assert');
const src = fs.readFileSync(require('path').join(__dirname, '../static/app.js'), 'utf8');
function grab(name) {
 const start = src.indexOf('async function '+name+'(');
 return src.slice(start,src.indexOf('\n}\n',start)+2);
}
(async () => {
 for (const [fn,selected,agent,route] of [
  ['refreshDetail','selectedTorrent','selectedTorrentAgent','race'],
  ['refreshHoardDetail','selectedHoardTorrent','selectedHoardTorrentAgent','hoard']
 ]) {
  for (const label of ['local-VPN1','local-hoard','remote-node','local']) {
   const seen=[];
   const run=new Function('api','console',`let ${selected}='abc',${agent}=${JSON.stringify(label)};${grab(fn)};return ${fn}();`);
   await run(async url=>{seen.push(url);throw new Error('stop after request');},{error(){}});
   assert.deepStrictEqual(seen,[`/api/${route}/torrents/abc`+(label==='local'?'':'?agent='+encodeURIComponent(label))]);
  }
 }
 const seen=[];
 const load=new Function('api','document','renderPeerIdState',`${grab('loadPeerIdState')};return loadPeerIdState;`)(async url=>{seen.push(url);return {};},{getElementById(){return {innerHTML:''};}},()=>{});
 await load('abc','identity','local-VPN1');
 assert.deepStrictEqual(seen,['/api/torrents/abc/trackers?agent=local-VPN1']);
 console.log('detail engine routing: OK');
})().catch(e=>{console.error(e);process.exit(1);});
