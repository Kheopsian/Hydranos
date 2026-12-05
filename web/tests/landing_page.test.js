"use strict";
const fs = require('fs');
const path = require('path');
const assert = require('assert');
const src = fs.readFileSync(path.join(__dirname, '../static/app.js'), 'utf8');
const start = src.indexOf('function landingPage(');
const end = src.indexOf('\n}\n', start);
let hidden = [], saved = null;
const landing = new Function('hiddenTabs', 'localStorage', 'document', src.slice(start, end + 2) + ';return landingPage;')(
    () => hidden,
    { getItem: () => saved },
    { querySelectorAll: () => ['overview', 'hoard', 'race', 'config'].map(id => ({ dataset: { tab: id } })) }
);
assert.equal(landing(), 'overview');
saved = 'hoard';
assert.equal(landing(), 'hoard');
assert.equal(landing('#race'), 'race');
assert.equal(landing('#missing'), 'hoard');
assert.equal(landing('#key=credential'), 'hoard');
hidden = ['hoard'];
assert.equal(landing(), 'overview');
assert.equal(landing('#hoard'), 'overview');
saved = 'missing';
assert.equal(landing(), 'overview');
console.log('Landing page: defaults, preference, explicit URLs, invalid and hidden tabs OK');
