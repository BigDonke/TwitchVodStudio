#!/usr/bin/env bash
# Builds the minimal static ffmpeg.exe that TwitchVodStudio embeds.
#
# Run inside the MSYS2 UCRT64 shell, for example:
#   MSYSTEM=UCRT64 C:/msys64/usr/bin/bash.exe -lc "bash /c/path/to/build.sh"
#
# Outputs ffmpeg.exe (stripped) and ffmpeg.exe.zst next to this script.
# Sources and build trees go to $WORK (default: C:\Users\<you>\ffbuild).
set -euo pipefail

if [ "${MSYSTEM:-}" != "UCRT64" ]; then
  echo "run this in the MSYS2 UCRT64 shell (MSYSTEM=UCRT64)" >&2
  exit 1
fi

OUT_DIR="$(cd "$(dirname "$0")" && pwd)"
WORK="${WORK:-$(cygpath -u "$(cygpath -w -H)")/$(whoami)/ffbuild}"
PREFIX="$WORK/prefix"          # from-source libs (x265) are installed here
JOBS="${JOBS:-$(nproc)}"
# CMake reads the CPU type from this. Without it x265 silently builds with no asm.
export PROCESSOR_ARCHITECTURE="${PROCESSOR_ARCHITECTURE:-AMD64}"

FFMPEG_VER=9.0.3
FFMPEG_URL="https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VER.tar.xz"
FFMPEG_SHA256=ca9648b3add91f598ae8fecdddc18d8e58adc210efff22fd14a3ed39664aa7da

X265_VER=4.3
X265_URL="https://github.com/Multicorewareinc/x265/releases/download/$X265_VER/x265_$X265_VER.tar.gz"
X265_SHA256=83c53e4c8bbb8f1e33ed59e10a7d621d1d7801ca853910c3eb41f038b8ffb121

mkdir -p "$WORK/dl" "$WORK/src" "$PREFIX"

# 1. Toolchain and libraries from MSYS2.
# x264, svt-av1, libvpl and zlib ship static .a files. AMF and nvenc are headers only.
# The MSYS2 x265 package bundles 8/10/12-bit, so x265 is built below as 8-bit only.
pacman -S --needed --noconfirm \
  make diffutils \
  mingw-w64-ucrt-x86_64-gcc \
  mingw-w64-ucrt-x86_64-nasm \
  mingw-w64-ucrt-x86_64-pkgconf \
  mingw-w64-ucrt-x86_64-cmake \
  mingw-w64-ucrt-x86_64-ninja \
  mingw-w64-ucrt-x86_64-zstd \
  mingw-w64-ucrt-x86_64-zlib \
  mingw-w64-ucrt-x86_64-x264 \
  mingw-w64-ucrt-x86_64-svt-av1 \
  mingw-w64-ucrt-x86_64-libvpl \
  mingw-w64-ucrt-x86_64-ffnvcodec-headers \
  mingw-w64-ucrt-x86_64-amf-headers

fetch() { # url sha256 file
  local f="$WORK/dl/$3"
  [ -f "$f" ] || curl -fL --retry 3 -o "$f" "$1"
  echo "$2  $f" | sha256sum -c -
}

# 2. x265, 8-bit only, static, no CLI.
fetch "$X265_URL" "$X265_SHA256" "x265_$X265_VER.tar.gz"
rm -rf "$WORK/src/x265_$X265_VER" "$WORK/src/x265-build"
tar -xzf "$WORK/dl/x265_$X265_VER.tar.gz" -C "$WORK/src"
cmake -S "$WORK/src/x265_$X265_VER/source" -B "$WORK/src/x265-build" -G Ninja \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_INSTALL_PREFIX="$PREFIX" \
  -DENABLE_SHARED=OFF \
  -DENABLE_CLI=OFF \
  -DENABLE_ASSEMBLY=ON \
  -DENABLE_HDR10_PLUS=OFF
cmake --build "$WORK/src/x265-build" -j "$JOBS"
cmake --install "$WORK/src/x265-build"
# The generated x265.pc asks for -lgcc_s, whose .a is a DLL import lib. Drop it
# so libgcc is linked statically.
sed -i 's/ -lgcc_s//g' "$PREFIX/lib/pkgconfig/x265.pc"

