# rTorrent for the scale comparison: Alpine's own package, nothing else.
# Pinned by the Alpine digest in compose.yml (same base as the other tools).
ARG ALPINE_IMAGE=alpine:3.21
FROM ${ALPINE_IMAGE}
RUN apk add --no-cache rtorrent su-exec ca-certificates \
 && adduser -D -u 1000 rt \
 && mkdir -p /config/session /data && chown -R rt /config /data
# The XML-RPC endpoint is SCGI on port 5000; run.py talks to it from the host.
COPY rtorrent.rc /etc/rtorrent/rtorrent.rc
COPY entrypoint.sh /usr/local/bin/entrypoint.sh
RUN chmod +x /usr/local/bin/entrypoint.sh
ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]
