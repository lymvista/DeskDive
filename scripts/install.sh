#!/bin/sh
set -eu

version=${DESKDIVE_VERSION:-latest}
bin=${DESKDIVE_INSTALL_DIR:-${XDG_BIN_HOME:-$HOME/.local/bin}}
repo=https://github.com/lymvista/DeskDive
if [ "$version" = latest ]; then
    base=${DESKDIVE_BASE_URL:-$repo/releases/latest/download}
else
    base=${DESKDIVE_BASE_URL:-$repo/releases/download/$version}
fi

# Installer messages follow the system language (Vietnamese or English).
case "${LC_ALL:-${LANG:-}}" in
    vi|vi_*|vi-*)
        msg_unsupported_os='Hệ điều hành không được hỗ trợ'
        msg_unsupported_arch='Kiến trúc không được hỗ trợ'
        msg_is_directory='là một thư mục'
        msg_install_curl='Hãy cài curl hoặc wget để tải DeskDive.'
        msg_no_sums='Không tải được SHA256SUMS.'
        msg_bad_sums='Thiếu mục SHA256SUMS cho %s hoặc mục đó không hợp lệ.\n'
        msg_install_sha='Hãy cài sha256sum hoặc shasum để xác minh bản tải.'
        msg_sha_mismatch='SHA256 của %s không khớp.\n'
        msg_sha_verified='Đã xác minh SHA256: %s\n'
        msg_expected_one='%s phải chứa đúng một tệp thực thi deskdive.\n'
        msg_no_download='Không tải được %s.\n'
        msg_no_prebuilt='Không có bản dựng sẵn cho %s ở phiên bản %s.\n'
        msg_building='Không có bản %s. Đang dựng DeskDive bằng Cargo.\n'
        msg_empty='Tệp thực thi tải về có kích thước 0.'
        msg_installed='Đã cài DeskDive tại %s/deskdive\n'
        msg_not_on_path="Thư mục cài đặt chưa có trong PATH. Chạy:\nexport PATH='%s':\$PATH\n"
        msg_next='Bước tiếp theo: deskdive doctor\n'
        ;;
    *)
        msg_unsupported_os='Unsupported operating system'
        msg_unsupported_arch='Unsupported architecture'
        msg_is_directory='is a directory'
        msg_install_curl='Install curl or wget to download DeskDive.'
        msg_no_sums='Could not download SHA256SUMS.'
        msg_bad_sums='Missing or invalid SHA256SUMS entry for %s.\n'
        msg_install_sha='Install sha256sum or shasum to verify the download.'
        msg_sha_mismatch='SHA256 mismatch for %s.\n'
        msg_sha_verified='SHA256 verified: %s\n'
        msg_expected_one='Expected one deskdive executable in %s.\n'
        msg_no_download='Could not download %s.\n'
        msg_no_prebuilt='No prebuilt archive available for %s at %s.\n'
        msg_building='No %s available. Building DeskDive with Cargo.\n'
        msg_empty='The downloaded executable is empty.'
        msg_installed='Installed %s/deskdive\n'
        msg_not_on_path="Install directory is not on PATH. Run:\nexport PATH='%s':\$PATH\n"
        msg_next='Next step: deskdive doctor\n'
        ;;
esac

fail() {
    printf 'DeskDive: %s\n' "$1" >&2
    exit 1
}

case "$(uname -s)" in
    Linux) platform=unknown-linux-gnu ;;
    Darwin) platform=apple-darwin ;;
    *) fail "$msg_unsupported_os: $(uname -s)" ;;
esac
case "$(uname -m)" in
    x86_64|amd64) arch=x86_64 ;;
    arm64|aarch64) arch=aarch64 ;;
    *) fail "$msg_unsupported_arch: $(uname -m)" ;;
esac
asset=deskdive-$arch-$platform.tar.gz
mkdir -p "$bin"
bin=$(CDPATH='' cd "$bin" && pwd)
[ ! -d "$bin/deskdive" ] || fail "$bin/deskdive $msg_is_directory"
stage=$(mktemp -d "$bin/.deskdive.XXXXXXXX")
trap 'rm -rf "$stage"' 0
trap 'exit 1' HUP INT TERM

# Only an absent release asset permits a source build. A transport error or
# a missing checksum must never turn a failed verification into an install.
fetch() {
    url=${base%/}/$1
    if command -v curl >/dev/null 2>&1; then
        if code=$(curl -fsSL -o "$stage/$1" -w '%{http_code}' "$url"); then
            return 0
        fi
    elif command -v wget >/dev/null 2>&1; then
        if wget -S -O "$stage/$1" "$url" 2>"$stage/response"; then
            return 0
        fi
        code=$(awk '/^[[:space:]]*HTTP\// {code=$2} END {print code}' "$stage/response")
    else
        fail "$msg_install_curl"
    fi
    case "$code" in
        404|410) return 44 ;;
        *) return 1 ;;
    esac
}

if fetch "$asset"; then
    fetch SHA256SUMS || fail "$msg_no_sums"
    expected=$(awk -v name="$asset" '
        { sub(/\r$/, ""); sub(/^\*/, "", $2); sub(/^\.\//, "", $2) }
        NF == 2 && $2 == name { n++; hash=tolower($1) }
        END { if (n != 1 || length(hash) != 64 || hash ~ /[^0-9a-f]/) exit 1; print hash }
    ' "$stage/SHA256SUMS") || fail "$(printf "$msg_bad_sums" "$asset")"
    if command -v sha256sum >/dev/null 2>&1; then
        actual=$(sha256sum <"$stage/$asset")
    elif command -v shasum >/dev/null 2>&1; then
        actual=$(shasum -a 256 <"$stage/$asset")
    else
        fail "$msg_install_sha"
    fi
    [ "${actual%% *}" = "$expected" ] || fail "$(printf "$msg_sha_mismatch" "$asset")"
    printf "$msg_sha_verified" "$asset"
    # Extract only the binary, whether at the root or in a release directory.
    tar -tzf "$stage/$asset" >"$stage/contents"
    entry=$(awk -F/ '$NF == "deskdive" { n++; file=$0 } END { if (n != 1) exit 1; print file }' "$stage/contents") ||
        fail "$(printf "$msg_expected_one" "$asset")"
    tar -xOzf "$stage/$asset" -- "$entry" >"$stage/deskdive"
else
    status=$?
    [ "$status" = 44 ] || fail "$(printf "$msg_no_download" "$asset")"
    if [ "${DESKDIVE_NO_BUILD:-0}" = 1 ] || ! command -v cargo >/dev/null 2>&1; then
        fail "$(printf "$msg_no_prebuilt" "$arch-$platform" "$version")"
    fi
    printf "$msg_building" "$asset" >&2
    set -- install --locked --git "$repo" --root "$stage/build"
    if [ "$version" != latest ]; then set -- "$@" --tag "$version"; fi
    cargo "$@"
    mv "$stage/build/bin/deskdive" "$stage/deskdive"
fi

[ -s "$stage/deskdive" ] || fail "$msg_empty"
chmod 755 "$stage/deskdive"
mv -f "$stage/deskdive" "$bin/deskdive"
printf "$msg_installed" "$bin"
case ":${PATH:-}:" in
    *":$bin:"*) ;;
    *)
        quoted=$(printf '%s' "$bin" | sed "s/'/'\\\\''/g")
        printf "$msg_not_on_path" "$quoted" >&2
        ;;
esac
printf "$msg_next"