# 3. ffmpeg.
fetch "$FFMPEG_URL" "$FFMPEG_SHA256" "ffmpeg-$FFMPEG_VER.tar.xz"
rm -rf "$WORK/src/ffmpeg-$FFMPEG_VER"
tar -xJf "$WORK/dl/ffmpeg-$FFMPEG_VER.tar.xz" -C "$WORK/src"
cd "$WORK/src/ffmpeg-$FFMPEG_VER"

export PKG_CONFIG_PATH="$PREFIX/lib/pkgconfig"

# -lstdc++: the static libvpl dispatcher is C++ but its vpl.pc does not say so.
# d3d11va/dxva2: hwcontexts that QSV and AMF use on Windows (no hwaccels enabled).
# fd protocol: ffmpeg 9 opens "-" (stdin) through fd:, not pipe:.
# wrapped_avframe decoder: the lavfi indev outputs wrapped_avframe packets.
./configure \
  --arch=x86_64 --target-os=mingw32 \
  --pkg-config=pkg-config --pkg-config-flags=--static \
  --extra-cflags="-I$PREFIX/include" \
  --extra-ldflags="-L$PREFIX/lib -static" \
  --extra-libs="-lstdc++" \
  --enable-gpl \
  --enable-static --disable-shared \
  --disable-everything --disable-autodetect \
  --disable-ffprobe --disable-ffplay --disable-doc --disable-network --disable-debug \
  --enable-w32threads --enable-zlib \
  --enable-libx264 --enable-libx265 --enable-libsvtav1 \
  --enable-ffnvcodec --enable-nvenc --enable-amf --enable-libvpl \
  --enable-d3d11va --enable-dxva2 \
  --enable-protocol=file,pipe,fd \
  --enable-demuxer=hls,mpegts,mov,matroska,rawvideo,aac \
  --enable-indev=lavfi \
  --enable-muxer=mp4,mov,matroska,null \
  --enable-decoder=h264,hevc,aac,rawvideo,wrapped_avframe \
  --enable-encoder=libx264,libx265,libsvtav1,h264_nvenc,hevc_nvenc,av1_nvenc,h264_qsv,hevc_qsv,av1_qsv,h264_amf,hevc_amf,av1_amf,wrapped_avframe,rawvideo \
  --enable-parser=h264,hevc,aac,av1 \
  --enable-bsfs \
  --enable-filter=buffer,buffersink,abuffer,abuffersink,scale,pad,overlay,format,null,anull,color,aresample,aformat,setpts,trim,atrim,fps,split,crop,colorkey \
  --enable-swscale --enable-swresample

make -j "$JOBS" ffmpeg.exe

# 4. Strip and compress. Plain zstd level 19 (no --long/--ultra) so ruzstd can decode it.
strip -o "$OUT_DIR/ffmpeg.exe" ffmpeg.exe
zstd -19 -f -q "$OUT_DIR/ffmpeg.exe" -o "$OUT_DIR/ffmpeg.exe.zst"

ls -l "$OUT_DIR/ffmpeg.exe" "$OUT_DIR/ffmpeg.exe.zst"
objdump -p "$OUT_DIR/ffmpeg.exe" | grep "DLL Name"

# 5. What went into this ffmpeg.exe, published with each release so the GPL sources can be found.
{
  echo "ffmpeg $FFMPEG_VER, source: $FFMPEG_URL"
  echo "x265 $X265_VER (8-bit), source: $X265_URL"
  echo
  echo "MSYS2 UCRT64 packages, sources at https://github.com/msys2/MINGW-packages"
  pacman -Q mingw-w64-ucrt-x86_64-{gcc,crt,winpthreads,x264,svt-av1,libvpl,ffnvcodec-headers,amf-headers,zlib} 2>/dev/null || true
} > "$OUT_DIR/ffmpeg-sources.txt"
cat "$OUT_DIR/ffmpeg-sources.txt"
