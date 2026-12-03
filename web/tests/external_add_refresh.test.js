"use strict";
const fs = require("fs"), path = require("path"), assert = require("assert");
const src = fs.readFileSync(path.join(__dirname, "../static/app.js"), "utf8");
const start = src.indexOf("    _sseConn.onmessage = (ev) => {");
const end = src.indexOf("    _sseConn.onerror =", start);
const calls = [];
const handler = new Function("calls", `
 const _sseConn = {}, document = {hidden:false};
 const _scheduleRaceRefetch = () => calls.push("race");
 const _scheduleHoardMembership = () => calls.push("hoard");
 ${src.slice(start,end)}
 return _sseConn.onmessage;`)(calls);
for (const mode of ["hoard", "race"]) handler({data:JSON.stringify({event:"library_changed",data:{mode,agent:"local-extra"}})});
assert.deepStrictEqual(calls, ["hoard", "race"]);
// An add during an in-flight page fetch must queue another read, not be lost.
const timerStart = src.indexOf("let _hoardMembershipTimer =");
const timerEnd = src.indexOf("let _hoardRenderScheduled", timerStart);
const harness = new Function(`
 let queue = [], reads=0, _hoardPageBusy=true;
 const _hoardTabVisible=()=>true, fetchHoardPage=()=>reads++;
 const setTimeout=f=>{queue.push(f);return queue.length;};
 ${src.slice(timerStart,timerEnd)}
 return { schedule:_scheduleHoardMembership, tick:()=>queue.shift()(), idle:()=>_hoardPageBusy=false, reads:()=>reads };`)();
harness.schedule(300);harness.tick();assert.strictEqual(harness.reads(),0);
harness.idle();harness.tick();assert.strictEqual(harness.reads(),1);
console.log("external_add_refresh: ok");
