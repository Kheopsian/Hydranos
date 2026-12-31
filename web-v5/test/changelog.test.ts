import { expect, test } from "vitest";
import { lookFor, pieces, readVersions } from "../src/state/changelog";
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

- Another.

## v4.15.0 -- a pass, with -- dashes

A word first.

### Added
- **A \`flag\`** was added.

    some code
      deeper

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
          { kind: "item", parts: ["One thing on two lines.", "A second paragraph."], sub: ["with a list that wraps"] },
          { kind: "item", parts: ["Another."], sub: [] },
        ],
      },
    ],
  });
  expect(now).toMatchObject({ name: "4.15.0", title: "a pass, with -- dashes" });
  expect(now?.sections.map((s) => [s.name, s.entries.length])).toEqual([["", 1], ["Added", 2], ["Fixed", 1]]);
  expect(old).toMatchObject({ name: "3.3.0", title: "", date: "2026-07-29", sections: [{ entries: [{ kind: "item", parts: ["1. First."] }] }] });
});

test("every change of the real file is there", () => {
  const all = readVersions(file);
  expect(all.length).toBe(file.match(/^## /gm)?.length);
  expect(new Set(all.map((v) => v.name)).size).toBe(all.length);
  expect(all.filter((v) => !v.sections.length)).toEqual([]);
  const top = all.flatMap((v) => v.sections.flatMap((s) => s.entries)).filter((e) => e.kind === "item").length;
  const body = file.slice(file.indexOf("\n## "));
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
  expect(pieces("[x](docs/API.md)")).toEqual([{ as: "link", text: "x", href: "https://github.com/Kheopsian/Hydranos/blob/main/docs/API.md" }]);
  expect(pieces("[x](javascript:alert)")).toEqual([{ as: "plain", text: "x" }]);
});

test("a search keeps what holds every word", () => {
  const all = readVersions(TEXT);
  expect(lookFor(all, " ")).toHaveLength(3);
  expect(lookFor(all, "FLAG added").map((v) => [v.name, v.sections.length])).toEqual([["4.15.0", 1]]);
  expect(lookFor(all, "v4.1")[0]?.sections).toHaveLength(3);
  expect(lookFor(all, "nothing like it")).toEqual([]);
});
