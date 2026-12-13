#!/bin/sh
export PATH=/bin:/sbin:/usr/bin:/usr/sbin
script=$2
label=$3
# Only the LTP launcher can supply a checked, writable scratch volume.
if [ "$4" = /dev/vdb ] && [ -b /dev/vdb ]; then
    export LTP_DEV=/dev/vdb
fi
if [ "$0" = /bin/sh ]; then
    set -- "$0"
else
    "$0" mkdir -p /bin /sbin /usr/bin /usr/sbin /tmp || exit 1
    "$0" --install -s || exit 1
    [ -x /bin/busybox ] || "$0" ln -s "$0" /bin/busybox || exit 1
    set -- "$0" "$1"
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
