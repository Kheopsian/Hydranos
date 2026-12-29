# Hydranos v5 interface

TypeScript, Preact, Vite and Tailwind CSS v4. Why and how: [docs/v5](../docs/v5/PLAN.md).

Needs Node 22.12 or newer.

```sh
npm ci
npm run dev      # live reload; API calls go to http://127.0.0.1:8199, or $HYDRANOS_URL
npm test
npm run build    # writes dist/, which `cargo build` puts in the binary, served at /v5/
```

Texts are in `src/locales`. `node scripts/locales.mjs` lists what each language
lacks; `--fill` first takes what v4 already translated.
