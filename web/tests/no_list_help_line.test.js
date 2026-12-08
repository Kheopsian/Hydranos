"use strict";
// The Race and Hoard lists carried a line of help above them ("Right-click a
// torrent for actions. Ctrl+A selects all...") that said what every user
// learns once and then reads forever. It is gone, and stays gone.
const fs = require("fs"), path = require("path"), assert = require("assert");
const tpl = fs.readFileSync(path.join(__dirname, "../templates/index.html"), "utf8");
assert.ok(!tpl.includes("Right-click a torrent for actions"), "the help line is not on the page");
console.log("no_list_help_line: ok");
