# rurl

Безопасный, быстрый и надёжный HTTP-клиент для командной строки на Rust, с синтаксисом в духе httpie.
Работает поверх `tokio` + `hyper` 1.x + `rustls`, без OpenSSL и без `unsafe` в коде проекта.

```sh
rurl example.org/api                          # GET, https по умолчанию
rurl POST :8080/users name=Ann age:=31        # JSON-тело → http://localhost:8080/users
rurl -f POST httpbin.org/post comment=hello   # форма
rurl httpbin.org/post avatar@me.png           # multipart, файл отправляется потоком
rurl -d https://example.org/file.iso          # загрузка в файл
rurl -o out.iso -c https://example.org/file.iso   # докачка
rurl -v --follow --timeout 30s example.org    # весь обмен + редиректы
```

## Установка

Скрипты собирают `rurl` из исходников (`cargo build --release --locked`) и ставят бинарник.
Нужны Rust ≥ 1.88 и C-компилятор: TLS-библиотека aws-lc содержит C-код.

**Linux, macOS, FreeBSD, OpenBSD, NetBSD, DragonFly** (POSIX `sh`, bash не нужен):

```sh
./install.sh                         # в ~/.local/bin (под root — в /usr/local/bin)
./install.sh --prefix /opt/rurl      # в /opt/rurl/bin
./install.sh --uninstall             # удалить
./install.sh --help                  # все опции: --bindir, --no-build, --run-tests, --install-rust, --yes
```

**Windows** (PowerShell 5.1 или 7):

```bat
install.cmd                          :: в %LOCALAPPDATA%\Programs\rurl\bin, добавляет путь в PATH пользователя
install.cmd -Prefix C:\Tools\rurl -Yes
install.cmd -Uninstall               :: удаляет бинарник и запись в PATH
```

Можно запустить и напрямую: `.\install.ps1`. Опции: `-NoBuild`, `-RunTests`, `-InstallRust`, `-NoModifyPath`, `-Yes`.

Как ведут себя скрипты:

- **Без скрытых действий.** Ничего не скачивается без явного `--install-rust` / `-InstallRust`.
  Установщик rustup на Windows сверяется с опубликованной SHA-256.
  `sudo`/`doas` используется только для шага копирования и только после подтверждения.
  Профили shell не меняются, скрипт лишь подсказывает строку для `PATH`.
- **Безопасная замена.** Бинарник копируется во временный файл рядом с целью и атомарно переименовывается.
  Чужой файл с именем `rurl` не заменяется и не удаляется без подтверждения.
- **Понятные ошибки.** Проверяются версия Rust и наличие C-компилятора (Xcode CLT, build-essential, VC++ Build Tools).
  Если чего-то нет, скрипт показывает команду установки для вашей ОС.

Что нужно поставить заранее:

| ОС | Что поставить |
|---|---|
| Debian/Ubuntu | `build-essential`, Rust через rustup |
| Fedora/RHEL | `gcc make`, Rust через rustup |
| Alpine | `build-base`, Rust через rustup или `apk add rust cargo` |
| macOS | `xcode-select --install`, Rust через rustup |
| FreeBSD | `pkg install rust cmake llvm` |
| OpenBSD | `pkg_add rust cmake llvm` (rustup не поддерживается) |
| NetBSD | `pkgin install rust cmake clang` |
| Windows | Visual C++ Build Tools, Rust через rustup (`winget install Rustlang.Rustup`); NASM по желанию |

На BSD для aws-lc нет заранее сгенерированных bindings, поэтому там нужны `cmake` и `libclang`.

## Синтаксис

`rurl [METHOD] URL [ITEM...]`. Метод можно не указывать: без данных это `GET`, с данными `POST`.

