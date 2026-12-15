#!/bin/sh
export PATH=/bin:/sbin:/usr/bin:/usr/sbin
script=$2
label=$3
# Keep the LTP helper path absolute across chdir and local to this libc.
ltp_bin=
case "$script" in
    /ltp_testcode.sh|/musl/ltp_testcode.sh|/glibc/ltp_testcode.sh)
        ltp_bin=${script%/*}/ltp/testcases/bin
        ;;
esac
# Only the LTP launcher can supply a checked, writable scratch volume.
if [ "$4" = /dev/vdb ] && [ -b /dev/vdb ]; then
    export LTP_DEV=/dev/vdb
fi
if [ "$0" = /bin/sh ]; then
    set -- "$0"
else
    "$0" mkdir -p /bin /sbin /usr/bin /usr/sbin /tmp || exit 1
    new_sh=
    if [ -n "$ltp_bin" ] && [ ! -e /bin/sh ] && [ ! -L /bin/sh ]; then
        new_sh=1
    fi
    "$0" --install -s || exit 1
    [ -x /bin/busybox ] || "$0" ln -s "$0" /bin/busybox || exit 1
    # Some BusyBox builds use hush for sh. Check the shell syntax used
    # by sourced functions before choosing ash for nested #!/bin/sh files.
    # A symlink to ash alone would still dispatch BusyBox by the name "sh".
    if [ -n "$new_sh" ] && [ -L /bin/sh ] && [ -x /bin/ash ]; then
        syntax='probe() # comment after function name
{ :; }
probe'
        if ! /bin/sh -c "$syntax" 2>/dev/null && /bin/ash -c "$syntax"; then
            # Only replace the link installed in this group's empty workspace.
            "$0" rm /bin/sh || exit 1
            printf '%s\n' '#!/bin/ash' 'exec /bin/ash "$@"' >/bin/sh || exit 1
            "$0" chmod 755 /bin/sh || exit 1
        fi
    fi
    set -- "$0" "$1"
fi
if [ -n "$ltp_bin" ] && [ -d "$ltp_bin" ]; then
    export PATH="$PATH:$ltp_bin"
    # LTP resolves resource_files relative to its own tree after chdir.
    export LTPROOT=${ltp_bin%/testcases/bin}
fi
# These historical libc wrappers call a non-executable list directly.
# Other scripts, including a disk's root basic_testcode.sh, run as supplied.
case "$script" in
    /musl/basic_testcode.sh|/glibc/basic_testcode.sh)
        if [ -f basic/run-all.sh ] && [ ! -x basic/run-all.sh ]; then
            cd basic || exit 1
            echo "#### OS COMP TEST GROUP START $label ####"
            "$@" ./run-all.sh
            status=$?
            echo "#### OS COMP TEST GROUP END $label ####"
            exit "$status"
        fi
        ;;
esac
exec "$@" "$script"
