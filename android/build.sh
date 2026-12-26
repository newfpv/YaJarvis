#!/bin/bash
set -euo pipefail
source "$(dirname "$0")/env.sh"
jar=$sdk/platforms/android-36/android.jar
mkdir -p build
if [ "${1:-}" != --java-only ]; then
  ./core.sh
fi
dest=build
out=$(mktemp -d "$PWD/build/stage.XXXXXXXX")
mkdir -p "$dest"
trap 'rm -rf "$out"' EXIT
mkdir -p "$out/lib/arm64-v8a" "$out/assets"
lib=$out/lib/arm64-v8a
bash echo.sh "$lib"
cp build/rust/aarch64-linux-android/release/jarvis "$lib/libjarvis.so"
cc=$CC_aarch64_linux_android
"$cc" -O2 -Wl,-z,max-page-size=16384 native/aplay.c -o "$lib/libaplay.so"
[ -f build/vosk.aar ] || curl -fsSL https://repo.maven.apache.org/maven2/com/alphacephei/vosk-android/0.3.75/vosk-android-0.3.75.aar -o build/vosk.aar
echo 'ab2f8b91ac8051561aa325546b35fed9a68b36b8121bac5c6fb927525c4adfad  build/vosk.aar' | shasum -a 256 -c -
unzip -p build/vosk.aar jni/arm64-v8a/libvosk.so > "$lib/libvosk.so"
"$cc" -shared -fPIC -O2 -Wl,-z,max-page-size=16384 native/wake.c -L"$lib" -lvosk -o "$lib/libwake.so"
model=vosk-model-small-ru-0.22.zip
[ -f build/$model ] || curl -fsSL https://alphacephei.com/vosk/models/$model -o build/$model
echo "961d5ff98a17f4aa6de69864d0aa71fa5bac682301d2b5d17a3f24c5c99a46d4  build/$model" | shasum -a 256 -c -
cp build/$model "$out/assets/model.zip"
cp ../models/*.bin "$out/assets/"
work=$(mktemp -d "$PWD/build/compile.XXXXXXXX")
trap 'rm -rf "$out" "$work"' EXIT
mkdir "$work/classes"
aapt2 compile --dir res -o "$work/res.zip"
aapt2 link --version-name "$JARVIS_VERSION" -I "$jar" --manifest AndroidManifest.xml -o "$work/app.apk" --java "$work" "$work/res.zip"
javac --release 8 -cp "$jar" -d "$work/classes" src/local/yajarvis/*.java "$work/local/yajarvis/R.java"
d8 --min-api 26 --lib "$jar" --output "$out" "$work"/classes/local/yajarvis/*.class
(cd "$out" && zip -q -r "$work/app.apk" classes.dex lib assets)
zipalign -f -P 16 4 "$work/app.apk" "$dest/aligned.apk"
apksigner sign --ks "$HOME/.android/debug.keystore" --ks-pass pass:android --out "$dest/YaJarvis.apk" "$dest/aligned.apk"
apksigner verify "$dest/YaJarvis.apk"
ls -lh "$dest/YaJarvis.apk"
