#!/usr/bin/env bash
# Le QEMU 3D est désormais unique (Venus corrigé pour HVF + Neptune/DXMT + correctif de scanout) :
# ce script ne fait que déléguer à scripts/build-qemu-3d-d3d.sh (préfixe ~/.ferrovisor/qemu-3d-next).
exec "$(dirname "$0")/build-qemu-3d-d3d.sh" "$@"
