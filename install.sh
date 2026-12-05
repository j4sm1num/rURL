#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# Copyright (C) 2026 The rurl authors
#
# rurl installer for Linux, macOS and BSD systems
# (FreeBSD, OpenBSD, NetBSD, DragonFly BSD).
#
# Builds rurl from this source tree with cargo and installs the binary.
# POSIX sh only: works with dash, ash/busybox, BSD sh, ksh, bash and zsh.
#
#   ./install.sh                     install to ~/.local/bin (or /usr/local/bin as root)
#   ./install.sh --prefix /opt/rurl  install to /opt/rurl/bin
#   ./install.sh --uninstall         remove the installed binary
#   ./install.sh --help
#
# Nothing is downloaded or installed system-wide unless you ask for it:
# the Rust toolchain is installed only with --install-rust, and sudo/doas is
# used only for the final copy, after confirmation.

set -eu

PROG=rurl
MSRV_MAJOR=1
MSRV_MINOR=88

PREFIX=""
BINDIR=""
UNINSTALL=0
NO_BUILD=0
RUN_TESTS=0
INSTALL_RUST=0
ASSUME_YES=0

TMP_FILE=""
PRIV=""

# ---- output helpers --------------------------------------------------------

if [ -t 2 ] && [ -z "${NO_COLOR:-}" ] && [ "${TERM:-dumb}" != "dumb" ]; then
    C_BOLD=$(printf '\033[1m'); C_RED=$(printf '\033[31m'); C_YEL=$(printf '\033[33m')
    C_GRN=$(printf '\033[32m'); C_OFF=$(printf '\033[0m')
else
    C_BOLD=""; C_RED=""; C_YEL=""; C_GRN=""; C_OFF=""
fi

say()  { printf '%s\n' "${C_BOLD}rurl-install:${C_OFF} $*" >&2; }
ok()   { printf '%s\n' "${C_GRN}rurl-install:${C_OFF} $*" >&2; }
warn() { printf '%s\n' "${C_YEL}rurl-install: warning:${C_OFF} $*" >&2; }
die()  { printf '%s\n' "${C_RED}rurl-install: error:${C_OFF} $*" >&2; exit 1; }

usage() {
    cat <<EOF
Install rurl from source (Linux, macOS, FreeBSD, OpenBSD, NetBSD, DragonFly).

Usage: ./install.sh [options]

Options:
  --prefix DIR      install into DIR/bin (default: \$HOME/.local, or /usr/local as root)
  --bindir DIR      install the binary into DIR exactly (overrides --prefix)
  --uninstall       remove a previously installed rurl binary
  --no-build        install the existing build in target/release (skip cargo build)
  --run-tests       run 'cargo test' before installing (needs loopback networking)
  --install-rust    install the Rust toolchain with rustup if it is missing
                    (Linux, macOS, FreeBSD; on OpenBSD/NetBSD use the package manager)
  -y, --yes         do not ask for confirmation
  -h, --help        show this help

Environment:
  CARGO_TARGET_DIR  honoured when locating the built binary
  NO_COLOR          disable colored output
EOF
}

# ---- argument parsing ------------------------------------------------------

need_arg() {
    [ $# -ge 2 ] && [ -n "$2" ] || die "option $1 requires an argument"
}

while [ $# -gt 0 ]; do
    case $1 in
        --prefix)       need_arg "$@"; PREFIX=$2; shift 2 ;;
        --prefix=*)     PREFIX=${1#*=}; shift ;;
        --bindir)       need_arg "$@"; BINDIR=$2; shift 2 ;;
        --bindir=*)     BINDIR=${1#*=}; shift ;;
        --uninstall)    UNINSTALL=1; shift ;;
        --no-build)     NO_BUILD=1; shift ;;
        --run-tests)    RUN_TESTS=1; shift ;;
        --install-rust) INSTALL_RUST=1; shift ;;
        -y|--yes)       ASSUME_YES=1; shift ;;
        -h|--help)      usage; exit 0 ;;
        *)              usage >&2; die "unknown option: $1" ;;
    esac
done

