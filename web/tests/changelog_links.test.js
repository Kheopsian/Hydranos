'use strict';
const assert = require('assert');
const fs = require('fs');
const src = fs.readFileSync(require('path').join(__dirname, '../static/app.js'), 'utf8');
const start = src.indexOf('function _renderMarkdown(');
assert(start >= 0);
const render = new Function(src.slice(start, src.indexOf('\n}\n', start) + 2) + ';return _renderMarkdown;')();

for (const bad of ['javascript:alert(1)', 'JavaScript:alert(1)', 'java\tscript:alert(1)', 'data:text/html,x']) {
 const out = render('[click](' + bad + ')');
 assert(!out.includes('<a '), out);
 assert(out.includes('click'), out);
}
// A scheme hidden behind a backslash escape is seen once the escape is gone.
for (const bad of ['ms\\-foo:bar', 'javascript\\.x:alert(1)']) {
 const out = render('[x](' + bad + ')');
 assert(!out.includes('<a '), out);
}
// Two backslashes leave one, which is not removed a second time.
const kept = render('[x](ms\\\\-foo:bar)');
assert(!kept.includes('href="ms-foo:'), kept);
assert(render('[a](https://example.test/a\\_b)').includes('href="https://example.test/a_b"'));
const breakout = render('[hover](x" onmouseover="alert(1))');
assert(!breakout.includes('onmouseover="'), breakout);
assert(render('[a](https://example.test/?a=1&b=2)').includes('<a href="https://example.test/?a=1&amp;b=2"'));
assert(render('[docs](docs/RSS-FEEDS.md)').includes('<a href="docs/RSS-FEEDS.md"'));
console.log('changelog links: OK');
