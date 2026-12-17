#!/bin/sh
# Hydranos node enrolment.
#
# Run on the machine that is to become a node. It installs Hydranos, gives it a
# freshly generated API key, starts it, and then REGISTERS ITSELF with the
# Hydranos that handed out the token.
#
# The direction is the point. The controlling Hydranos never opens a session here
# and never holds a credential for this machine, so compromising its API cannot
# become code execution on the fleet. The only authority that crosses the wire
# is a token that is single use and expires in thirty minutes.
#
#   curl -fsSL http://<hydranos>/install.sh -o hydranos-enrol.sh \
#     && echo '<sha256>  hydranos-enrol.sh' | sha256sum -c - \
#     && HYDRANOS_ENROL_TOKEN=<token> sh hydranos-enrol.sh --register-to http://<hydranos>
#
# The token can also be kept off the command line: HYDRANOS_ENROL_TOKEN=<token>
# in the environment, or --token-stdin to read it from the first line of stdin.
#
# The controller's Nodes page prints that command with the hash of the script it
# serves, so a script altered on the way is refused before it runs.
#
# The node answers over https with a certificate it makes for itself (openssl is
# needed): a key readable by its owner alone, valid for CERT_DAYS days, in
# <config folder>/tls. The script prints the SHA-256 fingerprint of that
# certificate and registers it with the node: the controller then calls the node
# with that certificate and no other. When --register-to is plain http://, the
# fingerprint travels in clear: compare the one printed here with the one the
# Nodes page shows for the node. An https:// controller address avoids the doubt.
#
# Three ways to install, picked in this order unless --user forces the last:
#   docker  docker is on the PATH: a container, config in --dir (/opt/hydranos)
#   system  root without docker: /usr/local/bin and a system unit
#   user    neither root nor docker (a seedbox account), or --user: the binary
#           in ~/.local/bin, config and data under XDG, a systemd --user unit
#
# Options that tighten the install (both off by default):
#   --harden        add sandboxing to the systemd unit (system and user modes):
#                   no new privileges, private /tmp, no realtime, no setuid files
#                   created ... nothing that restricts which directories the
#                   daemon may read or write, or which capabilities it has
#   --listen ADDR   the address the node's API binds to (default 0.0.0.0, every
#                   interface); the controller must be able to reach it
#
# Release signature (empty until the release key exists, then required):
#   --force         install a release OLDER than the one installed (the way back
#                   after a bad release; refused without it once releases are
#                   signed)
#
# A new system install runs the daemon as a `hydranos` account, in a sandbox:
# no new privileges, a read-only system (ProtectSystem=strict) with write access
# to --dir only, no access to /home, a private /tmp, and only the capabilities it
# uses (NET_ADMIN for managed WireGuard, NET_BIND_SERVICE for a port below 1024).
#   --rw-path DIR   let the daemon write in DIR as well, e.g. a download folder
#                   outside --dir (repeatable; DIR must exist). Later, the same
#                   in a drop-in: ReadWritePaths= under `systemctl edit hydranos`
# An install that already exists is not changed silently: one that runs as root
# stays root, and one that has no sandbox keeps its unit as it is, unless:
#   --migrate-user  move it to the `hydranos` account (system mode), after
#                   checking that the account can reach its data. Download
#                   folders outside --dir then have to be made writable by it.
#                   Nothing else changes: no sandbox is added (--harden does,
#                   lightly). --drop-root is the older name of this option.
set -eu

REGISTER_TO=""
# The token may come from the environment or stdin (--token-stdin) so it never
# has to sit on a command line, where any local user can read it with ps.
TOKEN="${HYDRANOS_ENROL_TOKEN:-}"
NAME="$(hostname -s 2>/dev/null || hostname)"
PORT="8199"
DIR=""
CONTAINER="hydranos"
IMAGE=""
MODE=""
HARDEN=0
DROP_ROOT=0
FORCE=0
RW_PATHS=""
LISTEN="0.0.0.0"
# How long the node's own certificate is valid: ten years. A certificate that
# expires is a node the controller can no longer reach until it is pinned again.
CERT_DAYS=3650
# The release public key (minisign, the base64 line of its .pub file).
# TODO(release signing): EMPTY until the key is created, which is a decision of
# its own. While empty, only the SHA-256 beside the archive is checked, and the
# script says so. Once filled in, an archive without a valid .minisig is
# refused, and so is a release older than the one installed (unless --force).
# HYDRANOS_RELEASE_PUBKEY replaces it, for a mirror that signs with its own key.
RELEASE_PUBKEY=""
PUBKEY="${HYDRANOS_RELEASE_PUBKEY:-$RELEASE_PUBKEY}"

while [ $# -gt 0 ]; do
    case "$1" in
        --register-to) REGISTER_TO="$2"; shift 2 ;;
        --token)       TOKEN="$2";       shift 2 ;;
        --token-stdin) IFS= read -r TOKEN || true; shift ;;
        --name)        NAME="$2";        shift 2 ;;
        --port)        PORT="$2";        shift 2 ;;
        --dir)         DIR="$2";         shift 2 ;;
        --container)   CONTAINER="$2";   shift 2 ;;
        --image)       IMAGE="$2";       shift 2 ;;
        --user)        MODE="user";      shift ;;
        --harden)      HARDEN=1;         shift ;;
        --drop-root|--migrate-user) DROP_ROOT=1; shift ;;
        --rw-path)     RW_PATHS="$RW_PATHS $2"; shift 2 ;;
        --force)       FORCE=1;          shift ;;
        --listen)      LISTEN="$2";      shift 2 ;;
        *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
done

[ -n "$REGISTER_TO" ] || { echo "--register-to is required" >&2; exit 2; }
[ -n "$TOKEN" ]       || { echo "--token (or --token-stdin, or HYDRANOS_ENROL_TOKEN) is required" >&2; exit 2; }
[ -n "$LISTEN" ]      || { echo "--listen needs an address" >&2; exit 2; }

