// Translation files. `node scripts/locales.mjs` lists what each language lacks;
// with `--fill`, it first takes what v4 already translated, matching on the
// English text. It never replaces a translation that is there.
import { existsSync, readFileSync, writeFileSync } from "node:fs";

const here = (path) => new URL(`../${path}`, import.meta.url);
const load = (url) => (existsSync(url) ? JSON.parse(readFileSync(url, "utf8")) : {});

const en = load(here("src/locales/en.json"));
const keys = Object.keys(en);

for (const lang of ["fr", "de", "es", "it", "nl", "pt"]) {
  const file = here(`src/locales/${lang}.json`);
  const have = load(file);
  if (process.argv.includes("--fill")) {
    const v4 = load(here(`../web/static/i18n/${lang}.json`));
    // Texts with a variable are left out: v4 names its variables differently.
    for (const key of keys) {
      if (!have[key] && !en[key].includes("{{")) have[key] = v4[en[key]];
    }
    // The order of en.json, then what only this language has (`_many`).
    const extra = Object.keys(have).filter((k) => !(k in en));
    const sorted = [...keys, ...extra].filter((k) => have[k]).map((k) => [k, have[k]]);
    writeFileSync(file, `${JSON.stringify(Object.fromEntries(sorted), null, 2)}\n`);
  }
  const missing = keys.filter((k) => !have[k]);
  console.log(`${lang}: ${keys.length - missing.length}/${keys.length}`);
  for (const key of missing) console.log(`  ${key}`);
}
