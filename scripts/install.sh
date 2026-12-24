#!/usr/bin/env bash
# 从当前 gift 源码仓库构建并安装 gift / gift-tui。
# 可重复执行：目标二进制内容相同则跳过，否则原子替换。
set -euo pipefail

usage() {
    cat <<'EOF'
用法: scripts/install.sh [选项]

从当前 gift 源码仓库构建并安装 gift 与 gift-tui。

选项:
  --bin-dir DIR   安装目录；默认 $GIFT_BIN_DIR 或 $HOME/.local/bin
  --no-build      使用已有 target/release 产物，不执行 cargo build
  --dry-run       只显示计划，不构建、不写入（--check 同义）
  -h, --help      显示帮助

退出码: 0 成功或已是最新；1 预检/构建/安装失败；2 参数错误。
EOF
}

fail() {
    printf '错误: %s\n' "$*" >&2
    exit 1
}

usage_error() {
    printf '参数错误: %s\n' "$*" >&2
    usage >&2
    exit 2
}

TEMPS=()
cleanup() {
    if [ "${#TEMPS[@]}" -gt 0 ]; then
        rm -f -- "${TEMPS[@]}"
    fi
}
trap cleanup EXIT

BIN_DIR="${GIFT_BIN_DIR:-}"
NO_BUILD=0
DRY_RUN=0
while [ "$#" -gt 0 ]; do
    case "$1" in
        --bin-dir)
            [ "$#" -ge 2 ] || usage_error "--bin-dir 需要目录参数"
            BIN_DIR="$2"
            shift 2
            ;;
        --bin-dir=*)
            BIN_DIR="${1#*=}"
            shift
            ;;
        --no-build)
            NO_BUILD=1
            shift
            ;;
        --dry-run|--check)
            DRY_RUN=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            usage_error "未知参数 $1"
            ;;
    esac
done

if [ -z "$BIN_DIR" ]; then
    [ -n "${HOME:-}" ] || fail "HOME 未设置；请用 --bin-dir 指定安装目录"
    BIN_DIR="$HOME/.local/bin"
fi
case "$BIN_DIR" in
    "~")
        [ -n "${HOME:-}" ] || fail "HOME 未设置；无法展开 ~"
        BIN_DIR="$HOME"
        ;;
    "~/"*)
        [ -n "${HOME:-}" ] || fail "HOME 未设置；无法展开 ~/"
        BIN_DIR="$HOME/${BIN_DIR#\~/}"
        ;;
esac

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd -P)
[ -f "$REPO_ROOT/Cargo.toml" ] || fail "脚本不在 gift 源码仓库中：$REPO_ROOT"
[ -f "$REPO_ROOT/crates/gift-cli/Cargo.toml" ] || fail "缺少 crates/gift-cli/Cargo.toml"
[ -f "$REPO_ROOT/crates/gift-tui/Cargo.toml" ] || fail "缺少 crates/gift-tui/Cargo.toml"

if [ -e "$BIN_DIR" ] && [ ! -d "$BIN_DIR" ]; then
    fail "安装目录不是目录：$BIN_DIR"
fi
if [ "$DRY_RUN" -eq 0 ]; then
    mkdir -p -- "$BIN_DIR" || fail "无法创建安装目录：$BIN_DIR"
    [ -w "$BIN_DIR" ] || fail "安装目录不可写：$BIN_DIR"
fi
if [ -d "$BIN_DIR" ]; then
    BIN_DIR=$(CDPATH= cd -- "$BIN_DIR" && pwd -P)
fi

for name in gift gift-tui; do
    dest="$BIN_DIR/$name"
    if [ -d "$dest" ]; then
        fail "目标路径是目录，拒绝覆盖：$dest"
    fi
done