if [ -z "$MODE" ]; then
    if command -v docker >/dev/null 2>&1; then
        MODE="docker"
    elif [ "$(id -u)" -eq 0 ]; then
        MODE="system"
    else
        # A seedbox account: no root and no docker. Before this mode the
        # script went on to write /usr/local/bin and /etc/systemd and died on
        # the first permission error, half installed.
        MODE="user"
    fi
fi

# data_dir is the path the DAEMON sees. In the container that is the mount
# point, not the host directory; everywhere else the two are the same. The
# binary install wrote "/configs" here too, a directory that does not exist
# outside the container.
case "$MODE" in
    user)
        if [ -n "$DIR" ]; then
            CFG_DIR="$DIR"
            DATA_DIR="$DIR/data"
        else
            CFG_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/hydranos"
            DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/hydranos"
        fi
        BIN="$HOME/.local/bin/hydranos"
        CONFIG_DATA_DIR="$DATA_DIR"
        ;;
    *)
        CFG_DIR="${DIR:-/opt/hydranos}"
        DATA_DIR="$CFG_DIR/data"
        BIN="/usr/local/bin/hydranos"
        if [ "$MODE" = "docker" ]; then CONFIG_DATA_DIR="/configs"; else CONFIG_DATA_DIR="$DATA_DIR"; fi
        ;;
esac
CONFIG="$CFG_DIR/default.toml"

# --harden: lines added at the end of the unit's [Service] section of an install
# that already exists (a NEW system install gets the stricter sandbox below).
# Only what costs a torrent client nothing. Left out on purpose, because they break paths
# or privileges the operator chose: ProtectHome, ProtectSystem (the downloads
# and the config live wherever --dir and the config say), an empty
# CapabilityBoundingSet (managed WireGuard needs NET_ADMIN), ProtectKernelTunables
# and ProtectKernelModules. Each string starts with a newline on purpose, so an
# empty one adds nothing to the unit.
SANDBOX_USER=""
SANDBOX_SYSTEM=""
if [ "$HARDEN" = 1 ]; then
    # A user manager cannot set up the mount or namespace sandboxes, so the user
    # unit only gets the ones that need neither.
    SANDBOX_USER="
NoNewPrivileges=yes
LockPersonality=yes
RestrictRealtime=yes
RestrictSUIDSGID=yes
SystemCallArchitectures=native"
    SANDBOX_SYSTEM="$SANDBOX_USER
PrivateTmp=yes
ProtectControlGroups=yes
ProtectKernelLogs=yes
ProtectClock=yes
ProtectHostname=yes
RestrictNamespaces=yes"
fi
# An address as it goes in a URL: an IPv6 literal gets its brackets.
LISTEN=${LISTEN#[}; LISTEN=${LISTEN%]}
url_host() { case "$1" in *:*) printf '[%s]' "$1" ;; *) printf '%s' "$1" ;; esac; }
# Where the node answers on this machine: loopback, unless --listen narrowed it.
case "$LISTEN" in
    0.0.0.0|::) HEALTH_HOST="127.0.0.1"; LISTEN_SPECIFIC="" ;;
    *) HEALTH_HOST=$(url_host "$LISTEN"); LISTEN_SPECIFIC="$LISTEN" ;;
esac

# HYDRANOS_PLAN=1 (tests): say what would be decided, then stop before anything
# is written, downloaded or needs root. HYDRANOS_PLAN_MODE picks the mode.
PLAN="${HYDRANOS_PLAN:-}"
[ -z "$PLAN" ] || MODE="${HYDRANOS_PLAN_MODE:-$MODE}"
if [ "$MODE" = "system" ] && [ "$(id -u)" -ne 0 ] && [ -z "$PLAN" ]; then
    echo "the system install needs root: rerun with sudo, or pass --user" >&2
    exit 1
fi

# System mode with systemd: which account the daemon runs as. Decided, and
# everything it needs checked, before anything is written or downloaded.
#
# A new install gets its own `hydranos` account. An install whose unit already
# names an account keeps it, and one that runs as root stays root unless
# --drop-root asks: its download folders are owned by root, and the account
# could not write them.
UNIT_FILE="${HYDRANOS_UNIT_FILE:-/etc/systemd/system/hydranos.service}"
RUN_AS=root
TAKE_OWNERSHIP=0
NEW_INSTALL=0
# The sandbox a NEW system install gets; an unit that carries this mark keeps it
# on every re-run, and a unit that does not is never given it behind its owner's back.
SANDBOX_MARK="# hydranos-sandbox: strict"
STRICT=0
if [ "$MODE" = "system" ] && command -v systemctl >/dev/null 2>&1; then
    if [ ! -f "$UNIT_FILE" ]; then
        NEW_INSTALL=1
        STRICT=1
    elif grep -qxF "$SANDBOX_MARK" "$UNIT_FILE" 2>/dev/null; then
        STRICT=1
    fi
    if [ ! -f "$UNIT_FILE" ] || [ "$DROP_ROOT" = 1 ]; then
        RUN_AS=hydranos
    else
        RUN_AS=$(sed -n 's/^User=//p' "$UNIT_FILE" | head -1)
        RUN_AS=${RUN_AS:-root}
    fi
