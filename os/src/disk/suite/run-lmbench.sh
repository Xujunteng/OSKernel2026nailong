#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# Keep this launcher's arguments separate from LTP's bootstrap. Each
# official group starts with a fresh temporary root and its own libc.
export PATH=/bin:/sbin:/usr/bin:/usr/sbin
script=$2
if [ "$0" = /bin/sh ]; then
    set -- "$0"
else
    "$0" mkdir -p /bin /sbin /usr/bin /usr/sbin /tmp || exit 1
    fresh=
    if [ ! -e /bin/sh ] && [ ! -L /bin/sh ]; then fresh=1; fi
    "$0" --install -s || exit 1
    [ -x /bin/busybox ] || "$0" ln -s "$0" /bin/busybox || exit 1
    # Some BusyBox builds route "sh" to hush, which rejects executable
    # text without a shebang. Check the POSIX fallback on a private file.
    # An ash symlink still selects the "sh" applet by its invocation name.
    if [ -n "$fresh" ] && [ -L /bin/sh ] && [ -x /bin/ash ]; then
        probe=/tmp/sh-probe-$$
        if (set -C; printf 'exit 0\n' >"$probe") 2>/dev/null; then
            if chmod 755 "$probe" && ! /bin/sh -c "$probe" 2>/dev/null &&
               /bin/ash -c "$probe"; then
                "$0" rm /bin/sh || exit 1
                printf '%s\n' '#!/bin/ash' 'exec /bin/ash "$@"' >/bin/sh || exit 1
                chmod 755 /bin/sh || exit 1
            fi
            "$0" rm "$probe" || exit 1
        fi
    fi
    set -- "$0" "$1"
fi
# The split distribution's hello is a plain shell launcher referring
# to the original installation tree. Supply the missing install link
# to THIS disk's multicall ELF, leaving an existing tree untouched.
if [ -x ./lmbench_all ] && [ -f ./hello ]; then
    prefix=/code/lmbench_src/bin/build
    if [ ! -e "$prefix/lmbench_all" ] && [ ! -L "$prefix/lmbench_all" ]; then
        mkdir -p "$prefix" && ln -s "$PWD/lmbench_all" "$prefix/lmbench_all" || exit 1
    fi
    # lat_proc invokes execve before the script's cp. Only install
    # an interpreter for bare wrappers. Never replace an existing file.
    if [ ! -e /tmp/hello ] && [ ! -L /tmp/hello ]; then
        if [ "$(head -c 1 ./hello)" = / ]; then
            { printf '%s\n' '#!/bin/sh' && cat ./hello; } >/tmp/hello || exit 1
            chmod 755 /tmp/hello || exit 1
        else
            cp ./hello /tmp/hello || exit 1
        fi
    fi
fi
exec "$@" "$script"
