'use strict';
const assert = require('assert');
const fs = require('fs');
const src = fs.readFileSync(require('path').join(__dirname, '../static/app.js'), 'utf8');
function grab(name) {
 const start = src.search(new RegExp('(?:async )?function '+name+'\\('));
 assert(start >= 0);
 return src.slice(start,src.indexOf('\n}\n',start)+2);
}
(async()=>{
 const nodes = {};
 const document = {getElementById(id){return nodes[id] ||= {value:'',textContent:'',style:{}};}};
 const selected = new Map([['a',{hash:'a',agent:'local-vpn'}],['b',{hash:'b',agent:'local-hoard'}]]);
 let captured;
 const payload = {items:[...selected.values()]};
 const make = new Function('document','_selected','_selAll','_selCount','_selectionPayload','_hideCtxMenu','tp','t','_runSelection',
 'let _announceSelection=null;'+grab('_editAnnounceSelected')+grab('closeBulkAnnounce')+grab('saveBulkAnnounce')+';return {open:_editAnnounceSelected,save:saveBulkAnnounce,close:closeBulkAnnounce};');
 const ui=make(document,selected,null,()=>2,()=>payload,()=>{},n=>String(n),v=>v,async(...args)=>captured=args);
 ui.open();
 assert.equal(nodes['announce-bulk-modal'].style.display,'flex');
 // The target list is captured when the dialog opens, not when it is submitted.
 selected.clear();
 nodes['announce-bulk-from'].value='https://old.test/key/announce';
 nodes['announce-bulk-to'].value='javascript:alert(1)';
 await ui.save(); assert.equal(captured,undefined);
 nodes['announce-bulk-to'].value='https://new.test/key/announce';
 await ui.save();
 assert.equal(captured[0],'replace-announce');
 assert.deepEqual(captured[3],payload);
 assert.equal(captured[3].items.length,2);
 assert.equal(nodes['announce-bulk-modal'].style.display,'none');
 const filter={filter:'local_engine=vpn',view:'hoard',expect:300,exclude:[]};
 const all=make(document,selected,{},()=>300,()=>filter,()=>{},n=>String(n),v=>v,async(...args)=>captured=args);
 all.open();
 nodes['announce-bulk-from'].value='https://old.test/announce';
 nodes['announce-bulk-to'].value='udp://new.test:80/announce';
 await all.save(); assert.equal(captured[3],filter);
 captured=null; all.open();all.close();await all.save();assert.equal(captured,null);
 console.log('bulk announce: OK');
})().catch(e=>{console.error(e);process.exit(1);});
