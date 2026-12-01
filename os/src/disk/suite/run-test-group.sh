#!/bin/sh
export PATH=/bin:/sbin:/usr/bin:/usr/sbin
"$0" mkdir -p /bin /sbin /usr/bin /usr/sbin /tmp || exit 1
"$0" --install -s || exit 1
[ -x /bin/busybox ] || "$0" ln -s "$0" /bin/busybox || exit 1
if [ "$3" = basic ] && [ -f basic/run-all.sh ] && [ ! -x basic/run-all.sh ]; then
    # Some contest disks ship the actual BASIC test list with mode 0644.
    # Read that list with its shell, preserving order, cwd and executable permissions.
    cd basic || exit 1
    echo "#### OS COMP TEST GROUP START $4 ####"
    "$0" sh ./run-all.sh
    status=$?
    echo "#### OS COMP TEST GROUP END $4 ####"
    exit "$status"
fi
exec "$0" "$1" "$2"
