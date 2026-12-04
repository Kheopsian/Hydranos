'use strict';
const assert = require('assert');
const fs = require('fs');
const src = fs.readFileSync(require('path').join(__dirname, '../static/app.js'), 'utf8');
function grab(name) {
 const start = src.search(new RegExp('(?:async )?function '+name+'\\('));
 assert(start >= 0);
 return src.slice(start,src.indexOf('\n}\n',start)+2);
}
const parse = new Function(grab('_announcePasskey')+';return _announcePasskey;')();
const key = 'synthetic_key_1234567890';
for (const name of ['passkey','authkey','torrent_pass','key','auth']) assert.equal(parse('https://example.test/announce?'+name+'='+key),key);
for (const path of ['/'+key+'/announce','/announce/'+key,'/'+key+'/announce.php']) assert.equal(parse('https://example.test'+path),key);
for (const url of ['garbage','https://example.test/announce','https://example.test/foo/bar','https://example.test/tracker/announce']) assert.equal(parse(url),null);
(async()=>{
 let opened;
 const entry={hash:'abc',agent:'local-VPN1'};
 const edit=new Function('_selected','_selAll','_selHash','_selAgent','_hideCtxMenu','openTrackerEditor',grab('_editAnnounceSelected')+';return _editAnnounceSelected;');
 edit(new Map([['abc',entry]]),null,v=>v.hash,v=>v.agent,()=>{},(...args)=>opened=args)();
 assert.deepEqual(opened,['abc','local-VPN1']);
 opened=null;
 edit(new Map([['abc',entry]]),{},v=>v.hash,v=>v.agent,()=>{},(...args)=>opened=args)();
 assert.equal(opened,null);
 const urls=[];
 const save=new Function('api','document','t','textToTiers','closeTrackerEditor',`let _trkEditHash='abc',_trkEditAgent='local-VPN1';${grab('saveTrackerEditor')};return saveTrackerEditor;`)(async (url,options)=>{urls.push([url,JSON.parse(options.body)]);return {changed:false};},{getElementById(){return {value:'https://example.test/announce'};}},v=>v,()=>[['https://example.test/announce']],()=>{});
 await save();
 assert.equal(urls[0][0],'/api/torrents/abc/trackers?agent=local-VPN1');
 assert.deepEqual(urls[0][1].tiers,[['https://example.test/announce']]);
 let copied,notice;
 const copy=new Function('window','navigator','document','t','hydraNotify','_hideCtxMenu',`let _passkeyChoices=[{key:${JSON.stringify(key)}}];${grab('_copyPasskeyChoice')};return _copyPasskeyChoice;`)({isSecureContext:false},{},{createElement(){return {style:{},select(){copied=this.value;},remove(){}};},body:{appendChild(){}},execCommand(){return true;}},v=>v,v=>notice=v,()=>{});
 await copy(0);
 assert.equal(copied,key);assert.equal(notice,'Passkey copied.');
 console.log('tracker context: OK');
})().catch(e=>{console.error(e);process.exit(1);});
