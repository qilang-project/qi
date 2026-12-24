#!/usr/bin/env bash
# 奇语言编译器 macOS PKG 打包脚本
# 生成原生 macOS 安装包 (.pkg)，可选 Developer ID 签名与 Apple 公证（notarytool + stapler）。
#
# 用法：
#   # 从已构建好的 prefix 目录（含 bin/ 与 lib/qi/）直接打 .pkg（CI 与本地复用）
#   ./build-macos-pkg.sh --from-prefix pkg --version 2026.12.24-1 --output qi-macos-arm64.pkg
#
#   # 带 Developer ID 签名与公证
#   ./build-macos-pkg.sh --from-prefix pkg --version 2026.12.24-1 \
#     --sign-app "Developer ID Application: Liang Li (NUDL4XSA6J)" \
#     --sign-installer "Developer ID Installer: Liang Li (NUDL4XSA6J)" \
#     --notarize-profile qi-notary \
#     --output qi-macos-arm64.pkg
#
#   # 本地源码全量构建并打包
#   ./build-macos-pkg.sh [--no-gui] [--output <path.pkg>]

set -euo pipefail
export COPYFILE_DISABLE=1

BLUE='\033[0;34m'
GREEN='\033[0;32m'
RED='\033[0;31m'
NC='\033[0m'

print_info()    { echo -e "${BLUE}[信息]${NC} $1"; }
print_success() { echo -e "${GREEN}[成功]${NC} $1"; }
print_error()   { echo -e "${RED}[错误]${NC} $1" >&2; }

if [[ "${OSTYPE:-}" != "darwin"* ]]; then
    print_error "此脚本只能在 macOS 上运行"
    exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
QI_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

FROM_PREFIX=""
VERSION=""
OUTPUT_PATH=""
INCLUDE_GUI=true
HOST_ARCH="$(uname -m)"
SIGN_APP="${APPLE_SIGN_APP_IDENTITY:-}"
SIGN_INSTALLER="${APPLE_SIGN_INSTALLER_IDENTITY:-}"
NOTARIZE_PROFILE="${APPLE_NOTARIZE_PROFILE:-}"

while [[ $# -gt 0 ]]; do
    case "$1" in
        --from-prefix)
            FROM_PREFIX="$2"
            shift 2
            ;;
        --version)
            VERSION="$2"
            shift 2
            ;;
        --output|-o)
            OUTPUT_PATH="$2"
            shift 2
            ;;
        --no-gui)
            INCLUDE_GUI=false
            shift
            ;;
        --arch)
            HOST_ARCH="$2"
            shift 2
            ;;
        --sign-app)
            SIGN_APP="$2"
            shift 2
            ;;
        --sign-installer)
            SIGN_INSTALLER="$2"
            shift 2
            ;;
        --notarize-profile)
            NOTARIZE_PROFILE="$2"
            shift 2
            ;;
        *)
            print_error "未知参数: $1"
            exit 2
            ;;
    esac
done

sign_macho() {
    local target="$1"
    if [ -n "$SIGN_APP" ]; then
        print_info "  Developer ID 签名: $(basename "$target")"
        codesign --force --options runtime --timestamp --sign "$SIGN_APP" "$target"
    else
        codesign --force -s - "$target" 2>/dev/null || true
    fi
}

