- A new system-mode node install (`install.sh`, root, no docker) now runs the
  daemon as the `hydranos` account in a systemd sandbox: no new privileges, a
  read-only system, no access to `/home`, a private `/tmp`, and only the
  capabilities it uses. It can write in `--dir` only; to keep downloads in
  another folder, pass `--rw-path <folder>` at install time, or add
  `ReadWritePaths=<folder>` with `systemctl edit hydranos`. An install that
  already exists is not touched: one that runs as root stays root, and one
  without a sandbox keeps its unit. To move an existing install to the
  `hydranos` account, run `install.sh --migrate-user` (the older
  `--drop-root` does the same): it checks that the account can reach the
  data folder and changes nothing else.
