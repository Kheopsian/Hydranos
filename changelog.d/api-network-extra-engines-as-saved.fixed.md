- `GET /api/network/mode` gave the interface and the port an extra engine was
  started with, not those saved since. The Network page sent them back with its
  next save, so an interface chosen for an engine could be lost before the
  restart, and the engine then left by the default route.
