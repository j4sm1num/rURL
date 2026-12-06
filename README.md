# rURL

A safe, fast and reliable command-line HTTP client written in Rust, with an httpie-style syntax. The command is `rurl`.
Built on `tokio` + `hyper` 1.x + `rustls`, with no OpenSSL and no `unsafe` code in the project itself.

```sh
rurl example.org/api                              # GET, https by default
rurl POST :8080/users name=Ann age:=31            # JSON body -> http://localhost:8080/users
rurl -f POST httpbin.org/post comment=hello       # form
rurl httpbin.org/post avatar@me.png               # multipart, the file is streamed
rurl -d https://example.org/file.iso              # download to a file
rurl -o out.iso -c https://example.org/file.iso   # resume a download
rurl -v --follow --timeout 30s example.org        # full exchange + redirects
```

## Installation

The scripts build `rurl` from source (`cargo build --release --locked`) and install the binary.
You need Rust 1.88 or newer and a C compiler, because the aws-lc TLS library contains C code.

**Linux, macOS, FreeBSD, OpenBSD, NetBSD, DragonFly** (POSIX `sh`, bash is not required):

```sh
./install.sh                         # into ~/.local/bin (as root: /usr/local/bin)
./install.sh --prefix /opt/rurl      # into /opt/rurl/bin
./install.sh --uninstall             # remove
./install.sh --help                  # all options: --bindir, --no-build, --run-tests, --install-rust, --yes
```

**Windows** (PowerShell 5.1 or 7):

```bat
install.cmd                          :: into %LOCALAPPDATA%\Programs\rurl\bin and adds it to the user PATH
install.cmd -Prefix C:\Tools\rurl -Yes
install.cmd -Uninstall               :: removes the binary and the PATH entry
```

You can also run `.\install.ps1` directly. Options: `-NoBuild`, `-RunTests`, `-InstallRust`, `-NoModifyPath`, `-Yes`.
The default location does not need administrator rights.

How the scripts behave:

- **No hidden actions.** Nothing is downloaded unless you pass `--install-rust` / `-InstallRust`
  (not available on OpenBSD and NetBSD, where rustup is unsupported).
  On Windows the rustup installer is checked against its published SHA-256.
  `sudo`/`doas` is used only for the copy step, and only after you confirm.
  `install.sh` never edits shell profiles; it only prints the line to add to `PATH`.
  `install.ps1` adds the directory to the user `PATH` unless you pass `-NoModifyPath`.
- **Safe replacement.** The binary is copied to a temporary file next to the target and atomically renamed.
  An existing file named `rurl` that is not rURL is never replaced or removed without confirmation.
- **Clear errors.** The scripts check the Rust version and look for a C compiler (Xcode CLT, build-essential, VC++ Build Tools).
  If something is missing, they print the command that installs it on your OS.

Prerequisites:

| OS | What to install |
|---|---|
| Debian/Ubuntu | `build-essential`, Rust via rustup |
| Fedora/RHEL | `gcc make`, Rust via rustup |
| Arch | `base-devel`, Rust via rustup |
| Alpine | `build-base`, Rust via rustup or `apk add rust cargo` |
| macOS | `xcode-select --install`, Rust via rustup |
| FreeBSD | `pkg install rust cmake llvm` |
| OpenBSD | `pkg_add rust cmake llvm` (rustup is not supported) |
| NetBSD | `pkgin install rust cmake clang` |
| Windows | Visual C++ Build Tools, Rust via rustup (`winget install Rustlang.Rustup`); NASM optional; on ARM64 also LLVM (`winget install LLVM.LLVM`) |

aws-lc ships no pre-generated bindings for the BSDs, so `cmake` and `libclang` are required there.

## Syntax

`rurl [METHOD] URL [ITEM...]`. The method is optional: `GET` without data, `POST` with data.
A URL without a scheme uses `https://` (see `--default-scheme`); `:8080/path` is shorthand for `http://localhost:8080/path`.

| Item | Meaning |
|---|---|
| `Name:Value` / `Name:` / `Name;` | header / remove a default header / header with an empty value |
| `key==value` | query parameter |
| `key=value`, `key=@file` | string field (JSON or form) |
| `key:=json`, `key:=@file.json` | raw JSON value |
| `field@path[;type=mime]` | file upload (implies `--multipart`) |