# ---- environment -------------------------------------------------------------

OS=$(uname -s)
case $OS in
    Linux|Darwin|FreeBSD|OpenBSD|NetBSD|DragonFly) ;;
    MINGW*|MSYS*|CYGWIN*|Windows_NT)
        die "on Windows run install.cmd (or install.ps1) instead" ;;
    *)
        die "unsupported operating system: $OS" ;;
esac

is_root() { [ "$(id -u)" -eq 0 ]; }

if [ -z "$BINDIR" ]; then
    if [ -z "$PREFIX" ]; then
        if is_root; then PREFIX=/usr/local; else PREFIX=${HOME:?HOME is not set}/.local; fi
    fi
    BINDIR=$PREFIX/bin
fi
case $BINDIR in
    /*) ;;
    *)  BINDIR=$(pwd)/$BINDIR ;;
esac
TARGET=$BINDIR/$PROG

# The source tree is the directory this script lives in.
SRC_DIR=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)

cleanup() {
    if [ -n "$TMP_FILE" ] && [ -e "$TMP_FILE" ]; then
        $PRIV rm -f -- "$TMP_FILE" 2>/dev/null || true
    fi
}
trap cleanup EXIT
trap 'cleanup; exit 130' INT
trap 'cleanup; exit 143' TERM

confirm() {
    [ "$ASSUME_YES" -eq 1 ] && return 0
    if [ ! -t 0 ]; then
        die "$1 - confirmation needed; re-run with --yes to proceed non-interactively"
    fi
    printf '%s [y/N] ' "${C_BOLD}rurl-install:${C_OFF} $1" >&2
    read -r answer || answer=""
    case $answer in
        y|Y|yes|YES|Yes) return 0 ;;
        *) return 1 ;;
    esac
}

have() { command -v "$1" >/dev/null 2>&1; }

# Distribution id from /etc/os-release, for package-manager hints.
linux_id() {
    if [ -r /etc/os-release ]; then
        # shellcheck disable=SC1091
        (. /etc/os-release && printf '%s %s\n' "${ID:-}" "${ID_LIKE:-}")
    fi
}

rust_hint() {
    case $OS in
        Darwin|Linux|FreeBSD|DragonFly)
            printf '%s\n' "install Rust with rustup (https://rustup.rs), or re-run with --install-rust" ;;
        OpenBSD)
            printf '%s\n' "install Rust with: doas pkg_add rust" ;;
        NetBSD)
            printf '%s\n' "install Rust with: pkgin install rust   (or build lang/rust from pkgsrc)" ;;
    esac
}

cc_hint() {
    case $OS in
        Darwin) printf '%s\n' "install the Command Line Tools: xcode-select --install" ;;
        FreeBSD|DragonFly) printf '%s\n' "the base system ships clang; if missing: pkg install llvm" ;;
        OpenBSD) printf '%s\n' "the base system ships clang (install the 'comp' set)" ;;
        NetBSD) printf '%s\n' "install the 'comp' set, or: pkgin install gcc12" ;;
        Linux)
            case " $(linux_id) " in
                *" debian "*|*" ubuntu "*) printf '%s\n' "sudo apt install build-essential" ;;
                *" fedora "*|*" rhel "*|*" centos "*) printf '%s\n' "sudo dnf install gcc make" ;;
                *" arch "*) printf '%s\n' "sudo pacman -S --needed base-devel" ;;
                *" alpine "*) printf '%s\n' "doas apk add build-base" ;;
                *" opensuse"*|*" suse "*) printf '%s\n' "sudo zypper install gcc make" ;;
                *) printf '%s\n' "install a C compiler (gcc or clang) with your package manager" ;;
            esac ;;
    esac
}

# ---- uninstall -----------------------------------------------------------------

# Find the nearest existing ancestor of a path (for permission checks).
existing_ancestor() {
    p=$1
    while [ ! -e "$p" ]; do
        p=$(dirname -- "$p")
    done
    printf '%s\n' "$p"
}

# Decide whether sudo/doas is needed to write into BINDIR.
choose_privilege() {
    # Creating, replacing and removing the file all need a writable directory.
    anc=$(existing_ancestor "$BINDIR")
    if [ -w "$anc" ]; then
        PRIV=""
        return
    fi
    if is_root; then
        die "cannot write to $BINDIR"
    fi
    if have sudo; then tool=sudo
    elif have doas; then tool=doas
    else die "no permission to write to $BINDIR and neither sudo nor doas is available; use --prefix \$HOME/.local"
    fi
    confirm "$BINDIR is not writable; use $tool for the copy step?" \
        || die "aborted; choose a writable location with --prefix"
    PRIV=$tool
}

is_rurl_binary() {
    [ -f "$1" ] && [ -x "$1" ] && "$1" --version 2>/dev/null | grep -q "^$PROG "
}

if [ "$UNINSTALL" -eq 1 ]; then
    if [ ! -e "$TARGET" ]; then
        say "nothing to remove: $TARGET does not exist"
        exit 0
    fi
    is_rurl_binary "$TARGET" || die "$TARGET does not look like rurl; refusing to remove it"
    choose_privilege
    confirm "remove $TARGET?" || die "aborted"
    $PRIV rm -f -- "$TARGET"
    ok "removed $TARGET"
    cfg=${XDG_CONFIG_HOME:-$HOME/.config}/rurl
    [ -d "$cfg" ] && say "your configuration in $cfg was kept"
    exit 0
fi

# ---- prerequisites -------------------------------------------------------------

[ -f "$SRC_DIR/Cargo.toml" ] && grep -q '^name = "rurl"' "$SRC_DIR/Cargo.toml" \
    || die "run this script from the rurl source tree (Cargo.toml not found next to it)"

say "system: $OS $(uname -m); installing to $TARGET"

install_rust() {
    case $OS in
        OpenBSD|NetBSD) die "rustup does not support $OS; $(rust_hint)" ;;
    esac
    have curl || have wget || die "curl or wget is required to download rustup"
    confirm "Rust is not installed. Download and run the official rustup installer from https://sh.rustup.rs?" \
        || die "aborted; $(rust_hint)"
    rustup_sh=$(mktemp "${TMPDIR:-/tmp}/rustup-init.XXXXXX")
    TMP_FILE=$rustup_sh
    if have curl; then
        curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs -o "$rustup_sh"
    else
        wget --https-only --secure-protocol=TLSv1_2 -qO "$rustup_sh" https://sh.rustup.rs
    fi
    sh "$rustup_sh" -y --profile minimal --no-modify-path
    rm -f -- "$rustup_sh"
    TMP_FILE=""
    # shellcheck disable=SC1091
    . "${CARGO_HOME:-$HOME/.cargo}/env"
}

if [ "$NO_BUILD" -eq 0 ]; then
    # rustup installs into ~/.cargo/bin, which may not be in PATH yet.
    if ! have cargo && [ -x "${CARGO_HOME:-$HOME/.cargo}/bin/cargo" ]; then
        PATH=${CARGO_HOME:-$HOME/.cargo}/bin:$PATH
        export PATH
    fi
    if ! have cargo; then
        if [ "$INSTALL_RUST" -eq 1 ]; then
            install_rust
        else
            die "cargo not found; $(rust_hint)"
        fi
    fi

    rust_version=$(rustc --version 2>/dev/null | awk '{print $2}')
    [ -n "$rust_version" ] || die "cannot determine the rustc version"
    major=${rust_version%%.*}
    rest=${rust_version#*.}
    minor=${rest%%.*}
    case $major$minor in
        *[!0-9]*|'') die "unexpected rustc version: $rust_version" ;;
    esac
    if [ "$major" -lt "$MSRV_MAJOR" ] || { [ "$major" -eq "$MSRV_MAJOR" ] && [ "$minor" -lt "$MSRV_MINOR" ]; }; then
        case $OS in
            OpenBSD|NetBSD) upd="upgrade the rust package" ;;
            *) upd="run: rustup update stable" ;;
        esac
        die "Rust $rust_version is too old; rurl needs $MSRV_MAJOR.$MSRV_MINOR or newer ($upd)"
    fi
    say "using Rust $rust_version"

    # aws-lc-sys (the TLS crypto library) compiles C code.
    have cc || have clang || have gcc || die "no C compiler found; $(cc_hint)"
    if [ "$OS" = Darwin ] && ! xcode-select -p >/dev/null 2>&1; then
        die "the Xcode Command Line Tools are missing; $(cc_hint)"
    fi
    case $OS in
        FreeBSD|OpenBSD|NetBSD|DragonFly)
            # No pre-generated aws-lc bindings for BSD targets: cmake and
            # libclang (for bindgen) are needed.
            if ! have cmake; then
                case $OS in
                    OpenBSD) pk="doas pkg_add cmake llvm" ;;
                    NetBSD) pk="pkgin install cmake clang" ;;
                    *) pk="pkg install cmake llvm" ;;
                esac
                warn "cmake not found; the TLS library build will probably need it ($pk)"
            fi ;;
    esac
fi

# ---- build ---------------------------------------------------------------------

TARGET_DIR=${CARGO_TARGET_DIR:-$SRC_DIR/target}
case $TARGET_DIR in
    /*) ;;
    *) TARGET_DIR=$SRC_DIR/$TARGET_DIR ;;
esac
BUILT=$TARGET_DIR/release/$PROG

if [ "$NO_BUILD" -eq 0 ]; then
    if is_root; then
        warn "building as root is not recommended; consider building as a user and installing with sudo/doas"
    fi
    if [ "$RUN_TESTS" -eq 1 ]; then
        say "running the test suite (cargo test --locked)"
        (cd "$SRC_DIR" && cargo test --locked)
    fi
    say "building (cargo build --release --locked); the first build takes a few minutes"
    (cd "$SRC_DIR" && cargo build --release --locked)
fi

[ -x "$BUILT" ] || die "built binary not found at $BUILT (run without --no-build)"
is_rurl_binary "$BUILT" || die "$BUILT does not run correctly"
NEW_VERSION=$("$BUILT" --version)

# ---- install -------------------------------------------------------------------

if [ -e "$TARGET" ] && ! is_rurl_binary "$TARGET"; then
    confirm "$TARGET exists and is not rurl; replace it?" || die "aborted"
fi

choose_privilege

$PRIV mkdir -p -- "$BINDIR"
# Copy to a temporary name in the same directory, then rename: the swap is
# atomic, so a running rurl or a concurrent shell never sees a partial file.
TMP_FILE=$BINDIR/.$PROG.install.$$
$PRIV cp -- "$BUILT" "$TMP_FILE"
$PRIV chmod 0755 "$TMP_FILE"
$PRIV mv -f -- "$TMP_FILE" "$TARGET"
TMP_FILE=""

is_rurl_binary "$TARGET" || die "installation check failed: $TARGET does not run"
ok "installed $NEW_VERSION to $TARGET"

# ---- PATH advice -----------------------------------------------------------------

case ":$PATH:" in
    *":$BINDIR:"*)
        found=$(command -v "$PROG" 2>/dev/null || true)
        if [ -n "$found" ] && [ "$found" != "$TARGET" ]; then
            warn "another rurl at $found comes first in PATH"
        fi ;;
    *)
        warn "$BINDIR is not in your PATH"
        shell_name=$(basename -- "${SHELL:-sh}")
        case $shell_name in
            zsh)  rc="~/.zshrc";  line="export PATH=\"$BINDIR:\$PATH\"" ;;
            bash) rc="~/.bashrc"; line="export PATH=\"$BINDIR:\$PATH\"" ;;
            fish) rc="";          line="fish_add_path $BINDIR" ;;
            csh|tcsh) rc="~/.cshrc"; line="set path = ($BINDIR \$path)" ;;
            *)    rc="~/.profile"; line="export PATH=\"$BINDIR:\$PATH\"" ;;
        esac
        if [ -n "$rc" ]; then
            say "add it with:  echo '$line' >> $rc"
        else
            say "add it with:  $line"
        fi ;;
esac
