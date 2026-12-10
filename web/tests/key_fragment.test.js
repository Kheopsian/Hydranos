"use strict";
const fs = require('fs');
const path = require('path');
const assert = require('assert');
const src = fs.readFileSync(path.join(__dirname, '../static/app.js'), 'utf8').replace(/\r\n/g, '\n');
const start = src.indexOf('(function adoptKeyFromFragment()');
const end = src.indexOf('\n})();', start);
const adopt = new Function('location', 'history', 'localStorage', 'confirm', 't', src.slice(start, end + 6));

// Loads the page at `hash` with `held` already saved; `answer` is what the user
// replies if asked.
function load(hash, held, answer) {
    let saved = held, asked = 0, url = null;
    adopt(
        { hash, pathname: '/', search: '' },
        { replaceState: (_s, _t, u) => { url = u; } },
        { getItem: () => saved, setItem: (_k, v) => { saved = v; } },
        () => { asked++; return answer; },
        s => s,
    );
    return { saved, asked, url };
}

// A fresh browser opened from the fleet page: nothing to lose, nothing asked.
assert.deepStrictEqual(load('#key=node-key', null, false), { saved: 'node-key', asked: 0, url: '/' });
// A key already held survives a link, unless the user accepts the new one.
assert.deepStrictEqual(load('#key=other', 'mine', false), { saved: 'mine', asked: 1, url: '/' });
assert.deepStrictEqual(load('#key=other', 'mine', true), { saved: 'other', asked: 1, url: '/' });
// Opening the same node again asks nothing.
assert.deepStrictEqual(load('#key=mine', 'mine', false), { saved: 'mine', asked: 0, url: '/' });
assert.deepStrictEqual(load('#hoard', 'mine', false), { saved: 'mine', asked: 0, url: null });
console.log('API key from the URL fragment: never replaces a held key unasked OK');
