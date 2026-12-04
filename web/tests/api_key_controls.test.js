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
 const key='synthetic-api-key-for-tests';
 let copied,removed=false,allow=true;
 const elements={};
 const document={hidden:false,getElementById(id){return elements[id] ||= {value:'',type:'password',textContent:'',setAttribute(k,v){this[k]=v;}};},createElement(){return {style:{},select(){copied=this.value;},remove(){removed=true;}};},body:{appendChild(){}},execCommand(){return allow;}};
 const copy=new Function('window','navigator','document',grab('copyCredentialText')+';return copyCredentialText;')({isSecureContext:false},{},document);
 await copy(key);assert.equal(copied,key);assert(removed);
 allow=false;await assert.rejects(copy(key));allow=true;
 copied=null;await assert.rejects(copy('********'));assert.equal(copied,null);
 const make=new Function('API_KEY','document','t','copyCredentialText',grab('hideAccountApiKey')+grab('toggleAccountApiKey')+grab('copyAccountApiKey')+';return {hide:hideAccountApiKey,toggle:toggleAccountApiKey,copy:copyAccountApiKey};');
 const ui=make(key,document,v=>v,copy);
 ui.hide(); assert.equal(elements['account-api-key'].value,'********');
 await ui.copy(); assert.equal(copied,key);assert.equal(elements['account-api-key'].value,'********');
 ui.toggle();assert.equal(elements['account-api-key'].value,key);assert.equal(elements['account-api-key'].type,'text');
 ui.hide();assert.equal(elements['account-api-key'].value,'********');assert.equal(elements['account-api-key-show']['aria-pressed'],'false');
 make('',document,v=>v,copy).hide();assert(elements['account-api-key-copy'].disabled);
 const advanced=new Function('API_KEY','document','copyCredentialText','t','hydraNotify',grab('copyField')+';return copyField;')(key,document,copy,v=>v,()=>{throw new Error('copy failed');});
 document.getElementById('set__daemon__api_key').value='********';
 await advanced('set__daemon__api_key',null);assert.equal(copied,key);
 // Rejected secure clipboard falls back to copying the actual value as well.
 const secure=new Function('window','navigator','document',grab('copyCredentialText')+';return copyCredentialText;')({isSecureContext:true},{clipboard:{async writeText(){throw new Error('denied');}}},document);
 await secure(key);assert.equal(copied,key);
 console.log('API key controls: OK');
})().catch(e=>{console.error(e);process.exit(1);});
