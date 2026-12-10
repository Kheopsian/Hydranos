- On Linux, `hydranos-update` (even with `--check`) ran whatever file named
  `hydranos` was in `--dir`, the current folder by default, to ask its version.
  It no longer runs one that another account owns or can write to, and reports
  the installed version as unknown.
