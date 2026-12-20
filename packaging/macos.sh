#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
[[ $(uname -sm) == 'Darwin arm64' ]] || { echo 'Requires an Apple Silicon Mac' >&2; exit 1; }
version=$(awk -F'"' '/^version = /{ print $2; exit }' Cargo.toml)
app=dist/Phonalyze.app
bundle=$app/Contents
res=$bundle/Resources
ort=onnxruntime-osx-arm64-1.23.2
mkdir -p .tools "$res" "$bundle/MacOS" "$bundle/Frameworks"
if [[ ! -f .tools/ort.tgz ]]; then
  curl -fLsS --retry 3 -o .tools/ort.part "https://github.com/microsoft/onnxruntime/releases/download/v1.23.2/$ort.tgz"
  mv .tools/ort.part .tools/ort.tgz
fi
echo 'b4d513ab2b26f088c66891dbbc1408166708773d7cc4163de7bdca0e9bbb7856  .tools/ort.tgz' | shasum -a 256 -c -
tar xzf .tools/ort.tgz -C .tools
node build.cjs
cargo build --locked --release --bin Phonalyze
node packaging/notices.cjs --macos
cp LICENSE "$res/"
cp ".tools/$ort/LICENSE" "$res/ONNX-Runtime-LICENSE"
cp ".tools/$ort/ThirdPartyNotices.txt" "$res/ONNX-Runtime-ThirdPartyNotices.txt"
cp ".tools/$ort/lib/libonnxruntime.1.23.2.dylib" "$bundle/Frameworks/libonnxruntime.dylib"
cp target/release/Phonalyze "$bundle/MacOS/Phonalyze"
sips -s format icns assets/Phonalyze.ico --out "$res/Phonalyze.icns" >/dev/null
cat > "$bundle/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>Phonalyze</string>
<key>CFBundleExecutable</key><string>Phonalyze</string>
<key>CFBundleIdentifier</key><string>io.github.poporange630.Phonalyze</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleIconFile</key><string>Phonalyze.icns</string>
<key>CFBundleVersion</key><string>$version</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>CFBundleDevelopmentRegion</key><string>zh_CN</string>
<key>LSMinimumSystemVersion</key><string>14.0</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSMicrophoneUsageDescription</key><string>实时测音和跟唱练习需要使用麦克风。音频仅在本机处理。</string>
<key>NSDownloadsFolderUsageDescription</key><string>将音频分轨、歌词、图表和视频保存到下载文件夹中的 Phonalyze 目录。</string>
</dict></plist>
PLIST
plutil -lint "$bundle/Info.plist"
codesign --force --sign - "$bundle/Frameworks/libonnxruntime.dylib"
codesign --force --sign - "$app"
codesign --verify --deep --strict --verbose "$app"
ditto -c -k --keepParent "$app" "dist/Phonalyze-$version-macOS-arm64.zip"
