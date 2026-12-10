"use strict";
const fs=require('fs'),assert=require('assert'),path=require('path');
const src=fs.readFileSync(path.join(__dirname,'../static/app.js'),'utf8');
function grab(n){const m=new RegExp('^(async )?function '+n+'\\(','m').exec(src);return src.slice(m.index,src.indexOf('\n}\n',m.index)+2);}
const elements={};const document={getElementById:id=>elements[id]||(elements[id]={innerHTML:'',textContent:'',value:''})};
const run=new Function('document',`
let _hoardEngine='',_hoardEngineList=[],_hoardPageSeq=0,_hoardPageApplied=0,_hoardAllTorrents=[1],_selAll={};
let cleared=0,closed=0,fetched=0,painted=[];
const _paintEngineStrip=(p,d)=>painted.push([p,d]);
const _hoardCatInc=[],_hoardCatExc=[],_hoardTagInc=[],_hoardTagExc=[],_hoardTrackerInc=[],_hoardTrackerExc=[],_hoardErrInc=[],_hoardErrExc=[];
let _hoardStateFilter='';
const _errClassOf=()=>'';
const esc=x=>String(x),t=x=>x,formatSpeed=x=>x+' B/s',fmtInt=x=>String(x);
const _clearSelection=()=>{cleared++;_selAll=null},closeHoardDetail=()=>closed++,renderHoardTable=()=>{},fetchHoardPage=()=>fetched++;
${['_locationLabel','_hoardStripFigures','_paintHoardStrip','_renderEngineTabs','_selectHoardEngine','_hoardFilterParams','_hoardMatches'].map(grab).join('\n')}
return {matches:row=>_hoardMatches(row,"",null),render:_renderEngineTabs,select:_selectHoardEngine,label:_locationLabel,filter:()=>_hoardFilterParams(new URLSearchParams()).toString(),last:()=>painted[painted.length-1],state:()=>({cleared,closed,fetched,rows:_hoardAllTorrents,selection:_selAll})};`)(document);
run.render([{id:'race',role:'race'},{id:'hoard',role:'hoard'},{id:'VPN1',role:'hoard'}]);
assert(!elements['hoard-engine-tabs'].innerHTML.includes('data-engine="race"'));
run.render([{id:'race',role:'race'},{id:'hoard',role:'hoard',torrents:5},{id:'VPN1',role:'hoard',torrents:7}]);
run.select('VPN1');assert.equal(run.last()[1].total,7,'the strip follows the engine picked');assert.equal(run.filter(),'local_engine=VPN1');assert.equal(run.state().cleared,1);assert.equal(run.state().closed,1);assert.deepEqual(run.state().rows,[]);
run.select('missing');assert.equal(run.filter(),'local_engine=VPN1');
run.select('');assert.equal(run.last()[1].total,12,'All is the sum');assert.equal(run.filter(),'');assert.equal(run.label('local-VPN1'),'VPN1');assert.equal(run.label('remote-VPN1'),'remote-VPN1');
run.select('hoard');
for (const agent of [undefined, '', 'local', 'local-hoard']) assert(run.matches({agent}), 'default-engine alias remains visible');
assert(!run.matches({agent:'local-VPN1'}));
assert(!run.matches({agent:'node.remote-hoard'}));
run.select('VPN1');
for (const agent of [undefined, '', 'local', 'local-hoard']) assert(!run.matches({agent}));
assert(run.matches({agent:'local-VPN1'}));
run.select('');
run.render([{id:'hoard',role:'hoard'}]);
assert.equal(run.last()[0], 'hoard', 'single-engine installs keep the strip on All');
// The page takes the data-on-* attributes off what is written, so the markup
// read back never equals what was written: the same tabs are not drawn again
// (it would take the focus off them).
{
    let writes=0,kept='';
    elements['hoard-engine-tabs']={get innerHTML(){return kept;},set innerHTML(h){writes++;kept=h.replace(/ data-on-[a-z]+="[^"]*"/g,'');}};
    run.render([{id:'hoard',role:'hoard'}]);run.render([{id:'hoard',role:'hoard'}]);
    assert.equal(writes,1,'the same tabs are written once');
    run.render([{id:'hoard',role:'hoard'},{id:'VPN1',role:'hoard'}]);
    assert.equal(writes,2,'a new engine redraws them');
}
console.log('engine tabs: OK');
