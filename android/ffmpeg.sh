#!/usr/bin/env bash
# Compila lo justo de FFmpeg para Android: ./ffmpeg.sh arm64-v8a
set -euo pipefail
abi=$1
api=26
version=n8.1
aqui=$(cd "$(dirname "$0")" && pwd)
bin=$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin
case $abi in
  arm64-v8a) arq=aarch64; cpu=armv8-a; cc=aarch64-linux-android$api-clang ;;
  armeabi-v7a) arq=arm; cpu=armv7-a; cc=armv7a-linux-androideabi$api-clang ;;
  *) echo "arquitectura desconocida: $abi"; exit 1 ;;
esac
fuente=$aqui/ffmpeg/fuente
[ -d "$fuente" ] || git clone -q --depth 1 -b $version https://github.com/FFmpeg/FFmpeg "$fuente"
obra=$aqui/ffmpeg/obra-$abi
mkdir -p "$obra" && cd "$obra"
"$fuente/configure" --prefix="$aqui/ffmpeg/$abi" \
  --enable-cross-compile --target-os=android --arch=$arq --cpu=$cpu \
  --cc="$bin/$cc" --cxx="$bin/$cc++" --ar="$bin/llvm-ar" --nm="$bin/llvm-nm" \
  --ranlib="$bin/llvm-ranlib" --strip="$bin/llvm-strip" \
  --extra-ldflags="-Wl,-z,max-page-size=16384" \
  --enable-shared --disable-static --disable-programs --disable-doc --disable-debug \
  --disable-everything --disable-avdevice --disable-network --disable-vulkan \
  --enable-jni --enable-mediacodec \
  --enable-demuxer=mpegts \
  --enable-decoder=h264,hevc,mpeg2video,mpeg1video,h264_mediacodec,hevc_mediacodec,mpeg2_mediacodec \
  --enable-decoder=mp1,mp2,mp3,mp2float,mp3float,ac3,eac3,aac,aac_latm \
  --enable-parser=h264,hevc,mpegvideo,mpegaudio,ac3,aac,aac_latm \
  --enable-filter=yadif,scale,format || { tail -30 ffbuild/config.log; exit 1; }
make -j"$(nproc)" >/dev/null
make install >/dev/null
ls -la "$aqui/ffmpeg/$abi/lib"
