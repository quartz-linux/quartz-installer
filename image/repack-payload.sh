#!/bin/bash
# puts the current backend into an already built payload root and packs it
# again, without reinstalling the packages. for when only the backend changed.
#   installer/image/repack-payload.sh [minimal|kde]
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
top=$(cd "$here/../.." && pwd)
variant=${1:-minimal}
podman run --rm --privileged --arch amd64 -v "$top/quartz-installer":/src/installer:ro -v "$top/quartz-installer/work":/work \
    quartz-installer-build bash -euo pipefail -c "
        root=/work/roots/payload-$variant
        install -D -m 755 /src/installer/backend/quartz-install \$root/usr/local/sbin/quartz-install
        rm -f /work/out/payload-$variant.squashfs
        mksquashfs \$root /work/out/payload-$variant.squashfs -comp zstd -Xcompression-level 15 -b 1M -noappend -quiet
        ls -l /work/out/payload-$variant.squashfs"
