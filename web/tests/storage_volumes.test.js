'use strict';
const assert = require('assert'), fs = require('fs'), path = require('path');
const src = fs.readFileSync(path.join(__dirname, '../static/app.js'), 'utf8');
function grab(name) {
    const start = src.indexOf('function ' + name + '(');
    assert(start >= 0);
    return src.slice(start, src.indexOf('\n}\n', start) + 2);
}
const roots = new Function(grab('_storageRoots') + ';return _storageRoots;')();
assert.deepEqual(roots(['/data/a','/data','/data/b','/downloads','/database']), ['/data','/database','/downloads']);
assert.deepEqual(roots(['C:\\data\\a','C:\\data','D:\\']), ['D:\\','C:\\data']);
let mobile = false;
const box = {innerHTML:'',textContent:'',classList:{toggle(){}}};
const ui = new Function('document','window','t','esc', 'let _incognito=false,_storageVolumes=[],_storageExpanded=false;' + ['_storageRoots','_storageBytes','_orderedStorageVolumes','_renderStorageVolumes','toggleStorageVolumes'].map(grab).join('\n') + ';return {render:_renderStorageVolumes,toggle:toggleStorageVolumes,incognito(){_incognito=true;}};')(
 {documentElement:{lang:'en'},getElementById:()=>box}, {matchMedia:()=>({matches:mobile})},
 (s,v={})=>s.replace(/\{(\w+)\}/g,(_,k)=>v[k]), s=>String(s).replaceAll('&','&amp;').replaceAll('<','&lt;').replaceAll('"','&quot;'));
const v = (name,free,used=20,roles=['hoard']) => ({available:true,paths:[name],total:100,free,used,roles});
const rows = [v('/race-only',0,99,['race']), v('/room',80), v('/critical',10,90),v('/last',99),v('/middle<script>',50),{available:false,paths:['/offline'],roles:[]}];
ui.render(rows);
assert.equal((box.innerHTML.match(/class="vol(?: warn| down)?"/g)||[]).length,3);
assert(box.innerHTML.indexOf('/offline') < box.innerHTML.indexOf('/critical'));
assert(box.innerHTML.includes('class="vol warn"'));
assert(box.innerHTML.includes('>+2</button>'));
assert(!box.innerHTML.includes('/race-only'));
assert(!box.innerHTML.includes('/room'));
assert(box.innerHTML.includes('data-on-click="toggleStorageVolumes()"'));
ui.toggle();
assert(box.innerHTML.includes('/middle&lt;script>'));
assert(box.innerHTML.includes('/room') && box.innerHTML.includes('aria-expanded="true"'));
ui.toggle();mobile=true;ui.render(rows);
assert.equal((box.innerHTML.match(/class="vol(?: warn| down)?"/g)||[]).length,1);
assert(box.innerHTML.includes('/offline') && box.innerHTML.includes('>+4</button>'));
ui.toggle();ui.incognito();ui.render(rows);
assert(!box.innerHTML.includes('/offline') && !box.innerHTML.includes('/critical'));
ui.render([]);assert.equal(box.textContent,'No data volume');
console.log('hoard storage strip: OK');
