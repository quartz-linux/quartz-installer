#!/bin/bash
# builds the install stick image.
#   installer/image/build.sh [env] [payload] [live] [stick]     (default: all four)
# settings, from the environment:
#   PAYLOAD=minimal|kde     which system gets installed (packages-payload-*.txt)
# everything lands in installer/work/out. nothing here needs root.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
top=$(cd "$here/../.." && pwd)
work=$top/quartz-installer/work
PAYLOAD=${PAYLOAD:-minimal}
VARIANT=tui
[ $# -gt 0 ] || set -- env payload live stick
mkdir -p "$work"

in_container() {
    # --privileged is within the rootless user namespace: it's what lets the
    # script mount proc and a private binfmt_misc. only the two files needed
    # from the community checkout are passed in.
    podman run --rm --privileged --arch amd64 \
        -v "$top/quartz-installer":/src/installer:ro \
        -v "$top/quartz-support/packaging/repo":/repo:ro \
        -v "$top/../ref/hp-googlebook-linux/gentoo/usr/local/lib/googlebook/ath12k-board2.py":/ref/gentoo/usr/local/lib/googlebook/ath12k-board2.py:ro \
        -v "$top/../ref/hp-googlebook-linux/out/vbmeta.img":/ref/out/vbmeta.img:ro \
        -v "$work":/work \
        quartz-installer-build "$@"
}

for stage; do
    case "$stage" in
    env) podman build -q -t quartz-installer-build -f "$here/Containerfile" "$here" ;;
    payload) in_container /src/installer/image/rootfs.sh payload "$PAYLOAD" ;;
    live) in_container /src/installer/image/rootfs.sh live "$VARIANT" ;;
    stick) PAYLOAD=$PAYLOAD VARIANT=$VARIANT "$here/make-stick.sh" ;;
    *) echo "unknown stage $stage" >&2; exit 1 ;;
    esac
done
