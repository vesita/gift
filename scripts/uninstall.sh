#!/usr/bin/env bash
# 只卸载 gift / gift-tui 二进制；不删除 .gift 控制目录或项目数据。
# 可重复执行：二进制已不存在时返回成功。
set -euo pipefail

usage() {
    cat <<'EOF'
用法: scripts/uninstall.sh [选项]

从指定目录移除 gift 与 gift-tui 二进制，不改动任何控制目录或项目数据。

选项:
  --bin-dir DIR   安装目录；默认 $GIFT_BIN_DIR 或 $HOME/.local/bin
  --dry-run       只显示计划，不删除（--check 同义）
  -h, --help      显示帮助

退出码: 0 成功或本来就没有；1 预检/删除失败；2 参数错误。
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

BIN_DIR="${GIFT_BIN_DIR:-}"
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

if [ ! -e "$BIN_DIR" ] && [ ! -L "$BIN_DIR" ]; then
    printf '安装目录不存在，无需卸载: %s\n' "$BIN_DIR"
    exit 0
fi
[ -d "$BIN_DIR" ] || fail "安装路径不是目录：$BIN_DIR"
if [ "$DRY_RUN" -eq 0 ]; then
    [ -w "$BIN_DIR" ] || fail "安装目录不可写：$BIN_DIR"
fi
BIN_DIR=$(CDPATH= cd -- "$BIN_DIR" && pwd -P)

REMOVED=0
for name in gift gift-tui; do
    path="$BIN_DIR/$name"
    if [ -d "$path" ]; then
        fail "目标路径是目录，拒绝删除：$path"
    fi
    if [ ! -e "$path" ] && [ ! -L "$path" ]; then
        printf '未安装，跳过: %s\n' "$path"
        continue
    fi
    if [ ! -f "$path" ] && [ ! -L "$path" ]; then
        fail "目标不是普通文件或符号链接，拒绝删除：$path"
    fi
    if [ "$DRY_RUN" -eq 1 ]; then
        printf '[dry-run] 将删除: %s\n' "$path"
        REMOVED=$((REMOVED + 1))
        continue
    fi
    rm -f -- "$path" || fail "删除失败：$path"
    if [ -e "$path" ] || [ -L "$path" ]; then
        fail "删除后路径仍存在：$path"
    fi
    printf '已删除: %s\n' "$path"
    REMOVED=$((REMOVED + 1))
done

if [ "$REMOVED" -eq 0 ]; then
    printf '没有可卸载的 gift 二进制\n'
else
    printf '控制目录 .gift 与项目数据未改动\n'
fi
