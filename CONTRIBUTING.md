# Contributing

Thanks for helping. For a large change, open an issue first so we can agree on
the direction before you write it.

## Where the text goes

- **The change itself**: one file in `changelog.d/`, not an entry in
  `CHANGELOG.md` (CI refuses that). Naming and examples:
  [`changelog.d/README.md`](changelog.d/README.md).
- **A new setting**: a comment in `configs/default.toml`, and
  [`docs/API.md`](docs/API.md) if it needs explaining.
- **A new or changed route**: [`docs/API.md`](docs/API.md).
- **Something the web UI does not say by itself**:
  [`docs/WEB-UI.md`](docs/WEB-UI.md).
- **Not the README.** It is for someone discovering Hydranos: what it is, why,
  how to start. Most features need no line there.

## Before you open the pull request

- A fix comes with a test that fails without it.
- From `typhon-engine/`, as CI runs them:

  ```sh
  cargo fmt --check
  cargo clippy --locked --all-targets -- -D warnings
  cargo test --locked --workspace
  ```

- If you touched `web/`: `node --test web/tests/*.test.js` from the root. The
  page allows no inline script, so use `data-on-click=` and not `onclick=`.
- If a screen shown in the README changed: `node tools/screenshots/shoot.mjs`
  retakes the screenshots over made-up data (Node 22 or later, and Chrome or
  Edge). It fails on an API route [`mock.mjs`](tools/screenshots/mock.mjs) does
  not answer yet: add it there.
- No real IP address, passkey, API key or private tracker name in code, tests
  or screenshots. Use the documentation ranges, such as `192.0.2.0/24`.

## Security

Do not open a public issue or pull request for a vulnerability that is not
fixed in a release yet. Open a
[private security advisory](https://github.com/Kheopsian/Hydranos/security/advisories/new)
instead and, if you already have a fix, attach the patch or say so there: we
will agree on how to merge it. More in [`SECURITY.md`](SECURITY.md).
