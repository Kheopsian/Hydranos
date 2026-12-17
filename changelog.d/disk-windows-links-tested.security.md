- On Windows, a data file reached through a junction or a link is opened only if
  its target is under the download roots, as on Linux and macOS, and the check
  is made on the file that was really opened. The Windows CI job now runs the
  tests for this and for sparse data files.
