"use strict";
const fs = require('fs'), path = require('path'), vm = require('vm'), assert = require('assert');
const src = fs.readFileSync(path.join(__dirname, '../static/app.js'), 'utf8');
const section = src.slice(src.indexOf('// A file drop only prepares'), src.indexOf('// ─── Categories'));
function setup() {
    const elements = {}, events = {}, calls = [], notices = [], tabs = [];
    const el = id => elements[id] ||= {value:'', files:[], disabled:false, dataset:{}, style:{}, textContent:'', focus(){this.focused=true}, addEventListener(type, cb){events[id+':'+type]=cb}};
    const context = {
        document: {getElementById:el, body:{classList:{add(){},remove(){}}}, addEventListener(type, cb){events[type]=cb}},
        window:{addEventListener(){}},
        api: async (url, opts) => {calls.push({url,opts}); return url === '/api/engines' ? [{id:'hoard',role:'hoard'},{id:'VPN1',role:'hoard'}] : {engine:'VPN1',mode:'hoard'}},
        fetch: async (url, opts) => {calls.push({url,opts});return {ok:true,json:async()=>({engine:'VPN1',mode:'hoard'})}},
        API_KEY: "test-key",
        DataTransfer: class {constructor(){this.files=[];this.items={add:f=>this.files.push(f)}}},
        FormData: class {constructor(){this.values={}} append(k,v){this.values[k]=v}},
        hydraNotify: x=>notices.push(x), hydraConfirm: async()=>true,
        renderTorrentPreview:()=>{}, activateTab:tab=>tabs.push(tab),
        esc:String, t:(s,p={})=>Object.entries(p).reduce((v,[k,x])=>v.replaceAll("{"+k+"}",x),s), tp:(n,a,b)=>n===1?a:b,
        _addOverrides:()=>({}), updateOverview(){},updateRaceTorrents(){},updateHoardStats(){},updateMagnets(){},
        setTimeout:()=>0, clearTimeout(){}, console,
    };
    vm.createContext(context);vm.runInContext(section,context);
    el('save-path').value='/data/test';
    return {context,el,events,calls,notices,tabs,submit:()=>events['add-torrent-form:submit']({preventDefault(){}})};
}
(async()=>{
    let h=setup();
    const files=[{name:'a.torrent'},{name:'b.TORRENT'}];
    await h.context.prepareTorrentDrop({files});
    assert.deepStrictEqual(Array.from(h.el('torrent-upload').files),files);
    assert.strictEqual(h.el('torrent-engine').value,'');
    assert.deepStrictEqual(h.tabs,['add']);
    assert.strictEqual(h.calls.length,0,'dropping files must never upload');

    h.el('torrent-engine').value='VPN1';
    h.el('save-path').value='   ';
    await h.submit();
    assert.strictEqual(h.calls.length,0,'missing folder must not upload');
    assert.strictEqual(h.el('torrent-upload').files.length,2,'files remain available after validation');
    h.el('save-path').value='/data/test';
    await h.submit();
    assert.strictEqual(h.calls.length,2,'each selected file is uploaded: '+h.el('add-result').textContent);
    for (const call of h.calls) {
        assert.strictEqual(call.opts.body.values.engine,'VPN1');
        assert(!('mode' in call.opts.body.values));
    }
    h=setup();
    await h.context.prepareTorrentDrop({files:[{name:'a.torrent'},{name:'not-a-torrent.txt'}]});
    assert.strictEqual(h.el('torrent-upload').files.length,0,'mixed drops are refused whole');
    assert.strictEqual(h.tabs.length,0);
    h.el('torrent-upload').files=[{name:'pending.torrent'}];
    h.context.hydraConfirm=async()=>false;
    await h.context.prepareTorrentDrop({files});
    assert.strictEqual(h.el('torrent-upload').files[0].name,'pending.torrent','cancel preserves pending input');
    h=setup();
    h.el('torrent-engine').value='VPN1';
    h.el('torrent-upload').files=[{name:'a.torrent'}];
    await h.submit();
    assert.strictEqual(h.calls[0].opts.body.values.engine,'VPN1','single upload targets named engine');
    assert(h.el('add-result').innerHTML.includes('VPN1'),'success reports actual engine, not just role');
    for (const source of ['torrent-path','magnet-uri']) {
        h=setup();h.el('torrent-engine').value='VPN1';h.el(source).value=source==='magnet-uri'?'magnet:?xt=test':'/data/a.torrent';
        await h.submit();
        assert.strictEqual(JSON.parse(h.calls[0].opts.body).engine,'VPN1',source+' carries the explicit engine');
    }
    for (const kind of ['single','bulk','torrent-path','magnet-uri']) {
        h=setup();h.el('torrent-category').value='hoard-category';h.el('save-path').value='';
        if(kind==='single'||kind==='bulk') h.el('torrent-upload').files=kind==='single'?[files[0]]:files;
        else h.el(kind).value=kind==='magnet-uri'?'magnet:?xt=test':'/data/a.torrent';
        await h.submit();
        assert(h.calls.length>0);
        for(const call of h.calls){
            const body=call.opts.body.values || JSON.parse(call.opts.body);
            assert(!('engine' in body),'category placement must omit engine: '+kind);
            assert.strictEqual(body.category,'hoard-category');
            assert.strictEqual(body.save_path,'','server must choose category/node folder');
        }
    }
    h=setup();h.el('torrent-engine').value='removed';
    await h.context.refreshAddEngines();
    assert.strictEqual(h.el('torrent-engine').value,'','removed engines are never silently replaced');
    h.context.api=async()=>{throw new Error('offline')};
    await h.context.refreshAddEngines();
    assert(h.el('torrent-engine').disabled);
    await h.submit();
    assert.strictEqual(h.calls.length,1,'failed engine discovery cannot fall back to another engine');
    for (const kind of ['single','bulk','torrent-path','magnet-uri']) {
        h=setup();
        h.context.api=async(url,opts)=>{
            h.calls.push({url,opts});
            return url==='/api/engines' ? [
                {id:'VPN1',role:'hoard',default_save_path:'/downloads/vpn'},
                {id:'archive',role:'hoard',default_save_path:'/downloads/archive'},
            ] : {engine:'VPN1'};
        };
        await h.context.refreshAddEngines();h.calls.length=0;
        h.el('torrent-engine').value='VPN1';h.el('save-path').value='';
        h.events['torrent-engine:change']();
        assert.strictEqual(h.el('save-path').placeholder,'/downloads/vpn');
        assert.strictEqual(h.el('add-default-folder').textContent,'VPN1 default folder: /downloads/vpn');
        assert.strictEqual(h.el('save-path').required,false);
        if(kind==='single'||kind==='bulk') h.el('torrent-upload').files=kind==='single'?[files[0]]:files;
        else h.el(kind).value=kind==='magnet-uri'?'magnet:?xt=test':'/data/a.torrent';
        await h.submit();
        for(const call of h.calls){
            const body=call.opts.body.values || JSON.parse(call.opts.body);
            assert.strictEqual(body.save_path,'/downloads/vpn',kind+' uses the selected engine default');
        }
        h.calls.length=0;
        h.el('torrent-engine').value='archive';h.events['torrent-engine:change']();
        assert.strictEqual(h.el('save-path').placeholder,'/downloads/archive');
        assert.strictEqual(h.el('add-default-folder').textContent,'archive default folder: /downloads/archive');
        h.el('torrent-category').value='category';h.context.refreshAddFolder();
        assert.strictEqual(h.context._addDefaultFolder(),'','category folder stays server-side');
        h.el('torrent-category').value='';h.el('save-path').value='/manual';
        h.el('torrent-path').value='/data/a.torrent';
        await h.submit();
        const body=h.calls[0].opts.body.values || JSON.parse(h.calls[0].opts.body);
        assert.strictEqual(body.save_path,'/manual','manual folder wins over the default');
        h.el('torrent-engine').value='missing';h.context.refreshAddFolder();
        assert(h.el('save-path').required,'no folder is inferred for an unknown engine');
    }
    h=setup();h.el('torrent-engine').value='VPN1';h.el('save-path').value='/downloads/vpn';
    h.context.api=async(url,opts)=>{
        h.calls.push({url,opts});
        return JSON.parse(opts.body);
    };
    await h.context.saveAddEngineFolder();
    assert.strictEqual(h.calls[0].url,'/api/engines/VPN1/default-save-path');
    assert.strictEqual(h.el('save-path').value,'','saved folder becomes an automatic default');
    assert.strictEqual(h.context._addDefaultFolder(),'/downloads/vpn');
    await h.context.saveAddEngineFolder(true);
    assert.strictEqual(h.context._addDefaultFolder(),'');
    h.context.api=async()=>{throw new Error('refused')};
    h.el('save-path').value='/downloads/refused';
    await h.context.saveAddEngineFolder();
    assert.strictEqual(h.context._addDefaultFolder(),'','failed saves do not change defaults');
    h=setup();await h.context.refreshAddEngines();
    assert.strictEqual(h.el('add-engine-folder-actions').hidden,true,'category placement has no engine actions');
    assert.strictEqual(h.el('add-default-folder').textContent,'');
    for (const id of ['VPN1','hoard']) {
        h.el('torrent-engine').value=id;h.events['torrent-engine:change']();
        assert.strictEqual(h.el('add-engine-folder-actions').hidden,false);
        assert.strictEqual(h.el('add-engine-folder-save').textContent,'Set as default for '+id);
        assert.strictEqual(h.el('add-engine-folder-clear').textContent,'Clear '+id+' default');
    }
    await h.context.prepareTorrentDrop({files});
    assert.strictEqual(h.el('add-engine-folder-actions').hidden,true,'dropping resets stale engine actions immediately');
    assert.strictEqual(h.el('add-engine-folder-save').textContent,'');
    const html=fs.readFileSync(path.join(__dirname,'../templates/index.html'),'utf8');
    assert(html.includes('id="add-engine-folder-actions" hidden'),'actions start hidden before JavaScript loads');
    assert(!html.includes('data-on-click="refreshAddEngines()"'),'opening Add refreshes engines without a separate button');
    h=setup();let prevented=false,stopped=false;
    h.events.dragover({dataTransfer:{types:['Files']},preventDefault(){prevented=true},stopPropagation(){stopped=true}});
    assert(prevented&&stopped,'file drag does not reach column reorder handlers');
    prevented=false;
    h.events.dragover({dataTransfer:{types:['text/plain']},preventDefault(){prevented=true},stopPropagation(){}});
    assert(!prevented,'non-file drags keep existing behavior');
    console.log('torrent drop: preview, validation, cancellation, engine routing and discovery failures OK');
})().catch(err=>{console.error(err);process.exit(1)});
