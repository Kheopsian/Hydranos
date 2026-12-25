# rTorrent for the scale comparison: the latest rakshasa release, built from
# the release tarballs (Alpine's package lags far behind). Versions and
# checksums are those of the GitHub release assets.
ARG ALPINE_IMAGE=alpine:3.21

FROM ${ALPINE_IMAGE} AS build
RUN apk add --no-cache build-base linux-headers pkgconf openssl-dev zlib-dev curl-dev ncurses-dev
ADD --checksum=sha256:5afb92262207c8e47de64c54960d996c82477b44bd53b91a94fd8002d3b15c79 \
  https://github.com/rakshasa/rtorrent/releases/download/v0.16.31/libtorrent-0.16.31.tar.gz /src/libtorrent.tar.gz
ADD --checksum=sha256:77b0f5dbc7a3b34ad1cd8054607f41930604c814696b7ae2dc50486772c565fa \
  https://github.com/rakshasa/rtorrent/releases/download/v0.16.31/rtorrent-0.16.31.tar.gz /src/rtorrent.tar.gz
RUN mkdir -p /src/lt /src/rt && tar -xzf /src/libtorrent.tar.gz -C /src/lt --strip-components=1 \
 && tar -xzf /src/rtorrent.tar.gz -C /src/rt --strip-components=1
RUN cd /src/lt && ./configure --prefix=/usr/local --disable-debug CXXFLAGS="-O2" && make -j"$(nproc)" && make install
RUN cd /src/rt && PKG_CONFIG_PATH=/usr/local/lib/pkgconfig \
  ./configure --prefix=/usr/local --disable-debug --with-xmlrpc-tinyxml2 CXXFLAGS="-O2" \
 && make -j"$(nproc)" && make install && strip /usr/local/bin/rtorrent /usr/local/lib/libtorrent*.so*

FROM ${ALPINE_IMAGE}
RUN apk add --no-cache libstdc++ libgcc libssl3 libcrypto3 zlib libcurl ncurses-libs su-exec ca-certificates \
 && adduser -D -u 1000 rt \
 && mkdir -p /config/session /data && chown -R rt /config /data
COPY --from=build /usr/local/ /usr/local/
# The XML-RPC endpoint is SCGI on port 5000; run.py talks to it from the host.
COPY rtorrent.rc /etc/rtorrent/rtorrent.rc
COPY entrypoint.sh /usr/local/bin/entrypoint.sh
RUN chmod +x /usr/local/bin/entrypoint.sh
ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]