fi
if [ "$RUN_AS" != root ]; then
    command -v runuser >/dev/null 2>&1 || { echo "runuser is needed to run the daemon as $RUN_AS" >&2; exit 1; }
    if ! id "$RUN_AS" >/dev/null 2>&1 && ! command -v useradd >/dev/null 2>&1; then
        echo "useradd is needed to create the $RUN_AS account: create it yourself, then rerun" >&2
        exit 1
    fi
    if [ "$(stat -c %U "$CFG_DIR" 2>/dev/null)" != "$RUN_AS" ]; then
        TAKE_OWNERSHIP=1
        # The whole folder changes hands, so it has to be Hydranos's own: not a
        # system folder, not somebody's home, not a folder holding other things.
        real=$(readlink -m "$CFG_DIR")
        shared=0
        case "$real" in
            /|/bin|/boot|/dev|/etc|/home|/lib|/media|/mnt|/opt|/proc|/root|/run|/sbin|/srv|/sys|/tmp|/usr|/var) shared=1 ;;
        esac
        if getent passwd | awk -F: -v d="$real" -v me="$RUN_AS" '$1 != me && $6 == d {f=1} END {exit !f}'; then
            shared=1
        fi
        if [ -d "$real" ] && [ -n "$(ls -A "$real")" ] && [ ! -f "$real/default.toml" ]; then
            shared=1
        fi
        if [ "$shared" = 1 ]; then
            echo "$CFG_DIR is not a folder of Hydranos's own, so it is not given to $RUN_AS: pass --dir with a new or empty folder" >&2
            exit 1
        fi
    fi
fi

# --migrate-user: the account must be able to reach the data the daemon already
# has. What is under --dir is handed over; anything else must already be its.
if [ "$MODE" = "system" ] && [ "$DROP_ROOT" = 1 ] && [ "$NEW_INSTALL" = 0 ] && [ -f "$CONFIG" ]; then
    cfg_data=$(sed -n 's/^data_dir[[:space:]]*=[[:space:]]*"\(.*\)"[[:space:]]*$/\1/p' "$CONFIG" | head -1)
    if [ -n "$cfg_data" ]; then
        real_cfg=$(readlink -m "$CFG_DIR"); real_data=$(readlink -m "$cfg_data")
        case "$real_data/" in
            "$real_cfg"/*) ;;
            *)
                if id "$RUN_AS" >/dev/null 2>&1 && command -v runuser >/dev/null 2>&1; then
                    runuser -u "$RUN_AS" -- test -w "$real_data" || {
                        echo "$RUN_AS cannot write $real_data (the data_dir of $CONFIG, outside $CFG_DIR): make it writable by that account first (chown -R $RUN_AS: $real_data), then rerun. Nothing was changed" >&2
                        exit 1
                    }
                else
                    echo "the data_dir of $CONFIG ($real_data) is outside $CFG_DIR, so it would stay root's and $RUN_AS could not write it: chown it to $RUN_AS once the account exists, or keep the data under $CFG_DIR, then rerun. Nothing was changed" >&2
                    exit 1
                fi
                ;;
        esac
    fi
fi

# The sandbox of a new install: the system read-only, writes only where the
# daemon keeps its config, data and log (and the folders --rw-path names).
SANDBOX_STRICT=""
if [ "$STRICT" = 1 ] && [ "$RUN_AS" != root ]; then
    rw="$CFG_DIR"
    for d in $RW_PATHS; do
        [ -d "$d" ] || { echo "--rw-path $d: no such folder" >&2; exit 2; }
        case " $rw " in *" $d "*) ;; *) rw="$rw $d" ;; esac
    done
    # A re-run keeps the folders the unit already lets the daemon write: a
    # re-enrolment or an update that does not repeat --rw-path must not turn a
    # download folder read-only behind its owner's back.
    if [ "$NEW_INSTALL" = 0 ] && [ -f "$UNIT_FILE" ]; then
        for d in $(sed -n 's/^ReadWritePaths=//p' "$UNIT_FILE" | head -1); do
            case " $rw " in
                *" $d "*) ;;
                *)
                    rw="$rw $d"
                    RW_PATHS="$RW_PATHS $d"
                    echo "==> kept from the unit: the daemon can still write $d" >&2
                    ;;
            esac
        done
    fi
    # Under /home a ProtectHome=yes would hide the folder itself. A folder is
    # judged by where it really is: a link to /home is under /home.
    real_paths="$(readlink -m "$CFG_DIR")"
    for d in $RW_PATHS; do real_paths="$real_paths $(readlink -m "$d")"; done
    case "$real_paths" in
        /home/*|/root*|/run/user/*|*" /home/"*|*" /root"*) home_mode=read-only ;;
        *) home_mode=yes ;;
    esac
    SANDBOX_STRICT="
$SANDBOX_MARK
NoNewPrivileges=yes
ProtectSystem=strict
ReadWritePaths=$rw
ProtectHome=$home_mode
PrivateTmp=yes
ProtectControlGroups=yes
ProtectKernelLogs=yes
ProtectClock=yes
ProtectHostname=yes
RestrictNamespaces=yes
RestrictRealtime=yes
RestrictSUIDSGID=yes
LockPersonality=yes
SystemCallArchitectures=native
CapabilityBoundingSet=CAP_NET_ADMIN CAP_NET_BIND_SERVICE"
    SANDBOX_SYSTEM="$SANDBOX_STRICT"
    if [ "$NEW_INSTALL" = 1 ]; then
        echo "==> new install: the daemon runs as $RUN_AS in a sandbox that can write only $rw" >&2
        echo "==> a download folder elsewhere needs --rw-path <folder>, or ReadWritePaths= in a systemd drop-in" >&2
    fi
elif [ "$MODE" = "system" ] && [ "$NEW_INSTALL" = 0 ] && [ -z "$SANDBOX_SYSTEM" ]; then
    echo "==> this install keeps its unit's sandboxing as it is (none added); --harden adds a light set" >&2
fi

if [ -n "$PLAN" ]; then
    sandbox=none
    [ -z "$SANDBOX_SYSTEM" ] || sandbox=light
    [ -z "$SANDBOX_STRICT" ] || sandbox=strict
    echo "plan: mode=$MODE new=$NEW_INSTALL run_as=$RUN_AS sandbox=$sandbox take_ownership=$TAKE_OWNERSHIP"
    printf '%s\n' "$SANDBOX_SYSTEM"
    exit 0
fi

# The address the CONTROLLER will use to reach this node. Taken from the route
# to the controller itself rather than from `hostname -I`: a machine with a
# tunnel and a LAN link has several addresses, and only one of them is the one
# the controller can come back on.
controller_host=$(echo "$REGISTER_TO" | sed -e 's|^[a-z]*://||' -e 's|[:/].*$||')
SELF_IP=$(ip route get "$(getent hosts "$controller_host" | awk '{print $1; exit}' || echo "$controller_host")" 2>/dev/null \
          | awk '{for (i=1;i<=NF;i++) if ($i=="src") {print $(i+1); exit}}')
[ -n "${SELF_IP:-}" ] || { echo "cannot work out which address to publish; pass --name and edit the node afterwards" >&2; exit 1; }
# --listen with a precise address: the node answers there and nowhere else, so
# that is the address the controller is told, not the route's source address.
[ -z "$LISTEN_SPECIFIC" ] || SELF_IP="$LISTEN_SPECIFIC"
SELF_URL_HOST=$(url_host "$SELF_IP")

API_KEY=$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')

# The node runs the controller's version, not whatever :latest is today: a
# re-run months later must not upgrade one node of the fleet behind the
# operator's back. HYDRANOS_VERSION_PIN overrides it.
CTRL_VER=$(curl -fsS -m 10 "$REGISTER_TO/health" 2>/dev/null | sed -n 's/.*"version": *"\([^"]*\)".*/\1/p' | head -1)
VER="${HYDRANOS_VERSION_PIN:-${CTRL_VER:+v$CTRL_VER}}"
# The version is spliced into download URLs and an image tag, and /health is
# plain HTTP: only a dotted number (optionally prefixed with v) is accepted, so
# a value can never carry a path segment, a query or a second URL.
if [ -n "$VER" ]; then
    case "$VER" in
        *[!v0-9.]*) ver_ok=no ;;
        *) printf '%s\n' "$VER" | grep -Eq '^v?[0-9]+(\.[0-9]+)*$' && ver_ok=yes || ver_ok=no ;;
    esac
    if [ "$ver_ok" != yes ]; then
        echo "the version \"$VER\" is not a plain version number (expected e.g. v4.5.3) -- refusing to build a download URL from it" >&2
        exit 1
    fi
