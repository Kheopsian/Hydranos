- On Linux, `hydranos-update` (even with `--check`) ran whatever file named
  `hydranos` was in `--dir`, the current folder by default, to ask its version.
  It no longer runs one that another account owns or can write to, and reports
  the installed version as unknown.
  A file that is missing is never run either. A file or folder a group other
  than root's can write to is refused too, even when that group is the
  caller's own, since it may be one that others share, like `users`.
  When it cannot ask, because of that, it stops with a message instead of
  installing again on every run, unless `--tag` names the release.
