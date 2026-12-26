#!/usr/bin/env bash
# Build a GitHub-safe macOS DMG with NO personal signing identity.
#
# 背景红线（用户拍板）：本机自用的 Apple Development 个人证书签名包会包含开发者实名与 Team ID，
# 只允许留在本机用于 TCC 权限稳定，绝不上传 GitHub。上传到 GitHub Release 的安装包：
#   1) .app 内所有 Mach-O（主程序 + flow-tool sidecar 等）强制重签为纯 ad-hoc（codesign -s -，无 Authority、TeamIdentifier=not set）；
#   2) DMG 镜像本身不签名（hdiutil create 直出）；
#   3) 上传前对包内每个文件做字节扫描，若包含 FORBIDDEN_SIGNER_BYTES（逗号分隔，可选）中配置的敏感身份字节则拒绝产出；
#   4) 强制校验 CFBundleExecutable == nezha，防止 sidecar 抢占主程序身份。
#
# 用法：
#   FORBIDDEN_SIGNER_BYTES="你的姓名,你的TeamID" bash scripts/build-adhoc-dmg.sh <target-triple> <output-dir> [--with-sidecar]
# 示例：
#   FORBIDDEN_SIGNER_BYTES="Your Name,ABCDE12345" bash scripts/build-adhoc-dmg.sh aarch64-apple-darwin /tmp/release-unsigned --with-sidecar
set -euo pipefail

TARGET="${1:?用法: build-adhoc-dmg.sh <target-triple> <output-dir> [--with-sidecar]}"
OUT_DIR="${2:?缺少 output-dir}"
WITH_SIDECAR="${3:-}"

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO_ROOT"
mkdir -p "$OUT_DIR"

VERSION="$(python3 -c 'import json; print(json.load(open("package.json"))["version"])')"
DIST_DIR="/tmp/nezha-adhoc-dist-$TARGET"
WORK_DIR="$(mktemp -d /tmp/nezha-adhoc-pkg-XXXXXX)"
trap 'rm -rf "$WORK_DIR"' EXIT

echo "==> [1/6] Build frontend to isolated dir ($DIST_DIR)"
npx vite build --outDir "$DIST_DIR" --emptyOutDir >/dev/null

# Config JSON generated via Python json.dump (never hand-concatenated braces)
BIN_DIR="src-tauri/binaries"
mkdir -p "$BIN_DIR"
if [ "$WITH_SIDECAR" = "--with-sidecar" ]; then
  echo "==> [2/6] Build flow-tool sidecar for $TARGET"
  cargo build --release --manifest-path src-tauri/Cargo.toml --bin flow-tool --target "$TARGET"
  cp "src-tauri/target/$TARGET/release/flow-tool" "$BIN_DIR/flow-tool-$TARGET"
  chmod +x "$BIN_DIR/flow-tool-$TARGET"
else
  echo "==> [2/6] Skip sidecar"
fi
CONFIG_PATH="$WORK_DIR/tauri-config.json"
WITH_SIDECAR="$WITH_SIDECAR" DIST_DIR="$DIST_DIR" python3 - "$CONFIG_PATH" <<'PYJSON'
import json, os, sys
cfg = {"build": {"beforeBuildCommand": "", "frontendDist": os.environ["DIST_DIR"]}}
if os.environ.get("WITH_SIDECAR") == "--with-sidecar":
    cfg["bundle"] = {"externalBin": ["binaries/flow-tool"]}
with open(sys.argv[1], "w") as f:
    json.dump(cfg, f)
PYJSON

APP_NAME="$(python3 -c 'import json; print(json.load(open("src-tauri/tauri.conf.json"))["productName"])')"
APP_PATH="src-tauri/target/$TARGET/release/bundle/macos/${APP_NAME}.app"

echo "==> [3/6] Build .app bundle without signing config (ad-hoc fallback)"
# 防旧 bundle 目录残留：先把同一 target 下旧 .app 目录 mv 到 /tmp 备份，确保 bundler 从零组装，绝不夹带旧文件
if [ -d "$APP_PATH" ]; then
  mkdir -p /tmp/nezha-adhoc-prev-bundles
  mv "$APP_PATH" "/tmp/nezha-adhoc-prev-bundles/${TARGET}-$(date +%s)-$$.app"
fi
# Tauri CLI may run its own cargo build; invoke tauri from local node_modules without modifying signing identity
TAURI_LOG="$WORK_DIR/tauri-build.log"
if ! node "$REPO_ROOT/node_modules/@tauri-apps/cli/tauri.js" build --target "$TARGET" --config "$CONFIG_PATH" --bundles app > "$TAURI_LOG" 2>&1; then
  echo "ERROR: tauri build failed; last 30 log lines:" >&2
  tail -n 30 "$TAURI_LOG" >&2
  exit 1
fi

if [ ! -d "$APP_PATH" ]; then
  echo "ERROR: expected app bundle not found at $APP_PATH" >&2
  exit 1
fi

MAIN_EXE="$(python3 -c 'import plistlib,sys; print(plistlib.load(open(sys.argv[1],"rb"))["CFBundleExecutable"])' "$APP_PATH/Contents/Info.plist")"
if [ "$MAIN_EXE" != "nezha" ]; then
  echo "ERROR: CFBundleExecutable is '$MAIN_EXE', expected 'nezha' (sidecar must never replace main binary)" >&2
  exit 1
