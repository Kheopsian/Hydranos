'use strict';
const assert = require('assert'), fs = require('fs'), path = require('path');
const src = fs.readFileSync(path.join(__dirname, '../static/app.js'), 'utf8');
const html = fs.readFileSync(path.join(__dirname, '../templates/index.html'), 'utf8');
function extract(name) { const i = src.indexOf(`function ${name}(`); return src.slice(i, src.indexOf('\n}\n',i)+2); }
const fields = Object.fromEntries(['en-network','en-sam-field','en-iface-field','en-result'].map(id=>[id,{value:'',style:{}}]));
fields['en-network'].value = 'i2p';
new Function('document', extract('toggleEngineI2P')+';toggleEngineI2P();')({getElementById:id=>fields[id]});
assert.equal(fields['en-sam-field'].style.display,''); assert.equal(fields['en-iface-field'].style.display,'none');
let sent;
Object.assign(fields, {'en-id':{value:'i2p-race'},'en-role':{value:'race'},'en-port':{value:'16473'},'en-sam':{value:'127.0.0.1:7656'},'en-iface':{value:'wg1'}});
const save = new Function('document','api','hideEngineForm','updateNodes','t', 'return async '+extract('saveEngine')+';')({getElementById:id=>fields[id]},async(url,opts)=>{sent={url,body:JSON.parse(opts.body)}; return {restart_required:true};},()=>{},async()=>{},s=>s);
(async()=>{
    await save(); assert.deepEqual(sent,{url:'/api/engines',body:{id:'i2p-race',role:'race',listen_port:16473,bind_interface:'',i2p_sam:'127.0.0.1:7656'}});
    fields['en-sam'].value=''; sent=null; await save(); assert.equal(sent,null); assert(fields['en-result'].textContent.includes('required'));
    fields['en-network'].value='standard'; await save(); assert.equal(sent.body.bind_interface,'wg1'); assert(!Object.hasOwn(sent.body,'i2p_sam'));
    const render=new Function('t','esc',extract('_configEngineNetworkMarkup')+';return _configEngineNetworkMarkup;')(s=>s,s=>String(s).replaceAll('<','&lt;'));
    const markup=render([{id:'i2p-race',role:'race',network:'i2p',i2p_sam:'127.0.0.1:7656',i2p_connected:true}],[],{});
    assert(markup.includes('I2P only')); assert(markup.includes('127.0.0.1:7656')); assert(!markup.includes('saveConfigEngineNetwork'));
    assert(html.includes('id="en-network"')); assert(html.includes('id="en-sam"'));
    console.log('I2P engine creation and display: OK');
})().catch(e=>{ console.error(e);process.exit(1); });
