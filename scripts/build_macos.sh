#!/usr/bin/env bash
# macOS 打包：release 构建 → 组装 clipx.app（菜单栏应用，不占 Dock）→ ad-hoc 签名 → dmg。
#
# 用法：
#   scripts/build_macos.sh               # 构建并打包到 dist/
#   scripts/build_macos.sh --skip-build  # 复用已有 target/release/clipx（CI 已单独构建时）
#   VERSION=0.10.36 scripts/build_macos.sh
#
# 产物：dist/clipx.app、dist/clipx-<版本>-macos.dmg
# 数据目录：从 .app 运行时走安装模式 ~/Library/Application Support/clipx（见 main.rs default_data_dir）。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

SKIP_BUILD=0
for arg in "$@"; do
  case "$arg" in
    --skip-build) SKIP_BUILD=1 ;;
    *) echo "未知参数: $arg" >&2; exit 2 ;;
  esac
done

if [[ -z "${VERSION:-}" ]]; then
  VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
fi
[[ -n "$VERSION" ]] || { echo "读不到版本号（Cargo.toml [workspace.package] version）" >&2; exit 1; }

if [[ "$SKIP_BUILD" -eq 0 ]]; then
  mkdir -p target/release/examples target/release/deps
  cargo build --release --locked -p clipx-app
fi
BIN="target/release/clipx"
[[ -x "$BIN" ]] || { echo "找不到 $BIN" >&2; exit 1; }

DIST="dist"
APP="$DIST/clipx.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/clipx"

# 图标：从 clipboard.ico 取出内嵌的 256px PNG，生成 iconset → icns。
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
python3 - "$ROOT/crates/clipx-app/assets/clipboard.ico" "$WORK/icon.png" <<'PY'
import struct, sys
data = open(sys.argv[1], "rb").read()
count = struct.unpack("<H", data[4:6])[0]
best = None
for i in range(count):
    e = data[6 + 16 * i: 6 + 16 * (i + 1)]
    w = e[0] or 256
    size, off = struct.unpack("<II", e[8:16])
    if data[off:off + 4] == b"\x89PNG" and (best is None or w > best[0]):
        best = (w, data[off:off + size])
if best is None:
    sys.exit("ico 里没有 PNG 图层")
open(sys.argv[2], "wb").write(best[1])
PY
ICONSET="$WORK/clipx.iconset"
mkdir -p "$ICONSET"
for s in 16 32 64 128 256 512; do
  sips -z "$s" "$s" "$WORK/icon.png" --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  d=$((s * 2))
  sips -z "$d" "$d" "$WORK/icon.png" --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/clipx.icns"

cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>clipx</string>
  <key>CFBundleDisplayName</key><string>clipx</string>
  <key>CFBundleIdentifier</key><string>dev.clipx.app</string>
  <key>CFBundleExecutable</key><string>clipx</string>
  <key>CFBundleIconFile</key><string>clipx</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSAppleEventsUsageDescription</key><string>clipx 需要向 Finder 发送事件以获取当前路径与定位文件。</string>
</dict></plist>
EOF

# ad-hoc 签名：辅助功能授权按签名身份记账，未签名的二进制每次重建都要重新授权。
codesign --force --deep --sign - "$APP"

DMG="$DIST/clipx-${VERSION}-macos.dmg"
STAGE="$WORK/dmg"
mkdir -p "$STAGE"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
rm -f "$DMG"
hdiutil create -volname clipx -srcfolder "$STAGE" -ov -format UDZO "$DMG" >/dev/null

echo "完成：$APP"
echo "      $DMG"