if [ -n "${CARGO_TARGET_DIR:-}" ]; then
    case "$CARGO_TARGET_DIR" in
        /*) TARGET_DIR="$CARGO_TARGET_DIR" ;;
        *) TARGET_DIR="$REPO_ROOT/$CARGO_TARGET_DIR" ;;
    esac
else
    TARGET_DIR="$REPO_ROOT/target"
fi
RELEASE_DIR="$TARGET_DIR/release"
CARGO_BIN="${CARGO:-cargo}"

if [ "$NO_BUILD" -eq 0 ]; then
    command -v "$CARGO_BIN" >/dev/null 2>&1 || fail "找不到 Cargo：$CARGO_BIN"
fi

if [ "$NO_BUILD" -eq 0 ]; then
    if [ "$DRY_RUN" -eq 1 ]; then
        printf '[dry-run] 将执行: (cd %s && %s build --release --locked -p gift-cli -p gift-tui)\n' \
            "$REPO_ROOT" "$CARGO_BIN"
    else
        (cd "$REPO_ROOT" && "$CARGO_BIN" build --release --locked -p gift-cli -p gift-tui) \
            || fail "cargo build 失败"
    fi
fi

ACTION_NAMES=()
ACTION_SRCS=()
ACTION_DSTS=()
ACTION_TMPS=()

for name in gift gift-tui; do
    src="$RELEASE_DIR/$name"
    dst="$BIN_DIR/$name"

    if [ "$DRY_RUN" -eq 1 ] && [ "$NO_BUILD" -eq 0 ] && [ ! -x "$src" ]; then
        printf '[dry-run] 将构建并安装: %s\n' "$dst"
        continue
    fi
    [ -f "$src" ] || fail "构建产物不存在：$src"
    [ -x "$src" ] || fail "构建产物不可执行：$src"

    if [ -f "$dst" ] && cmp -s -- "$src" "$dst"; then
        if [ "$DRY_RUN" -eq 0 ]; then
            [ -x "$dst" ] || fail "已安装文件不可执行：$dst"
            "$dst" --version >/dev/null 2>&1 || fail "已安装文件无法执行：$dst"
            printf '已是最新，跳过: %s\n' "$dst"
        else
            printf '[dry-run] 已是最新: %s\n' "$dst"
        fi
        continue
    fi

    if [ "$DRY_RUN" -eq 1 ]; then
        if [ -e "$dst" ] || [ -L "$dst" ]; then
            printf '[dry-run] 将替换: %s\n' "$dst"
        else
            printf '[dry-run] 将安装: %s\n' "$dst"
        fi
        continue
    fi
    ACTION_NAMES+=("$name")
    ACTION_SRCS+=("$src")
    ACTION_DSTS+=("$dst")
done

if [ "$DRY_RUN" -eq 1 ]; then
    exit 0
fi

if [ "${#ACTION_NAMES[@]}" -eq 0 ]; then
    printf '没有需要更新的二进制\n'
    exit 0
fi

for i in "${!ACTION_NAMES[@]}"; do
    name="${ACTION_NAMES[$i]}"
    src="${ACTION_SRCS[$i]}"
    if ! tmp=$(mktemp "${BIN_DIR}/.${name}.XXXXXX"); then
        fail "无法创建临时文件：$BIN_DIR"
    fi
    TEMPS+=("$tmp")
    cp -- "$src" "$tmp" || fail "复制失败：$src -> $tmp"
    chmod 0755 -- "$tmp" || fail "设置权限失败：$tmp"
    cmp -s -- "$src" "$tmp" || fail "临时文件内容校验失败：$tmp"
    ACTION_TMPS+=("$tmp")
done

for i in "${!ACTION_NAMES[@]}"; do
    src="${ACTION_SRCS[$i]}"
    dst="${ACTION_DSTS[$i]}"
    tmp="${ACTION_TMPS[$i]}"
    mv -f -- "$tmp" "$dst" || fail "替换失败：$dst"
    cmp -s -- "$src" "$dst" || fail "安装后内容校验失败：$dst"
    [ -x "$dst" ] || fail "安装后文件不可执行：$dst"
    "$dst" --version >/dev/null 2>&1 || fail "安装后文件无法执行：$dst"
    printf '已安装: %s\n' "$dst"
done

case ":${PATH:-}:" in
    *":$BIN_DIR:"*) ;;
    *)
        printf '提示: %s 不在 PATH 中；将 export PATH="%s:$PATH" 加入 shell 配置\n' \
            "$BIN_DIR" "$BIN_DIR" >&2
        ;;
esac