fi

command -v openssl >/dev/null 2>&1 || {
    echo "openssl is needed to give the node an https certificate: install it (e.g. apt install openssl), then run the command again. Nothing was changed" >&2
    exit 1
}

echo "==> node   : $NAME"
echo "==> address: $SELF_URL_HOST:$PORT"
echo "==> mode   : $MODE"
echo "==> config : $CONFIG"
echo "==> data   : $DATA_DIR"

# On a re-run the folder may belong to the daemon's account. Root then touches
# nothing in it by name: a link planted there would be followed with root's
# rights. $AS runs the command as the owner instead.
AS=""
if [ "$MODE" = "system" ] && [ "$(id -u)" -eq 0 ] && [ -d "$CFG_DIR" ]; then
    owner=$(stat -c %U "$CFG_DIR")
    if [ "$owner" != root ] && id "$owner" >/dev/null 2>&1 && command -v runuser >/dev/null 2>&1; then
        AS="runuser -u $owner --"
    fi
fi
# The folder's owner is not always the config's: an older install left it
# root's, in a folder of another account. Working as that account would then
# read nothing and replace the file with an empty one.
if [ -n "$AS" ] && { [ -e "$CONFIG" ] || [ -L "$CONFIG" ]; }; then
    if ! { $AS test -r "$CONFIG" && $AS test -w "$CONFIG"; }; then
        echo "$owner owns $CFG_DIR but cannot read and write $CONFIG: give it the file (chown $owner: $CONFIG), then rerun" >&2
        exit 1
    fi
fi
$AS mkdir -p "$CFG_DIR" "$DATA_DIR"

# The node's certificate. A config that already names one (tls_cert) keeps it;
# otherwise a self-signed one is made once and kept across re-runs, its key
# readable by the owner alone. No silent fall back to http: without a
# certificate the script stops.
TLS_DIR="$CFG_DIR/tls"
if [ "$MODE" = "docker" ]; then TLS_DIR_IN="/configs/tls"; else TLS_DIR_IN="$TLS_DIR"; fi
CERT_FILE="$TLS_DIR/cert.pem"
TLS_IN_CONFIG=0
if [ -f "$CONFIG" ]; then
    cfg_cert=$($AS sed -n 's/^tls_cert[[:space:]]*=[[:space:]]*"\(.*\)"[[:space:]]*$/\1/p' "$CONFIG" | head -1)
    if [ -n "$cfg_cert" ]; then
        TLS_IN_CONFIG=1
        # In a container the config names the path as the container sees it.
        if [ "$MODE" = "docker" ]; then cfg_cert="$CFG_DIR/${cfg_cert#/configs/}"; fi
        CERT_FILE="$cfg_cert"
    fi
fi
if [ "$TLS_IN_CONFIG" = 0 ] && ! { $AS test -s "$TLS_DIR/cert.pem" && $AS test -s "$TLS_DIR/key.pem"; }; then
    echo "==> making the node's certificate (valid $CERT_DAYS days)"
    # shellcheck disable=SC2016  # $1 and $2 belong to the inner shell
    $AS sh -c 'umask 077; mkdir -p "$1"
        openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
            -keyout "$1/key.pem" -out "$1/cert.pem" -days "$2" -subj "/CN=hydranos-node" >/dev/null 2>&1' \
        sh "$TLS_DIR" "$CERT_DAYS" || {
        echo "openssl could not make the node's certificate: nothing was registered. Fix openssl, or set tls_cert and tls_key in $CONFIG, then run the command again" >&2
        exit 1
    }
    $AS chmod 600 "$TLS_DIR/key.pem"
