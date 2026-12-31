import { expect, test } from "vitest";
import { changesIn, lookFor, pieces, readVersions } from "../src/state/changelog";
// The real one, whatever has been written in it.
import file from "../../CHANGELOG.md?raw";

const TEXT = `# Changelog

About the file.

- not a change

## Unreleased

### Fixed

- One thing
  on two lines.

  A second paragraph.
  - with a list
    that wraps

  A third, which says
  405. Not an item.

      code in it

> quoted
> twice

- Another.

## v4.15.0 -- a pass, with -- dashes

A word first.

### Added
- **A \`flag\`** was added.

    some words
      deeper

- Fenced:
  \`\`\`toml
  [a]
    b = 1

  c
  \`\`\`
  after.

### Fixed
- Last.

### Added
- Back again.

## v3.3.0 — 2026-07-29

1. First.
`;

test("the file is read by version, kind and change", () => {
  const [next, now, old] = readVersions(TEXT);
  expect(next).toEqual({
    name: "Unreleased",
    title: "",
    date: "",
    sections: [
      {
        name: "Fixed",
        entries: [
          {
            item: true,
            blocks: [
              { as: "text", text: "One thing on two lines." },
              { as: "text", text: "A second paragraph." },
              { as: "list", lines: ["with a list that wraps"] },
              { as: "text", text: "A third, which says 405. Not an item." },
              { as: "code", text: "code in it" },
            ],
          },
          { item: false, blocks: [{ as: "quote", text: "quoted twice" }] },
          { item: true, blocks: [{ as: "text", text: "Another." }] },
        ],
      },
    ],
  });
  expect(now).toMatchObject({ name: "4.15.0", title: "a pass, with -- dashes" });
  expect(now?.sections.map((s) => [s.name, s.entries.length])).toEqual([["", 1], ["Added", 3], ["Fixed", 1]]);
  expect(now?.sections[1]?.entries.slice(0, 2)).toEqual([
    { item: true, blocks: [{ as: "text", text: "**A `flag`** was added." }, { as: "text", text: "some words deeper" }] },
    { item: true, blocks: [{ as: "text", text: "Fenced:" }, { as: "code", text: "[a]\n  b = 1\n\nc" }, { as: "text", text: "after." }] },
  ]);
  expect(changesIn(now?.sections ?? [])).toBe(4);
  expect(old).toMatchObject({ name: "3.3.0", title: "", date: "2026-07-29", sections: [{ entries: [{ item: true, blocks: [{ text: "1. First." }] }] }] });
});

test("every change of the real file is there", () => {
  const all = readVersions(file);
  expect(all.length).toBe(file.match(/^## /gm)?.length);
  expect(new Set(all.map((v) => v.name)).size).toBe(all.length);
  expect(all.filter((v) => !v.sections.length)).toEqual([]);
  const top = all.reduce((sum, v) => sum + changesIn(v.sections), 0);
  const body = file.slice(file.indexOf("\n## "));
  // Nothing is lost, and no mark is left to be seen.
  const letters = (text: string) => text.replace(/[^\p{L}\p{N}]/gu, "");
  const blocks = all.flatMap((v) => v.sections.flatMap((s) => s.entries.flatMap((e) => e.blocks)));
  const lines = blocks.flatMap((b) => (b.as === "list" ? b.lines : [b.text]));
  const written = body.replace(/^#{2,6} .*$/gm, "").replace(/^ *```toml$/gm, "");
  expect(letters(lines.join("")).length).toBe(letters(written).length);
  const shown = blocks.filter((b) => b.as !== "code").flatMap((b) => (b.as === "list" ? b.lines : [b.text])).flatMap(pieces);
  expect(shown.filter((p) => p.as === "plain" && /`|\*\*/.test(p.text))).toEqual([]);
  expect(top).toBe(body.match(/^ ?(?:[-*] |\d+\. )/gm)?.length);
});

test("marks in a text", () => {
  expect(pieces("a `b` **c** *d* 2 * 3 -- e \\* f")).toEqual([
    { as: "plain", text: "a " },
    { as: "code", text: "b" },
    { as: "plain", text: " " },
    { as: "strong", text: "c" },
    { as: "plain", text: " " },
    { as: "em", text: "d" },
    { as: "plain", text: " 2 * 3 – e * f" },
  ]);
  expect(pieces("the *arr and `*x` with *one `*` more*").map((p) => p.as)).toEqual(["plain", "code", "plain", "em"]);
  expect(pieces("[x](docs/API.md)")).toEqual([{ as: "link", text: "x", href: "https://github.com/Kheopsian/Hydranos/blob/main/docs/API.md" }]);
  expect(pieces("[x](javascript:alert)")).toEqual([{ as: "plain", text: "x" }]);
});

test("a search keeps what holds every word", () => {
  const all = readVersions(TEXT);
  expect(lookFor(all, " ")).toHaveLength(3);
  expect(lookFor(all, "FLAG added").map((v) => [v.name, v.sections.length])).toEqual([["4.15.0", 1]]);
  expect(lookFor(all, "v4.1")[0]?.sections).toHaveLength(3);
  expect(lookFor(all, "4.15.0 flag").map((v) => changesIn(v.sections))).toEqual([1]);
  expect(lookFor(all, "2026-07")[0]?.name).toBe("3.3.0");
  expect(lookFor(all, "nothing like it")).toEqual([]);
});