fi

echo "==> [3.5/6] Verify main executable arch and flow-tool sidecar presence/arch"
EXPECTED_ARCH="arm64"
if [ "$TARGET" = "x86_64-apple-darwin" ]; then EXPECTED_ARCH="x86_64"; fi
MAIN_ARCHS="$(lipo -archs "$APP_PATH/Contents/MacOS/nezha")"
if [ "$MAIN_ARCHS" != "$EXPECTED_ARCH" ]; then
  echo "ERROR: main binary arch '$MAIN_ARCHS' != expected '$EXPECTED_ARCH'" >&2
  exit 1
fi
if [ "$WITH_SIDECAR" = "--with-sidecar" ]; then
  SIDECAR_EXE="$APP_PATH/Contents/MacOS/flow-tool"
  if [ ! -x "$SIDECAR_EXE" ]; then
    echo "ERROR: expected sidecar missing or not executable at $SIDECAR_EXE (refuse to ship release without flow-tool)" >&2
    exit 1
  fi
  SIDE_ARCHS="$(lipo -archs "$SIDECAR_EXE")"
  if [ "$SIDE_ARCHS" != "$EXPECTED_ARCH" ]; then
    echo "ERROR: sidecar arch '$SIDE_ARCHS' != expected '$EXPECTED_ARCH'" >&2
    exit 1
  fi
  echo "Verified main and flow-tool sidecar architectures both $EXPECTED_ARCH"
fi

echo "==> [4/6] Force pure ad-hoc signature (-) on every Mach-O inside .app (strip any cert identity)"
# First clear any embedded signature so personal identity cannot remain in superblob
find "$APP_PATH" -type f -perm -u+x -exec codesign --remove-signature {} + 2>/dev/null || true
codesign --remove-signature "$APP_PATH" 2>/dev/null || true
# Sign inner Mach-O binaries first, then outer bundle (or --deep with pure ad-hoc)
codesign --force --deep --sign - --timestamp=none "$APP_PATH"
codesign --verify --deep --strict "$APP_PATH"

echo "==> [5/6] Privacy check: codesign metadata and forbidden identity bytes must be clean"
python3 - "$APP_PATH" <<'PY'
import os, subprocess, sys

app = sys.argv[1]
# Check codesign metadata for personal certificate fields
out = subprocess.run(["codesign", "-dvvv", app], capture_output=True, text=True).stderr
if "Authority=" in out:
    raise SystemExit("ERROR: app still has Authority certificate chain!\n" + out)
if "TeamIdentifier=not set" not in out:
    raise SystemExit("ERROR: TeamIdentifier is not 'not set'!\n" + out)

# Also verify every Mach-O binary inside the bundle individually (e.g. flow-tool sidecar)
for root, _, files in os.walk(app):
    for fn in files:
        p = os.path.join(root, fn)
        probe = subprocess.run(["codesign", "-dvvv", p], capture_output=True, text=True)
        if probe.returncode == 0:
            info = probe.stderr
            if "Authority=" in info or "TeamIdentifier=not set" not in info:
                raise SystemExit(f"ERROR: Mach-O at {p} carries non-adhoc signing identity:\n{info}")

forbidden = []
env_extra = os.environ.get("FORBIDDEN_SIGNER_BYTES", "")
# Built-in structural check: no Authority / TeamIdentifier in any Mach-O inside bundle
for root, _, files in os.walk(app):
    for fn in files:
        p = os.path.join(root, fn)
        try:
            data = open(p, "rb").read()
        except OSError:
            continue
        # PEM certificate block check: certificates only appear if signed with cert or embedded p12
        if b"BEGIN CERTIFICATE" in data and fn.endswith((".cer", ".pem", ".p12", ".der")):
            raise SystemExit(f"ERROR: certificate file found in bundle: {p}")
        for extra in env_extra.split(","):
            if extra.strip() and extra.strip().encode("utf-8") in data:
                raise SystemExit(f"ERROR: forbidden signer byte sequence found in {p}")
print("Privacy check passed: ad-hoc only, TeamIdentifier=not set, no Authority chain, 0 extra forbidden bytes.")
PY

echo "==> [6/6] Create unsigned DMG directly with hdiutil (no certificate on DMG)"
STAGE="$WORK_DIR/dmg-stage"
mkdir -p "$STAGE"
ditto "$APP_PATH" "$STAGE/${APP_NAME}.app"
ln -s /Applications "$STAGE/Applications"
ARCH_LABEL="$TARGET"
if [ "$TARGET" = "aarch64-apple-darwin" ]; then ARCH_LABEL="aarch64"; elif [ "$TARGET" = "x86_64-apple-darwin" ]; then ARCH_LABEL="x64"; fi
DMG_OUT="$OUT_DIR/FlowRouter_${VERSION}_${ARCH_LABEL}.dmg"
rm -f "$DMG_OUT"
hdiutil create -volname "飞流" -srcfolder "$STAGE" -ov -format UDZO "$DMG_OUT" >/dev/null
# Ensure DMG itself carries zero code signature
codesign --remove-signature "$DMG_OUT" 2>/dev/null || true
if codesign -dvvv "$DMG_OUT" >/dev/null 2>&1; then
  echo "ERROR: DMG unexpectedly has a code signature" >&2
  exit 1
fi
hdiutil verify "$DMG_OUT" >/dev/null
echo "OK -> $DMG_OUT"
