#!/bin/zsh
set -euo pipefail

cd "${0:A:h:h}"

build_only=
profile=debug
for arg in "$@"; do
  case "$arg" in
    --build-only) build_only=--build-only ;;
    --release) profile=release ;;
    *)
      print -u2 '用法：./scripts/run-demo.sh [--release] [--build-only]'
      exit 2
      ;;
  esac
done

# 只影响本次构建，不切换系统默认 Xcode 或 Rust 工具链。
if [[ "$(uname -s)" == Darwin && -z "${DEVELOPER_DIR:-}" && -d /Library/Developer/CommandLineTools ]]; then
  export DEVELOPER_DIR=/Library/Developer/CommandLineTools
fi

if [[ "$profile" == release ]]; then
  cargo build --locked --release
else
  cargo build --locked
fi

if [[ "$(uname -s)" == Darwin ]]; then
  demo_app="$PWD/target/$profile/Simple Music GPUI Demo.app"
  mkdir -p "$demo_app/Contents/MacOS"
  cp "target/$profile/simple-music-gpui" "$demo_app/Contents/MacOS/simple-music-gpui.new"
  mv "$demo_app/Contents/MacOS/simple-music-gpui.new" "$demo_app/Contents/MacOS/simple-music-gpui"
  cat > "$demo_app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleExecutable</key><string>simple-music-gpui</string>
  <key>CFBundleIdentifier</key><string>local.simplemusic.gpui.demo</string>
  <key>CFBundleName</key><string>Simple Music GPUI Demo</string>
  <key>CFBundleDisplayName</key><string>Simple Music GPUI Demo</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.1.0</string>
  <key>LSMinimumSystemVersion</key><string>15.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
  if [[ "$build_only" != --build-only ]]; then
    open "$demo_app"
  else
    print -r -- "Demo 已生成：$demo_app"
  fi
else
  if [[ "$build_only" != --build-only ]]; then
    exec "target/$profile/simple-music-gpui"
  fi
fi
