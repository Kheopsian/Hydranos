- The release and image workflows no longer build with a write token in reach:
  the build jobs are read-only and hand their archives and image over as
  artifacts to a separate publishing job, which compiles and runs nothing.
  The Windows assembler (NASM), `cargo-llvm-cov` and `cargo-fuzz` are installed
  at a named version. The pin check now refuses an unversioned install and a
  write-token job that builds.