fi
# SHA-256 of the DER certificate: what the controller pins, and what a browser
# or `openssl x509 -fingerprint -sha256` shows.
FINGERPRINT=$($AS openssl x509 -in "$CERT_FILE" -outform DER 2>/dev/null | openssl dgst -sha256 -r 2>/dev/null | cut -d' ' -f1 | tr 'A-F' 'a-f') || FINGERPRINT=""
printf '%s\n' "$FINGERPRINT" | grep -Eq '^[0-9a-f]{64}$' || {
    echo "could not read the fingerprint of the certificate $CERT_FILE: nothing was registered" >&2
    exit 1
}
echo "==> certificate fingerprint (SHA-256): $FINGERPRINT"

if ! $AS test -f "$CONFIG"; then
    # Created owner-only rather than chmod-ed afterwards: the key in here is the
    # node's whole authority, and it must never sit readable by other accounts,
    # even for an instant.
    # The umask is set in the shell that writes: runuser's PAM may reset it.
    # shellcheck disable=SC2016  # $1 belongs to the inner shell
    $AS sh -c 'umask 077; cat > "$1"' sh "$CONFIG" <<TOML
[daemon]
api_host = "$LISTEN"
api_port = $PORT
api_key = "$API_KEY"
data_dir = "$CONFIG_DATA_DIR"
enrolled = true
tls_cert = "$TLS_DIR_IN/cert.pem"
tls_key = "$TLS_DIR_IN/key.pem"

[race]
listen_port = 16371
enable_ipv6 = true

[hoard]
listen_port = 16372
enable_ipv6 = true
TOML
else
    # An existing install keeps its key: re-running enrolment must not lock the
    # operator out of a node they already had.
    # Not piped straight into cut: the pipeline would hide a failed read.
    key_line=$($AS grep -m1 '^api_key' "$CONFIG") || key_line=""
    API_KEY=$(printf '%s
' "$key_line" | cut -s -d'"' -f2)
    [ -n "$API_KEY" ] || { echo "no api_key could be read from $CONFIG: nothing changed" >&2; exit 1; }
    echo "==> keeping the existing config and key"
    # An enrolled node is driven by its controller: mark it so its first-run
    # setup is closed. Added once, in [daemon]; no password is set.
    if ! $AS grep -q '^enrolled[[:space:]]*=' "$CONFIG"; then
        # shellcheck disable=SC2016  # $1 belongs to the inner shell
        $AS sh -c 'set -e; umask 077
        if grep -q "^\[daemon\]" "$1"; then
            awk "{print} /^\[daemon\]/ && !d {print \"enrolled = true\"; d=1}" "$1" > "$1.new"
        else
            { cat "$1"; printf "\n[daemon]\nenrolled = true\n"; } > "$1.new"
        fi' sh "$CONFIG"
        # The file replaces the original: give it the original's owner (the
        # daemon may run as another user than this script) and mode.
        $AS chown --reference="$CONFIG" "$CONFIG.new" 2>/dev/null || true
        $AS chmod --reference="$CONFIG" "$CONFIG.new" 2>/dev/null || true
        $AS mv "$CONFIG.new" "$CONFIG"
    fi
    # An install made before nodes spoke https: its API starts answering https
    # with the certificate above, once the unit or container is restarted below.
    if [ "$TLS_IN_CONFIG" = 0 ]; then
        # shellcheck disable=SC2016  # $1, $2 and $3 belong to the inner shell
        $AS sh -c 'set -e; umask 077
        if grep -q "^\[daemon\]" "$1"; then
            awk -v c="tls_cert = \"$2/cert.pem\"" -v k="tls_key = \"$2/key.pem\"" "{print} /^\[daemon\]/ && !d {print c; print k; d=1}" "$1" > "$1.new"
        else
            { cat "$1"; printf "\n[daemon]\ntls_cert = \"%s/cert.pem\"\ntls_key = \"%s/key.pem\"\n" "$2" "$2"; } > "$1.new"
        fi' sh "$CONFIG" "$TLS_DIR_IN"
        $AS chown --reference="$CONFIG" "$CONFIG.new" 2>/dev/null || true
        $AS chmod --reference="$CONFIG" "$CONFIG.new" 2>/dev/null || true
        $AS mv "$CONFIG.new" "$CONFIG"
    fi
fi
# Every mode, an older config included: the system and docker installs used to
# leave it at the umask's 0644.
$AS chmod 600 "$CONFIG"

# Version of the hydranos installed at $BIN, asked of the binary itself, and
# only if nobody but root and this account could have written it.
installed_version() {
    [ -x "$BIN" ] || return 0
    owner=$(stat -c %u "$BIN" 2>/dev/null) || return 0
    perm=$(stat -c %a "$BIN" 2>/dev/null) || return 0
    case "$owner" in 0|"$(id -u)") ;; *) return 0 ;; esac
    case "${perm#"${perm%??}"}" in *[2367]*) return 0 ;; esac
    "$BIN" --version 2>/dev/null | awk 'NR==1 {print $2}'
}

# version_lt A B: A is an older release than B (dotted numbers, a -suffix
# comes before the release it precedes).
version_lt() {
    awk -v a="$1" -v b="$2" 'function parse(v, o,   n, p, i) {
        sub(/^v/, "", v); o["pre"] = ""
        if (index(v, "-")) { o["pre"] = substr(v, index(v, "-") + 1); v = substr(v, 1, index(v, "-") - 1) }
        n = split(v, p, "."); o["n"] = n; for (i = 1; i <= n; i++) o[i] = p[i] + 0
    }
    BEGIN {
        parse(a, x); parse(b, y); m = (x["n"] > y["n"]) ? x["n"] : y["n"]
        for (i = 1; i <= m; i++) { xi = (i in x) ? x[i] : 0; yi = (i in y) ? y[i] : 0
            if (xi < yi) exit 0; if (xi > yi) exit 1 }
        if (x["pre"] != "" && y["pre"] == "") exit 0
        exit 1 }'
}