# 捆绑 homebrew 动态库并修正 rpath —— 让无 homebrew 的机器也能跑
bundle_homebrew_dylibs() {
    local target_bin="$1"
    local dylib_dir="$2"
    mkdir -p "$dylib_dir"
    otool -L "$target_bin" | awk '/\/opt\/homebrew\//{print $1}' | while read -r dep; do
        [ -n "$dep" ] || continue
        local base
        base=$(basename "$dep")
        cp -f "$dep" "$dylib_dir/$base"
        chmod 755 "$dylib_dir/$base"
        install_name_tool -change "$dep" "@rpath/$base" "$target_bin"
        print_info "  捆绑动态库: $base"
    done
    install_name_tool -add_rpath /usr/local/lib/qi "$target_bin" 2>/dev/null || true
    install_name_tool -add_rpath @executable_path/../lib "$target_bin" 2>/dev/null || true
    install_name_tool -add_rpath @executable_path/../lib/qi "$target_bin" 2>/dev/null || true
    if otool -L "$target_bin" | grep -q "/opt/homebrew/"; then
        print_error "仍有 homebrew 动态依赖未处理:"
        otool -L "$target_bin" | grep "/opt/homebrew/"
        exit 1
    fi
    # 先签所有捆绑的 .dylib，再签主可执行文件（满足 Apple 公证 Hardened Runtime 要求）
    for dylib in "$dylib_dir"/*.dylib; do
        [ -f "$dylib" ] || continue
        sign_macho "$dylib"
    done
    sign_macho "$target_bin"
}

if [ -z "$VERSION" ]; then
    VERSION=$(grep '^version' "$QI_DIR/Cargo.toml" | head -1 | sed 's/.*"\(.*\)".*/\1/')
fi
PKG_NUMERIC_VERSION=$(echo "$VERSION" | sed 's/-/./g' | sed 's/[^0-9.]//g')
if [ -z "$PKG_NUMERIC_VERSION" ]; then
    PKG_NUMERIC_VERSION="0.0.0"
fi

if [ -z "$OUTPUT_PATH" ]; then
    OUTPUT_PATH="$SCRIPT_DIR/qi-macos-${HOST_ARCH}.pkg"
fi
case "$OUTPUT_PATH" in
    /*) ;;
    *) OUTPUT_PATH="$(pwd)/$OUTPUT_PATH" ;;
esac

WORK_DIR="$(mktemp -d)"
trap 'rm -rf "$WORK_DIR"' EXIT

PKG_ROOT="$WORK_DIR/pkg-root"
PKG_SCRIPTS="$WORK_DIR/pkg-scripts"
RESOURCES_DIR="$WORK_DIR/resources"
mkdir -p "$PKG_ROOT/usr/local/bin" "$PKG_ROOT/usr/local/lib/qi" "$PKG_SCRIPTS" "$RESOURCES_DIR"

print_info "=================================================="
print_info "       奇语言编译器 macOS PKG 打包工具"
print_info "=================================================="
print_info "版本: $VERSION (PKG: $PKG_NUMERIC_VERSION) · 架构: $HOST_ARCH"
[ -n "$SIGN_APP" ] && print_info "App 签名证书: $SIGN_APP"
[ -n "$SIGN_INSTALLER" ] && print_info "Installer 签名证书: $SIGN_INSTALLER"

HAS_GUI=false
HAS_WASM=false
HAS_QIPKG=false

if [ -n "$FROM_PREFIX" ]; then
    print_info "从预构建目录组装: $FROM_PREFIX"
    [ -f "$FROM_PREFIX/bin/qi" ] || { print_error "缺少 $FROM_PREFIX/bin/qi"; exit 1; }
    [ -f "$FROM_PREFIX/lib/qi/libqi_runtime.a" ] || { print_error "缺少 $FROM_PREFIX/lib/qi/libqi_runtime.a"; exit 1; }

    cp "$FROM_PREFIX/bin/qi" "$PKG_ROOT/usr/local/bin/qi"
    ln -sf qi "$PKG_ROOT/usr/local/bin/奇"
    if [ -f "$FROM_PREFIX/bin/qipkg" ]; then
        cp "$FROM_PREFIX/bin/qipkg" "$PKG_ROOT/usr/local/bin/qipkg"
        chmod 755 "$PKG_ROOT/usr/local/bin/qipkg"
        HAS_QIPKG=true
    fi

    cp -R "$FROM_PREFIX/lib/qi/." "$PKG_ROOT/usr/local/lib/qi/"
    strip "$PKG_ROOT/usr/local/bin/qi" 2>/dev/null || true
    [ "$HAS_QIPKG" = true ] && strip "$PKG_ROOT/usr/local/bin/qipkg" 2>/dev/null || true
    bundle_homebrew_dylibs "$PKG_ROOT/usr/local/bin/qi" "$PKG_ROOT/usr/local/lib/qi"
    if [ "$HAS_QIPKG" = true ]; then
        sign_macho "$PKG_ROOT/usr/local/bin/qipkg"
    fi

    [ -f "$PKG_ROOT/usr/local/lib/qi/libqi_runtime_gui.a" ] && HAS_GUI=true
    [ -f "$PKG_ROOT/usr/local/lib/qi/libqi_runtime_wasm.a" ] && HAS_WASM=true
else
    print_info "从源码构建 release 版本..."
    (cd "$QI_DIR" && cargo build --release --bin qi)
    (cd "$QI_DIR/qi-runtime" && cargo build --release)
    if [ "$INCLUDE_GUI" = true ]; then
        (cd "$QI_DIR/qi-runtime" && cargo build --release --features gui --target-dir target/gui)
    fi
    if rustup target list --installed | grep -q '^wasm32-wasip1$'; then
        (cd "$QI_DIR/qi-runtime/wasm" && cargo build --release --target wasm32-wasip1)
    fi

    cp "$QI_DIR/target/release/qi" "$PKG_ROOT/usr/local/bin/qi"
    ln -sf qi "$PKG_ROOT/usr/local/bin/奇"
    cp "$QI_DIR/qi-runtime/target/release/libqi_runtime.a" "$PKG_ROOT/usr/local/lib/qi/libqi_runtime.a"
    if [ "$INCLUDE_GUI" = true ] && [ -f "$QI_DIR/qi-runtime/target/gui/release/libqi_runtime.a" ]; then
        cp "$QI_DIR/qi-runtime/target/gui/release/libqi_runtime.a" "$PKG_ROOT/usr/local/lib/qi/libqi_runtime_gui.a"
        HAS_GUI=true
    fi
    if [ -f "$QI_DIR/qi-runtime/wasm/target/wasm32-wasip1/release/libqi_runtime_wasm.a" ]; then
        cp "$QI_DIR/qi-runtime/wasm/target/wasm32-wasip1/release/libqi_runtime_wasm.a" "$PKG_ROOT/usr/local/lib/qi/libqi_runtime_wasm.a"
        HAS_WASM=true
    fi
    strip "$PKG_ROOT/usr/local/bin/qi" 2>/dev/null || true
    bundle_homebrew_dylibs "$PKG_ROOT/usr/local/bin/qi" "$PKG_ROOT/usr/local/lib/qi"
fi

chmod 755 "$PKG_ROOT/usr/local/bin/qi"
chmod 644 "$PKG_ROOT/usr/local/lib/qi/"*.a 2>/dev/null || true
chmod 755 "$PKG_ROOT/usr/local/lib/qi/"*.dylib 2>/dev/null || true

cat > "$PKG_SCRIPTS/postinstall" << 'POSTINSTALL_EOF'
#!/bin/bash
chmod 755 /usr/local/bin/qi
[ -f /usr/local/bin/qipkg ] && chmod 755 /usr/local/bin/qipkg
chmod 644 /usr/local/lib/qi/*.a 2>/dev/null || true
chmod 755 /usr/local/lib/qi/*.dylib 2>/dev/null || true
exit 0
POSTINSTALL_EOF
chmod +x "$PKG_SCRIPTS/postinstall"

PKG_IDENTIFIER="org.qilang.qi-compiler"
COMPONENT_PKG="$WORK_DIR/qi-component.pkg"

pkgbuild --root "$PKG_ROOT" \
    --identifier "$PKG_IDENTIFIER" \
    --version "$PKG_NUMERIC_VERSION" \
    --scripts "$PKG_SCRIPTS" \
    --install-location "/" \
    "$COMPONENT_PKG"

EXTRA_ITEMS=""
if [ "$HAS_GUI" = true ]; then
    EXTRA_ITEMS="${EXTRA_ITEMS}<li>GUI 运行时库（/usr/local/lib/qi/libqi_runtime_gui.a）</li>"
fi
if [ "$HAS_WASM" = true ]; then
    EXTRA_ITEMS="${EXTRA_ITEMS}<li>WebAssembly 运行时库（/usr/local/lib/qi/libqi_runtime_wasm.a）</li>"
fi
if [ "$HAS_QIPKG" = true ]; then
    EXTRA_ITEMS="${EXTRA_ITEMS}<li>包管理器（/usr/local/bin/qipkg）</li>"
fi

cat > "$RESOURCES_DIR/welcome.html" << WELCOME_EOF
<!DOCTYPE html>
<html>
<head>
    <meta charset="utf-8">
    <style>
        body { font-family: -apple-system, BlinkMacSystemFont, sans-serif; font-size: 13px; line-height: 1.6; }
        h1 { font-size: 18px; }
        code { background: #f2f2f2; padding: 2px 5px; border-radius: 3px; }
    </style>
</head>
<body>
    <h1>欢迎安装奇语编译器（Qi ${VERSION}）</h1>
    <p>奇语（Qi）是 100% 中文关键字的编译型编程语言，编译到原生机器码与 WebAssembly。</p>
    <p>此安装程序将安装以下组件：</p>
    <ul>
        <li><code>qi</code> 编译器（/usr/local/bin/qi）与中文别名 <code>奇</code>（/usr/local/bin/奇）</li>
        <li>原生运行时库（/usr/local/lib/qi/libqi_runtime.a）</li>
        ${EXTRA_ITEMS}
    </ul>
    <p>安装完成后即可在终端直接使用 <code>qi</code> 或 <code>奇</code> 命令。</p>
</body>
</html>
WELCOME_EOF

if [ -f "$QI_DIR/LICENSE" ]; then
    cp "$QI_DIR/LICENSE" "$RESOURCES_DIR/license.txt"
else
    cat > "$RESOURCES_DIR/license.txt" << 'LICENSE_EOF'
MITNC-1.0 License (https://github.com/the-shop/mitnc)

Copyright (c) 2026 qilang-project
LICENSE_EOF
fi

cat > "$RESOURCES_DIR/conclusion.html" << 'CONCLUSION_EOF'
<!DOCTYPE html>
<html>
<head>
    <meta charset="utf-8">
    <style>
        body { font-family: -apple-system, BlinkMacSystemFont, sans-serif; font-size: 13px; line-height: 1.6; }
        h1 { font-size: 18px; color: #2d7a4f; }
        pre { background: #f5f5f5; padding: 10px 12px; border-radius: 6px; font-size: 12px; }
    </style>
</head>
<body>
    <h1>安装完成</h1>
    <p>奇语编译器已安装到 <code>/usr/local/bin/qi</code>（中文别名 <code>奇</code>）。</p>
    <p>打开终端快速验证：</p>
    <pre>qi --version
qi new 我的应用 &amp;&amp; cd 我的应用
qi run 主程序.qi</pre>
    <p>官方文档与教程：<a href="https://qilang.org/">https://qilang.org/</a></p>
</body>
</html>
CONCLUSION_EOF

DISTRIBUTION_XML="$WORK_DIR/distribution.xml"
cat > "$DISTRIBUTION_XML" << DIST_EOF
<?xml version="1.0" encoding="utf-8"?>
<installer-gui-script minSpecVersion="2">
    <title>奇语编译器 Qi ${VERSION}</title>
    <welcome file="welcome.html"/>
    <license file="license.txt"/>
    <conclusion file="conclusion.html"/>
    <pkg-ref id="${PKG_IDENTIFIER}"/>
    <options customize="never" require-scripts="false" hostArchitectures="${HOST_ARCH}"/>
    <choices-outline>
        <line choice="default">
            <line choice="${PKG_IDENTIFIER}"/>
        </line>
    </choices-outline>
    <choice id="default"/>
    <choice id="${PKG_IDENTIFIER}" visible="false">
        <pkg-ref id="${PKG_IDENTIFIER}"/>
    </choice>
    <pkg-ref id="${PKG_IDENTIFIER}" version="${PKG_NUMERIC_VERSION}" onConclusion="none">qi-component.pkg</pkg-ref>
</installer-gui-script>
DIST_EOF

mkdir -p "$(dirname "$OUTPUT_PATH")"
PRODUCTBUILD_ARGS=(
    --distribution "$DISTRIBUTION_XML"
    --package-path "$WORK_DIR"
    --resources "$RESOURCES_DIR"
)
if [ -n "$SIGN_INSTALLER" ]; then
    PRODUCTBUILD_ARGS+=(--sign "$SIGN_INSTALLER" --timestamp)
fi
productbuild "${PRODUCTBUILD_ARGS[@]}" "$OUTPUT_PATH"

if [ -n "$SIGN_INSTALLER" ]; then
    pkgutil --check-signature "$OUTPUT_PATH"

    # 可选 Apple 公证 + 装订票据（stapler；Apple 要求 .pkg 必须先用 Developer ID Installer 签名）
    if [ -n "$NOTARIZE_PROFILE" ]; then
        print_info "提交 Apple 公证 (keychain-profile=$NOTARIZE_PROFILE)..."
        xcrun notarytool submit "$OUTPUT_PATH" --keychain-profile "$NOTARIZE_PROFILE" --wait
        xcrun stapler staple "$OUTPUT_PATH"
        xcrun stapler validate "$OUTPUT_PATH"
    elif [ -n "${APPLE_ASC_KEY_PATH:-}" ] && [ -n "${APPLE_ASC_KEY_ID:-}" ] && [ -n "${APPLE_ASC_ISSUER_ID:-}" ]; then
        print_info "提交 Apple 公证 (App Store Connect API Key)..."
        xcrun notarytool submit "$OUTPUT_PATH" \
            --key "$APPLE_ASC_KEY_PATH" \
            --key-id "$APPLE_ASC_KEY_ID" \
            --issuer "$APPLE_ASC_ISSUER_ID" \
            --wait
        xcrun stapler staple "$OUTPUT_PATH"
        xcrun stapler validate "$OUTPUT_PATH"
    elif [ -n "${APPLE_ID:-}" ] && [ -n "${APPLE_APP_PASSWORD:-}" ] && [ -n "${APPLE_TEAM_ID:-}" ]; then
        print_info "提交 Apple 公证 (Apple ID + Team ID)..."
        xcrun notarytool submit "$OUTPUT_PATH" \
            --apple-id "$APPLE_ID" \
            --password "$APPLE_APP_PASSWORD" \
            --team-id "$APPLE_TEAM_ID" \
            --wait
        xcrun stapler staple "$OUTPUT_PATH"
        xcrun stapler validate "$OUTPUT_PATH"
    fi
else
    print_info "未提供 Developer ID Installer 证书，跳过 .pkg 签名与公证（内部二进制仍按 --sign-app 签名）。"
fi

PKG_SIZE=$(ls -lh "$OUTPUT_PATH" | awk '{print $5}')
print_success "macOS PKG 生成成功: $OUTPUT_PATH ($PKG_SIZE)"