| Элемент | Значение |
|---|---|
| `Name:Value` / `Name:` / `Name;` | заголовок / удалить заголовок по умолчанию / пустой заголовок |
| `key==value` | query-параметр |
| `key=value`, `key=@file` | строковое поле (JSON или форма) |
| `key:=json`, `key:=@file.json` | сырое JSON-значение |
| `field@path[;type=mime]` | файл (multipart) |

Полный список флагов: `rurl --help`.

## Безопасность по умолчанию

- **TLS:** rustls (aws-lc-rs), системное хранилище сертификатов и политика ОС (`rustls-platform-verifier`), TLS ≥ 1.2, 0-RTT выключен.
  `--verify=<ca.pem>` задаёт свой CA, `--pin sha256//…` включает пиннинг ключа.
  `--verify=no` всегда печатает предупреждение, а в конфиг-файле запрещён.
- **Редиректы:** по умолчанию не выполняются, `-F` их включает (максимум 10). Даунгрейд https→http запрещён.
  При смене origin `Authorization`, `Cookie` и `Proxy-Authorization` удаляются.
- **Секреты:** пароли хранятся в `SecretString` и обнуляются при освобождении. В выводе они маскируются (`Basic ****`).
  Без пароля в `-a user` он запрашивается с терминала. `.netrc` читается только с правами 0600.
- **Терминал:** escape-последовательности сервера (ANSI/OSC, C1, bidi) экранируются. Бинарные данные в терминал не выводятся.
- **Файлы:** имя из `Content-Disposition` сводится к безопасному basename (`../../x` превращается в `x`).
  Существующие файлы не перезаписываются: `-d` подбирает `name-1.ext`, `-o` требует `--overwrite`.
  Запись идёт в `.name.rurl-part`, затем `fsync` и атомарный перенос. При ошибке или Ctrl-C частичный файл удаляется.
  Ответы с ошибкой (не 2xx) в файл не сохраняются.
- **Лимиты:** размер заголовков, `--max-filesize`, `--max-decoded-size` (1 ГиБ при выводе в терминал),
  защита от decompression bomb (`--max-compression-ratio`).
- **Прокси:** поддерживаются `http_proxy`/`https_proxy`/`all_proxy`/`no_proxy` (домены, CIDR, `*`).
  В CGI-окружении `HTTP_PROXY` игнорируется (httpoxy).

## Коды выхода

| Код | Значение | Код | Значение |
|---|---|---|---|
| 0 | успех | 6 | DNS / соединение / прокси |
| 1 | прочая ошибка | 7 | TLS |
| 2 | ошибка аргументов | 8 | таймаут |
| 3/4/5 | HTTP 3xx/4xx/5xx (с `--check-status`, а также при неудачной загрузке) | 9 | редирект |
| 10 | превышен лимит размера | 130 | Ctrl-C |

`rurl … | head` завершается с кодом 0 и без сообщения «Broken pipe».

## Конфигурация

Файл `$RURL_CONFIG`, или `$XDG_CONFIG_HOME/rurl/config.toml`, или `~/.config/rurl/config.toml`:

```toml
default_options = ["--follow", "--timeout=30s"]
```

`--ignore-config` отключает конфиг.

## Разработка

```sh
cargo test                       # модульные и сквозные тесты (локальный h1/h2/TLS сервер)
cargo clippy --all-targets -- -D warnings
cargo deny check                 # уязвимости, лицензии, источники
cargo +nightly fuzz run json_format   # фаззинг: request_items, json_format, sanitize, download_filename, netrc
```

Конвейер: `cli` (аргументы, элементы запроса, URL, конфиг) → `request` (тело, аутентификация, netrc) → `client` (пул, редиректы, retry, тайминги) → `net` (DNS, Happy Eyeballs, прокси, TLS) → `response` (распаковка, лимиты, загрузки) → `output` (печать, JSON, санитизация, прогресс).

## Лицензия

rurl распространяется на условиях GNU General Public License версии 3 (только этой версии, `GPL-3.0-only`).
Полный текст лицензии находится в файле [LICENSE](LICENSE).