# A release older than the installed one is refused unless --force. Only with a
# release key: without one the script behaves as it always has.
refuse_rollback() {
    [ -n "$PUBKEY" ] && [ "$FORCE" != 1 ] || return 0
    have=$(installed_version)
    [ -n "$have" ] || return 0
    if version_lt "$1" "$have"; then
        echo "$1 is older than the installed $have -- refusing to go back. To return to it on purpose (after a bad release), rerun with --force" >&2
        return 1
    fi
}

# The signature beside the archive, checked with minisign against the release
# key. Its signed comment must name THIS release and THIS file: an older
# genuine archive served under a newer name does not pass.
verify_signature() { # <archive url> <archive file>
    if ! command -v minisign >/dev/null 2>&1; then
        echo "minisign is needed to verify the release signature: install it (apt install minisign) and rerun" >&2
        return 1
    fi
    sigf="$2.minisig"
    if ! curl -fsSL "$1.minisig" -o "$sigf" 2>/dev/null; then
        echo "no signature published beside $1 -- refusing to install an unsigned release" >&2
        return 1
    fi
    out=$(minisign -V -P "$PUBKEY" -m "$2" -x "$sigf" 2>&1) || {
        echo "the signature of $1 does not verify -- nothing installed" >&2
        return 1
    }
    want="hydranos $VER $(basename "$1")"
    got=$(printf '%s\n' "$out" | sed -n 's/^Trusted comment: //p' | head -1)
    if [ "$got" != "$want" ]; then
        echo "the signature is for \"$got\", not \"$want\" -- nothing installed" >&2
        return 1
    fi
    echo "==> signature ok" >&2
}

# Download the release binary into a temporary directory and print its path.
fetch_binary() {
    # The names the release publishes: hydranos-<tag>-linux-amd64.tar.gz.
    # 4.3 asked for x86_64-unknown-linux-musl, which no release has.
    case "$(uname -m)" in
        x86_64|amd64)  ARCH="amd64" ;;
        aarch64|arm64) ARCH="arm64" ;;
        *) echo "unsupported architecture: $(uname -m)" >&2; exit 1 ;;
    esac
    # The release tarballs are built against musl, so the binary carries its own
    # libc: nothing to install and nothing to match against the host distro.
    # ⚠ The asset name carries the version, so "latest/download/<name>" cannot
    # be spelled without knowing it. This asked for hydranos-$ARCH.tar.gz,
    # which no release has ever published: the binary install path answered
    # 404 from the day it was written. The tag comes from the API first.
    [ -n "$VER" ] || VER="$(curl -fsSL https://api.github.com/repos/Kheopsian/Hydranos/releases/latest | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -1)"
    [ -n "$VER" ] || { echo "could not resolve the latest release tag" >&2; exit 1; }
    refuse_rollback "$VER" || exit 1
    # HYDRANOS_RELEASE_BASE points at a mirror of the release downloads.
    URL="${HYDRANOS_RELEASE_BASE:-https://github.com/Kheopsian/Hydranos/releases/download}/$VER/hydranos-$VER-linux-$ARCH.tar.gz"
    echo "==> fetching $URL" >&2
    tmp=$(mktemp -d)
    if ! curl -fsSL "$URL" -o "$tmp/hydranos.tar.gz"; then
        echo "could not download the release tarball" >&2
        rm -rf "$tmp"; exit 1
    fi
    # Every release publishes <archive>.sha256 beside the archive (the format of
    # sha256sum). Nothing is unpacked unless the two agree.
    want=$(curl -fsSL "$URL.sha256" 2>/dev/null | awk '{print $1; exit}' | tr 'A-F' 'a-f')
    got=$(sha256sum "$tmp/hydranos.tar.gz" | awk '{print $1}')
    if [ -z "$want" ]; then
        echo "no checksum published beside $URL -- refusing to install unverified bytes" >&2
        rm -rf "$tmp"; exit 1
    fi
    if [ "$want" != "$got" ]; then
        echo "checksum mismatch for $URL -- nothing installed" >&2
        echo "  expected $want" >&2
        echo "  got      $got" >&2
        rm -rf "$tmp"; exit 1
    fi
    echo "==> sha256 ok" >&2
    if [ -n "$PUBKEY" ]; then
        verify_signature "$URL" "$tmp/hydranos.tar.gz" || { rm -rf "$tmp"; exit 1; }
    else
        echo "warning: no release signing key in this script: the checksum proves the archive arrived intact, not who published it" >&2
    fi
    tar -xzf "$tmp/hydranos.tar.gz" -C "$tmp"
    bin=$(find "$tmp" -maxdepth 2 -type f -name hydranos | head -1)
    [ -n "$bin" ] || { echo "no hydranos binary inside the tarball" >&2; rm -rf "$tmp"; exit 1; }
    # Moved to the top of the temporary directory so place_binary can remove
    # all of it from the path alone: this runs in a subshell, and nothing it
    # sets survives it.
    mv "$bin" "$tmp/.hydranos"
    echo "$tmp/.hydranos"
}

# Put the downloaded binary in place. Renamed over the old one rather than
# written into it: a running daemon keeps its inode, where writing into the
# file would fail with "text file busy".
place_binary() {
    mkdir -p "$(dirname "$BIN")"
    install -m 0755 "$1" "$BIN.new"
    mv -f "$BIN.new" "$BIN"
    rm -rf "$(dirname "$1")"
}

