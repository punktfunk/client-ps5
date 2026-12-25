#!/usr/bin/env bash
# Turns packaging/home_art.png (3840x2160) into the two pictures the home screen reads: pic0.dds
# behind the selected title, pic1.dds while it launches. Both hold the same picture.
#
#   scripts/home-art.sh [FOLDER]    without FOLDER it only builds the encoder
#
# The encoder is bc7enc at the revision pins.env names, built with the machine's own C++ compiler.
# It runs on macOS and Linux.
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
# shellcheck source=scripts/pins.env
source "$root/scripts/pins.env"
src="$root/.toolchains/bc7enc_rdo"
encoder="$root/.toolchains/bin/bc7enc-${BC7ENC_REV:0:12}"
if [[ ! -x $encoder ]]; then
    mkdir -p "$src" "$root/.toolchains/bin"
    git -C "$src" init --quiet
    git -C "$src" fetch --quiet --depth 1 "$BC7ENC_REPO" "$BC7ENC_REV"
    git -C "$src" checkout --quiet --detach FETCH_HEAD
    (cd "$src" && ${CXX:-c++} -std=c++14 -O2 -w -include cstdint -fno-strict-aliasing \
        test.cpp bc7enc.cpp bc7decomp.cpp bc7decomp_ref.cpp ert.cpp lodepng.cpp \
        rdo_bc_encoder.cpp rgbcx.cpp utils.cpp -o "$encoder")
fi
echo "==> $(basename "$encoder")"
[[ $# -gt 0 ]] || exit 0

mkdir -p "$1"
"$encoder" -q -g -u4 "$root/packaging/home_art.png" "$1/pic0.dds" > /dev/null
python3 - "$1/pic0.dds" "$1/pic1.dds" <<'PY'
import struct
import sys

pic0, pic1 = sys.argv[1:]
with open(pic0, "rb") as f:
    dds = bytearray(f.read())
# Height and width, DXGI_FORMAT_BC7_UNORM, and 16 bytes for each 4x4 block after the header.
if len(dds) != 148 + 3840 * 2160 or struct.unpack_from("<II", dds, 12) + struct.unpack_from("<I", dds, 128) != (2160, 3840, 98):
    sys.exit("packaging/home_art.png must be 3840x2160.")
# The encoder leaves these at 0 or unset. Titles whose art the console shows carry them: the
# flags with a mip count, depth 1, one mip, straight alpha.
for offset, value in ((8, 0xA1007), (24, 1), (28, 1), (144, 1)):
    struct.pack_into("<I", dds, offset, value)
for path in (pic0, pic1):
    with open(path, "wb") as f:
        f.write(dds)
PY
echo "==> $1/pic0.dds, pic1.dds"
