'use strict';
const assert = require('assert'), fs = require('fs'), path = require('path');
const src = fs.readFileSync(path.join(__dirname, '../static/app.js'), 'utf8');
const html = fs.readFileSync(path.join(__dirname, '../templates/index.html'), 'utf8');
const start=src.indexOf('function _configEngineNetworkMarkup(');
const fn=src.slice(start,src.indexOf('\n}\n',start)+2);
const render=new Function('t','esc','_netStateWord','incoExitIP',fn+';return _configEngineNetworkMarkup;')((s,p={})=>s.replace('{iface}',p.iface),s=>String(s).replaceAll('<','&lt;'),s=>s,s=>s);
const text=render([{id:'VPN1',role:'hoard',bind_interface:'hgvpn1'},{id:'hoard',role:'hoard',bind_interface:''}], [{engine:'VPN1',state:'ok',exit_ip:'203.0.113.1'}], {engine:[{name:'VPN1',session:{allow_direct:false}}]}, [], true, true);
assert(text.includes('hgvpn1'));assert(text.includes('Direct fallback forbidden'));assert(text.includes('203.0.113.1'));assert(text.includes('Default interface'));assert(!text.includes('>ok<'));assert(text.includes('unknown'));
assert(!render([{id:'test',role:'hoard',bind_interface:'<unsafe>'}],[],{}).includes('<unsafe>'));
console.log('config network and visible destination: OK');

const custom=render([{id:'custom-engine',role:'race',bind_interface:'vpn0'}],[{engine:'custom-engine',state:'ok',exit_ip:'203.0.113.8'}],{engine:[{name:'custom-engine',session:{bind_interface:'vpn1'}}]},[{name:'vpn0'},{name:'vpn1'}]);
assert(custom.includes('data-engine="custom-engine"'));assert(custom.includes('value="vpn1" selected'));assert(custom.includes('Restart to apply'));assert(!custom.includes('VPN1'));
assert(html.includes('data-on-click="openEngineCreation()"'));
(async()=>{
const begin=src.indexOf('async function saveConfigEngineNetwork('), end=src.indexOf('\n}\n',begin)+2;
let sent,banner='';const result={textContent:''};
const save=new Function('document','api','t','_setRestartBanner',src.slice(begin,end)+';return saveConfigEngineNetwork;')({getElementById:id=>id.startsWith('config-net-result')?result:{value:'wg-test'}},async(url,opts)=>{sent={url,body:JSON.parse(opts.body)};return {restart_required:true}},s=>s,s=>banner=s);
await save('custom-engine',0);assert.equal(sent.url,'/api/engines/custom-engine/network');assert.deepEqual(sent.body,{bind_interface:'wg-test'});assert(result.textContent.includes('Restart required'));assert(banner.includes('restartDaemon'));
})().catch(e=>{console.error(e);process.exit(1)});

const directConfig={hoard:{allow_direct:false}};
assert(!render([{id:'hoard',role:'hoard'}],[],directConfig,[],true,false).includes('Direct fallback forbidden'));
assert(render([{id:'hoard',role:'hoard'}],[],directConfig,[],true,true).includes('Direct fallback forbidden'));
assert(!render([{id:'hoard',role:'hoard'}],[],{hoard:{allow_direct:true}},[],true,true).includes('Direct fallback forbidden'));
assert(html.includes('data-on-click="loadConfigEngineNetwork(true)"'));
assert(src.includes('api("/api/network/engines" + (refresh ? "?refresh=1" : ""))'));