case "$MODE" in
docker)
    echo "==> installing with docker"
    [ -n "$IMAGE" ] || IMAGE="ghcr.io/kheopsian/hydranos:${VER:-latest}"
    echo "==> image  : $IMAGE"
    # Only a container this script made is replaced. 4.3 ran `docker rm -f
    # hydranos` whatever it was -- on the controller's own machine, that was
    # the controller.
    if docker ps -aq -f "name=^${CONTAINER}\$" | grep -q .; then
        if [ "$(docker inspect -f '{{index .Config.Labels "io.hydranos.enrolled"}}' "$CONTAINER" 2>/dev/null)" = "true" ]; then
            docker rm -f "$CONTAINER" >/dev/null
        else
            echo "a container named $CONTAINER already exists and was not made by this script;" >&2
            echo "pass --container <another-name>, or remove it yourself" >&2
            exit 1
        fi
    fi
    # --stop-timeout: docker's default is 10 s, and the shutdown flush is
    # allowed HYDRANOS_STOP_TIMEOUT (120 s) after up to 5 s of departures.
    docker run -d --name "$CONTAINER" --label io.hydranos.enrolled=true --restart unless-stopped --network host \
        --stop-timeout 150 \
        -v "$CFG_DIR:/configs" -v "$DATA_DIR:/data" \
        "$IMAGE" --config /configs/default.toml >/dev/null
    LOGS_HINT="docker logs $CONTAINER"
    ;;

system)
    echo "==> docker not found, installing the static binary"
    # The account comes first: if it cannot be used, nothing is replaced.
    if command -v systemctl >/dev/null 2>&1; then
        # The daemon runs as its own account, not root: whoever gets hold of its
        # API key must not own the host. The binary stays root's.
        ACCOUNT_LINES=""
        if [ "$RUN_AS" != root ]; then
            if ! id "$RUN_AS" >/dev/null 2>&1; then
                useradd --system --user-group --home-dir "$DATA_DIR" --no-create-home --shell /usr/sbin/nologin "$RUN_AS"
            fi
            if [ "$TAKE_OWNERSHIP" = 1 ]; then
                chown -R "$RUN_AS:" "$CFG_DIR"
            fi
            if ! runuser -u "$RUN_AS" -- test -w "$CFG_DIR"; then
                echo "$RUN_AS cannot reach $CFG_DIR (a parent folder is closed to it): pass another --dir" >&2
                exit 1
            fi
            # Managed WireGuard needs NET_ADMIN, and a port below 1024 needs
            # NET_BIND_SERVICE; nothing else of root's is kept.
            ACCOUNT_LINES="
User=$RUN_AS
AmbientCapabilities=CAP_NET_ADMIN CAP_NET_BIND_SERVICE"
            if [ "$DROP_ROOT" = 1 ]; then
                echo "!! the daemon now runs as $RUN_AS: every download folder outside $CFG_DIR" >&2
                echo "!! must be made writable by that account, e.g. chown -R $RUN_AS: <folder>" >&2
            fi
        else
            echo "==> this install runs as root and stays so; rerun with --drop-root to move it to a hydranos account"
        fi
    fi
    # Assigned first: a failed download then stops the script under set -e,
    # where inside an argument its exit status would be lost.
    new_bin=$(fetch_binary)
    place_binary "$new_bin"
    if command -v systemctl >/dev/null 2>&1; then
        cat > "$UNIT_FILE" <<UNIT
[Unit]
Description=Hydranos torrent daemon
After=network-online.target
Wants=network-online.target

[Service]${ACCOUNT_LINES}
ExecStart=$BIN --config $CONFIG
Restart=always
RestartSec=5
# Above HYDRANOS_STOP_TIMEOUT (120 s) plus 5 s of departures; systemd's
# default of 90 s killed the resume flush midway.
TimeoutStopSec=150
LimitNOFILE=1000000${SANDBOX_SYSTEM}

[Install]
WantedBy=multi-user.target
UNIT
        systemctl daemon-reload
        # enable, then restart: `enable --now` leaves an already running
        # daemon alone, so a re-run kept serving the binary it just replaced.
        systemctl enable hydranos >/dev/null 2>&1 || echo "warning: could not enable hydranos at boot" >&2
        systemctl restart hydranos
        LOGS_HINT="journalctl -u hydranos"
    else
        # No init system to hand it to. Saying so beats leaving a binary on disk
        # that the operator believes is running.
        echo "no systemd here: start it yourself with" >&2
        echo "  $BIN --config $CONFIG" >&2
        exit 1
    fi
    ;;

user)
    echo "==> installing for $(id -un) alone, in its home directory"
    new_bin=$(fetch_binary)
    UNIT_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
    # `show-environment` answers only when this login has a user manager to
    # talk to. An ssh session without pam_systemd, or `su` to the account, has
    # none even on a systemd host, and every `systemctl --user` then fails.
    if command -v systemctl >/dev/null 2>&1 && systemctl --user show-environment >/dev/null 2>&1; then
        place_binary "$new_bin"
        mkdir -p "$UNIT_DIR"
        # ⚠ No LimitNOFILE: a user manager cannot raise the hard limit, and a
        # value above it fails the unit with 205/LIMITS before the daemon even
        # runs. The shell lifts the soft limit to the hard one instead, which
        # needs no privilege. `$$` is systemd's escape for a literal `$`.
        cat > "$UNIT_DIR/hydranos.service" <<UNIT
[Unit]
Description=Hydranos torrent daemon
After=network-online.target

[Service]
ExecStart=/bin/sh -c 'ulimit -n "\$\$(ulimit -Hn)" 2>/dev/null; exec "$BIN" --config "$CONFIG"'
Restart=always
RestartSec=5
# Above HYDRANOS_STOP_TIMEOUT (120 s) plus 5 s of departures.
TimeoutStopSec=150${SANDBOX_USER}