Use `\` to escape a separator character. Data items are sent as JSON by default;
`-f` sends a URL-encoded form, `--multipart` sends multipart/form-data,
and `--raw DATA|@file|@-` sends a raw body.

For the full list of flags, run `rurl --help`.

## Secure by default

- **TLS:** rustls (aws-lc-rs), the system certificate store and OS policy (`rustls-platform-verifier`), TLS 1.2 or newer (`--tls-min 1.3` to raise it), 0-RTT disabled.
  `--verify=<ca.pem>` sets a custom CA, and `--pin sha256//…` enables public-key pinning.
  `--verify=no` always prints a warning and is not allowed in the config file.
- **Redirects:** not followed by default; `-F` / `--follow` enables them (up to 10, see `--max-redirects`).
  Downgrades from https to http are refused unless `--allow-insecure-redirect` is given.
  `Authorization`, `Cookie` and `Proxy-Authorization` are dropped when the origin changes.
- **Secrets:** passwords are kept in `SecretString` and zeroed when freed. Printed output masks credentials and cookies (`Basic ****`, `Set-Cookie: sid=****; Path=/`) unless `--show-secrets` is given.
  If `-a user` has no password, rURL prompts for it on the terminal; `-a @FILE` and `RURL_AUTH` keep credentials out of the command line.
  With `--netrc`, credentials come from `~/.netrc` (or `$NETRC`); on Unix the file is ignored if anyone but its owner can access it (`chmod 600`).
- **Terminal:** escape sequences from the server (ANSI/OSC, C1, bidi) are escaped. Binary data is not written to a terminal.
- **Files:** a file name from `Content-Disposition` is reduced to a safe basename (`../../x` becomes `x`).
  Existing files are never overwritten: `-d` picks `name-1.ext`, and `-o` requires `--overwrite`.
  Data is written to `.name.rurl-part`, then `fsync`ed and atomically moved into place. On error or Ctrl-C the partial file is removed.
  Error responses (non-2xx) are not saved to the file.
  `-o -` writes the body to stdout, and devices such as `/dev/null` are written in place, never replaced.
- **Limits:** header size, `--max-filesize`, `--max-decoded-size` (1 GiB when printing to a terminal),
  and decompression-bomb protection (`--max-compression-ratio`, 1000 by default once past 64 MiB).
- **Proxies:** `http_proxy`/`https_proxy`/`all_proxy`/`no_proxy` are supported (domains, CIDR, `*`); proxies must be `http://`.
  In a CGI environment `HTTP_PROXY` is ignored (httpoxy).

## Exit codes

| Code | Meaning | Code | Meaning |
|---|---|---|---|
| 0 | success | 6 | DNS / connection / proxy |
| 1 | other error | 7 | TLS |
| 2 | usage error | 8 | timeout |
| 3/4/5 | HTTP 3xx/4xx/5xx (with `--check-status`, or when a download is not saved) | 9 | redirect |
| 10 | size limit exceeded | 130 | Ctrl-C |

`rurl … | head` exits with code 0 and prints no "Broken pipe" message.

## Configuration

The config file is `$RURL_CONFIG`, else `$XDG_CONFIG_HOME/rurl/config.toml`,
else `~/.config/rurl/config.toml` (`%APPDATA%\rurl\config.toml` on Windows):

```toml
default_options = ["--follow", "--timeout=30s"]
```

Only options (and their values) are allowed; the same option given on the command line overrides the config value.
Options that weaken security (`--verify=no`, `--allow-insecure-redirect`, `--show-secrets`) are rejected here.
`--ignore-config` skips the config file.

## Development

```sh
cargo test                       # unit and end-to-end tests (local h1/h2/TLS server)
cargo clippy --all-targets -- -D warnings
cargo deny check                 # advisories, licenses, sources
cargo +nightly fuzz run json_format   # needs cargo-fuzz; targets: request_items, json_format, sanitize, download_filename, netrc
```

Pipeline: `cli` (arguments, request items, URL, config) → `request` (body, authentication, netrc) → `client` (pool, redirects, retry, timings) → `net` (DNS, Happy Eyeballs, proxy, TLS) → `response` (decompression, limits, downloads) → `output` (printing, JSON, sanitization, progress).

## License

rURL is distributed under the terms of the GNU General Public License, version 3 only (`GPL-3.0-only`).
The full license text is in [LICENSE](LICENSE).
