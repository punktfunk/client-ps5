#!/usr/bin/env bash
# Regenerates assets/vd2-bench/slices-{8,16,32}.h265, the clips the probe's vd2-bench decodes.
#
#   scripts/vd2-bench-clips.sh        needs ffmpeg, cmake and ninja
#
# One keyframe, then 27 P pictures at 3840x2160 with one reference: the QP falls and rises again,
# so the pictures run from about 40 to 700 KB and neighbours stay close in size. The content is
# noise all over, so a picture's slices are near equal, on 32-pixel CTUs, as NVENC codes.
# x265 ties slices to WPP, whose entry point per row would let a decoder spread any clip over its
# cores. A host sends plain slices, so the patch writes each slice as one CABAC run, without WPP.
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
out="$root/assets/vd2-bench"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
mkdir -p "$out"

curl -fsSL -o "$work/x265.tar.gz" https://bitbucket.org/multicoreware/x265_git/downloads/x265_4.2.tar.gz
echo "40b1ea0453e0309f0eba934e0ddf533f8f6295966679e8894e8f1c1c8d5e1210  $work/x265.tar.gz" | shasum -a 256 -c - > /dev/null
tar xf "$work/x265.tar.gz" -C "$work"
patch -d "$work/x265_4.2" -p1 --quiet <<'PATCH'
--- a/source/encoder/encoder.cpp
+++ a/source/encoder/encoder.cpp
@@ -3770,5 +3770,5 @@
     pps->deblockingFilterTcOffsetDiv2 = m_param->deblockingFilterTCOffset;
 
-    pps->bEntropyCodingSyncEnabled = m_param->bEnableWavefront;
+    pps->bEntropyCodingSyncEnabled = false;
 
     pps->numRefIdxDefault[0] = 1 + !!m_param->bEnableSCC;;
--- a/source/encoder/frameencoder.cpp
+++ a/source/encoder/frameencoder.cpp
@@ -1418,5 +1418,4 @@
     const uint32_t widthInLCUs = slice->m_sps->numCuInWidth;
     const uint32_t lastCUAddr = (slice->m_endCUAddr + m_param->num4x4Partitions - 1) / m_param->num4x4Partitions;
-    const uint32_t numSubstreams = m_param->bEnableWavefront ? slice->m_sps->numCuInHeight : 1;
 
     SAOParam* saoParam = slice->m_sps->bUseSAO && slice->m_bUseSao ? m_frame[layer]->m_encData->m_saoParam : NULL;
@@ -1425,15 +1424,9 @@
         uint32_t col = cuAddr % widthInLCUs;
         uint32_t row = cuAddr / widthInLCUs;
-        uint32_t subStrm = row % numSubstreams;
+        uint32_t subStrm = m_sliceBaseRow[m_rows[row].sliceId];
         CUData* ctu = m_frame[layer]->m_encData->getPicCTU(cuAddr);
 
         m_entropyCoder.setBitstream(&m_outStreams[subStrm]);
 
-        // Synchronize cabac probabilities with upper-right CTU if it's available and we're at the start of a line.
-        if (m_param->bEnableWavefront && !col && row)
-        {
-            m_entropyCoder.copyState(m_initSliceContext);
-            m_entropyCoder.loadContexts(m_rows[row - 1].bufferedEntropy);
-        }
 
         // Initialize slice context
@@ -1472,17 +1465,7 @@
         m_entropyCoder.encodeCTU(*ctu, m_cuGeoms[m_ctuGeomMap[cuAddr]]);
 
-        if (m_param->bEnableWavefront)
-        {
-            if (col == 1)
-                // Store probabilities of second CTU in line into buffer
-                m_rows[row].bufferedEntropy.loadContexts(m_entropyCoder);
-
-            if (col == widthInLCUs - 1)
-                m_entropyCoder.finishSlice();
-        }
+        if (cuAddr + 1 == m_sliceBaseRow[m_rows[row].sliceId + 1] * widthInLCUs)
+            m_entropyCoder.finishSlice();
     }
-
-    if (!m_param->bEnableWavefront)
-        m_entropyCoder.finishSlice();
 }
 
--- a/source/encoder/nal.h
+++ a/source/encoder/nal.h
@@ -39,5 +39,5 @@
     static const int MAX_NAL_UNITS = 32;
 #else
-    static const int MAX_NAL_UNITS = 16;
+    static const int MAX_NAL_UNITS = 64;
 #endif
 
PATCH
cmake -G Ninja -S "$work/x265_4.2/source" -B "$work/build" -DCMAKE_BUILD_TYPE=Release \
    -DENABLE_SHARED=OFF -DCMAKE_POLICY_VERSION_MINIMUM=3.5 > /dev/null 2>&1
ninja -C "$work/build" > /dev/null 2>&1

ffmpeg -nostdin -hide_banner -loglevel error -f lavfi \
    -i "color=gray:size=3840x2160:rate=120,format=yuv420p,noise=alls=100:allf=u,gblur=sigma=1.5,noise=alls=24:allf=t+u" \
    -frames:v 28 -f yuv4mpegpipe "$work/source.y4m"
{
    echo "0 I 41"
    i=0
    for qp in 36 36 36 35 35 35 34 34 34 33 33 33 32 32 32 31 31 31 30 31 31 32 32 32 33 33 33; do
        echo "$((++i)) P $qp"
    done
} > "$work/qp"
for n in 8 16 32; do
    "$work/build/x265" --y4m --slices "$n" --preset veryfast --ctu 32 --bframes 0 --ref 1 --keyint 28 --min-keyint 28 \
        --no-scenecut --rc-lookahead 0 --qp 32 --qpfile "$work/qp" --aq-mode 0 --no-cutree --no-weightp --sao \
        --repeat-headers --no-info --no-progress --log-level error --recon "$work/recon.yuv" \
        -o "$out/slices-$n.h265" "$work/source.y4m"
    # Another decoder must rebuild the encoder's own picture: the patch above left valid HEVC.
    ffmpeg -nostdin -hide_banner -loglevel error -y -i "$out/slices-$n.h265" -f rawvideo -pix_fmt yuv420p "$work/decoded.yuv"
    cmp "$work/recon.yuv" "$work/decoded.yuv"
    echo "slices-$n.h265: $(wc -c < "$out/slices-$n.h265") bytes"
done