[Install]
WantedBy=default.target
UNIT
        systemctl --user daemon-reload
        # enable, then restart, for the same reason as the system unit.
        systemctl --user enable hydranos >/dev/null 2>&1 || echo "warning: could not enable hydranos at login" >&2
        systemctl --user restart hydranos
        LOGS_HINT="journalctl --user -u hydranos"
        # Without lingering the user manager, and the node with it, stops at
        # the last logout and does not come back at boot. Enabling it for
        # oneself is allowed on some hosts and refused on others.
        me=$(id -un)
        if [ "$(loginctl show-user "$me" -p Linger --value 2>/dev/null)" != "yes" ]; then
            loginctl --no-ask-password enable-linger "$me" >/dev/null 2>&1 || true
            if [ "$(loginctl show-user "$me" -p Linger --value 2>/dev/null)" != "yes" ]; then
                echo "" >&2
                echo "!! lingering is off for $me: the node stops when you log out and stays down after a reboot." >&2
                echo "!! ask your host to run:  loginctl enable-linger $me" >&2
                echo "" >&2
            fi
        fi
    else
        # No user manager. Start it by hand so the enrolment below still has a
        # node to register, and say plainly that nothing will bring it back.
        PIDFILE="$DATA_DIR/hydranos.pid"
        # /proc names the binary by its resolved path: a home behind a symlink
        # would otherwise never match and the old node would keep the port.
        bin_real=$(readlink -f "$BIN" 2>/dev/null || echo "$BIN")
        if [ -f "$PIDFILE" ]; then
            old=$(cat "$PIDFILE")
            # Only a pid that is still this binary: after a reboot the number
            # can belong to anything. "(deleted)" is how /proc names a binary
            # that a previous run has since renamed over.
            case "$(readlink "/proc/$old/exe" 2>/dev/null)" in
                "$bin_real"|"$bin_real (deleted)")
                    echo "==> stopping the running node (pid $old)"
                    kill "$old" 2>/dev/null || true
                    i=0
                    while kill -0 "$old" 2>/dev/null && [ $i -lt 150 ]; do i=$((i + 1)); sleep 1; done
                    if kill -0 "$old" 2>/dev/null; then
                        echo "the running node (pid $old) did not stop; stop it and re-run" >&2
                        exit 1
                    fi
                    ;;
            esac
        fi
        place_binary "$new_bin"
        (
            # shellcheck disable=SC3045 # dash, bash and busybox all have -n/-H; a shell without them just keeps its limit
            ulimit -n "$(ulimit -Hn)" 2>/dev/null || true
            exec nohup "$BIN" --config "$CONFIG" </dev/null >/dev/null 2>>"$DATA_DIR/hydranos.stderr"
        ) &
        echo $! > "$PIDFILE"
        LOGS_HINT="$CFG_DIR/hydranos.log and $DATA_DIR/hydranos.stderr"
        echo "" >&2
        echo "!! no systemd user session here: the node is running now, but nothing restarts it." >&2
        echo "!! after a reboot or a crash, start it again with:" >&2
        # shellcheck disable=SC2016 # the $(...) is for the operator's shell, not this one
        printf '!!   (ulimit -n "$(ulimit -Hn)"; nohup %s --config %s </dev/null >/dev/null 2>&1 &)\n' "$BIN" "$CONFIG" >&2
        echo "!! or ask your host to enable a user session for you, then re-run this script:" >&2
        echo "!!   loginctl enable-linger $(id -un)" >&2
        echo "" >&2
    fi
    ;;
esac

echo "==> waiting for the node to answer"
i=0
while [ $i -lt 60 ]; do
    # The port opens while the catalogue still loads, and /health then says
    # "starting": the controller would be handed a node that answers 503.
    # -k: the node's own certificate is not signed by anyone this machine
    # knows; the controller pins it by the fingerprint above.
    h=$(curl -fsSk -m 2 "https://$HEALTH_HOST:$PORT/health" 2>/dev/null) && \
        ! printf '%s' "$h" | grep -q '"status": *"starting"' && break
    i=$((i + 1)); sleep 1
done
[ $i -lt 60 ] || { echo "the node did not come up; look at: $LOGS_HINT" >&2; exit 1; }

echo "==> registering with $REGISTER_TO"
case "$REGISTER_TO" in
    https://*) ;;
    *)
        echo "!! $REGISTER_TO is plain http://: the fingerprint below travels in clear, and a machine on the path could swap it." >&2
        echo "!! Once registered, check that the Nodes page shows exactly this fingerprint for $NAME:" >&2
        echo "!!   $FINGERPRINT" >&2
        ;;
esac
# The body (token and the node's key) goes to curl on stdin, never as an
# argument: arguments are visible to every local user in the process table.
# The answer is kept (not -f): a refusal says why, and the reason is shown.
REPLY=$(mktemp)
trap 'rm -f "$REPLY"' EXIT
CODE=$(printf '{"token":"%s","name":"%s","url":"https://%s:%s","api_key":"%s","fingerprint":"%s"}' \
        "$TOKEN" "$NAME" "$SELF_URL_HOST" "$PORT" "$API_KEY" "$FINGERPRINT" |
   curl -sS -m 15 -o "$REPLY" -w '%{http_code}' -H 'Content-Type: application/json' --data-binary @- \
     "$REGISTER_TO/api/nodes/register") || CODE=000
case "$CODE" in
    2??)
        RECORDED=$(sed -n 's/.*"fingerprint" *: *"\([^"]*\)".*/\1/p' "$REPLY" | head -1)
        echo ""
        if [ -n "$RECORDED" ] && [ "$RECORDED" != "$FINGERPRINT" ]; then
            echo "the controller recorded the fingerprint $RECORDED, not $FINGERPRINT: do not trust this node until they match (remove it on the Nodes page and run the command again)" >&2
            exit 1
        fi
        echo "==> done. The node is in the fleet, pinned to the certificate $FINGERPRINT"
        ;;
    *)
        REASON=$(sed -n 's/.*"error" *: *"\([^"]*\)".*/\1/p' "$REPLY" | head -1)
        echo "" >&2
        echo "the node is installed and running, but registering failed (HTTP $CODE): ${REASON:-no reason given}" >&2
        echo "fix what the reason says, then declare it on the Nodes page (url https://$SELF_URL_HOST:$PORT, certificate fingerprint $FINGERPRINT, the key is in $CONFIG), or run the command again with a new token" >&2
        exit 1
        ;;
esac
