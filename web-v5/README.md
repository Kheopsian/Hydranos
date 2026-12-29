# Hydranos v5 interface

TypeScript, Preact, Vite and Tailwind CSS v4. Why and how: [docs/v5](../docs/v5/PLAN.md).

Needs [Bun](https://bun.com), in the version `package.json` names or newer.

```sh
bun install --frozen-lockfile
bun run dev      # live reload; API calls go to http://127.0.0.1:8199, or $HYDRANOS_URL
bun run test     # not `bun test`, which is another test runner
bun run build    # writes dist/, which `cargo build` puts in the binary, served at /v5/
```

Texts are in `src/locales`. `bun scripts/locales.mjs` lists what each language
lacks; `--fill` first takes what v4 already translated.
