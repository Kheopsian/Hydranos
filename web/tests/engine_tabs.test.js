"use strict";
const fs=require('fs'),assert=require('assert'),path=require('path');
const src=fs.readFileSync(path.join(__dirname,'../static/app.js'),'utf8');
function grab(n){const m=new RegExp('^(async )?function '+n+'\\(','m').exec(src);return src.slice(m.index,src.indexOf('\n}\n',m.index)+2);}
const elements={};const document={getElementById:id=>elements[id]||(elements[id]={innerHTML:'',textContent:'',value:''}),querySelector:()=>({style:{}})};
const run=new Function('document',`
let _hoardEngine='',_hoardEngineList=[],_hoardPageSeq=0,_hoardPageApplied=0,_hoardAllTorrents=[1],_selAll={};
let cleared=0,closed=0,fetched=0;
const _hoardCatInc=[],_hoardCatExc=[],_hoardTagInc=[],_hoardTagExc=[],_hoardTrackerInc=[],_hoardTrackerExc=[],_hoardErrInc=[],_hoardErrExc=[];
let _hoardStateFilter='';
const esc=x=>String(x),t=x=>x,formatSpeed=x=>x+' B/s';
const _clearSelection=()=>{cleared++;_selAll=null},closeHoardDetail=()=>closed++,renderHoardTable=()=>{},fetchHoardPage=()=>fetched++;
${['_locationLabel','_renderEngineTabs','_selectHoardEngine','_hoardFilterParams'].map(grab).join('\n')}
return {render:_renderEngineTabs,select:_selectHoardEngine,label:_locationLabel,filter:()=>_hoardFilterParams(new URLSearchParams()).toString(),state:()=>({cleared,closed,fetched,rows:_hoardAllTorrents,selection:_selAll})};`)(document);
run.render([{id:'race',role:'race'},{id:'hoard',role:'hoard'},{id:'VPN1',role:'hoard'}]);
assert(!elements['hoard-engine-tabs'].innerHTML.includes('data-engine="race"'));
run.select('VPN1');assert.equal(run.filter(),'local_engine=VPN1');assert.equal(run.state().cleared,1);assert.equal(run.state().closed,1);assert.deepEqual(run.state().rows,[]);
run.select('missing');assert.equal(run.filter(),'local_engine=VPN1');
run.select('');assert.equal(run.filter(),'');assert.equal(run.label('local-VPN1'),'VPN1');assert.equal(run.label('remote-VPN1'),'remote-VPN1');
console.log('engine tabs: OK');
