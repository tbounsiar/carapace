# Carapace

[![CI](https://github.com/tbounsiar/carapace/actions/workflows/ci.yml/badge.svg)](https://github.com/tbounsiar/carapace/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/tbounsiar/carapace)](https://github.com/tbounsiar/carapace/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Carapace is a free, open source toolbox for developers on Windows, macOS and Linux. Its tools share one window, one tree of projects and collections, and one set of variables and environments.

Today it has an SSH and SFTP client (terminal tabs, a dual-pane file explorer, SSH key management) and a client for saved HTTP requests. More tools are planned and will plug into the same projects and variables. Passwords, passphrases and secret variables (tokens, API keys) live in the operating system's keychain, and SSH host keys are always verified. A token typed as a literal header or query value in a request is stored as-is in `data.json`: use a secret variable instead.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/overview-dark.png">
  <img alt="A project with its hosts grouped in collections" src="docs/images/overview-light.png">
</picture>

## Download

Pick your operating system and processor. Each link downloads the latest release.

| OS | x64 (Intel / AMD) | ARM64 |
| - | - | - |
| **Windows** | [carapace-windows-x64.exe](https://github.com/tbounsiar/carapace/releases/latest/download/carapace-windows-x64.exe) | [carapace-windows-arm64.exe](https://github.com/tbounsiar/carapace/releases/latest/download/carapace-windows-arm64.exe) |
| **macOS** | [carapace-macos-x64](https://github.com/tbounsiar/carapace/releases/latest/download/carapace-macos-x64) | [carapace-macos-arm64](https://github.com/tbounsiar/carapace/releases/latest/download/carapace-macos-arm64) |
| **Linux** | [carapace-linux-x64](https://github.com/tbounsiar/carapace/releases/latest/download/carapace-linux-x64) | [carapace-linux-arm64](https://github.com/tbounsiar/carapace/releases/latest/download/carapace-linux-arm64) |

Each file is the app itself, a single program with nothing to install. Checksums of every file: [SHA256SUMS.txt](https://github.com/tbounsiar/carapace/releases/latest/download/SHA256SUMS.txt). Older versions are on the [Releases page](https://github.com/tbounsiar/carapace/releases).

<details>
<summary>Which one do I need?</summary>

- **Windows x64 or ARM64**: open Settings > System > About and look at "System type". "ARM-based processor" means ARM64; anything else is x64.
- **macOS Apple Silicon or Intel**: open the Apple menu > About This Mac. "Chip: Apple M…" means Apple Silicon; "Processor: Intel…" means Intel.
- **Linux x64 or ARM64**: run `uname -m`. `x86_64` is x64, `aarch64` is ARM64.

</details>

<details>
<summary>Verify a download</summary>

Compare the hash printed by the command with the line for the same file in `SHA256SUMS.txt`.

Windows (PowerShell):

```powershell
Get-FileHash carapace-windows-x64.exe -Algorithm SHA256
```

macOS:

```
shasum -a 256 carapace-macos-arm64
```

Linux, with `SHA256SUMS.txt` in the same folder as the download (checks every listed file that is present):

```
sha256sum -c --ignore-missing SHA256SUMS.txt
```

</details>

## Install

The builds are not code-signed, so each operating system warns on first launch. More help is in [docs/installation.md](docs/installation.md).

- **Windows**: put `carapace-windows-x64.exe` in a folder of your choice and run it. If SmartScreen shows "Windows protected your PC", choose **More info**, then **Run anyway**. Updates replace the file in place, so the folder must be writable by you.
- **macOS**: run `chmod +x carapace-macos-arm64` then `xattr -d com.apple.quarantine carapace-macos-arm64`, and start it from a terminal. Updates on macOS open the release page instead of installing.
- **Linux**: `chmod +x carapace-linux-x64`, then run it. Passwords and passphrases are stored through the Secret Service API, so a provider such as GNOME Keyring or KWallet must be running.

## Features

Shared by all tools:

- **Home and projects.** Hosts, requests and commands live at Home or in a project, grouped in nested collections. Move them by drag and drop or with **Move to…**. Each scope has a dashboard with search and a connected-only filter.
- **Variables and environments.** Variables are global, per project or per environment of a project (Dev, Staging, Prod...); the active environment wins over the project, which wins over global variables. Secret variables keep their values in the keychain. See [Variables](docs/variables.md).
- **Themes.** Light and dark, following the system by default.
- **Anonymous usage data**, shown before anything is sent and switchable per category. See [Privacy](#privacy).

HTTP requests:

- **Saved requests.** Keep requests next to your hosts, in the same projects and collections, and send them with the same variables and environments. Secrets come from secret variables and are masked in the response. See [HTTP requests](docs/http-requests.md).

SSH and SFTP:

- **Hosts as templates.** Any host field (hostname, port, username, key path) can use `${var}`. Passwords and passphrases come from secret variables or are asked when connecting.
- **Test connection** from the host dialog before saving.
- **Host key verification.** Unknown host keys are shown to you with their fingerprint for an explicit decision. A changed key blocks the connection and is never accepted silently.
- **Secrets in the OS keychain.** Passwords and key passphrases are stored in the system keychain and never sent back to the interface.
- **Authentication** by password, private key file (with or without passphrase) or SSH agent, followed by the server's own questions (keyboard-interactive: one-time codes, PAM) when it asks for them.
- **SSH config import.** Create hosts, with their jump hosts and local port forwards, from `~/.ssh/config` or another OpenSSH client config, after a preview. See [Getting started](docs/getting-started.md#import-hosts-from-an-ssh-config).
- **Jump hosts.** Reach a host through other saved hosts, up to four in a row. Each one has its own host key check and credentials. See [Jump hosts](docs/jump-hosts.md).
- **Terminal tabs.** Several terminals per host share one SSH connection with the file explorer.
- **Saved commands.** Keep the shell commands you retype next to your hosts, with `{{name}}` for variables, and insert or run them from a terminal with Ctrl+Shift+P. See [Saved commands](docs/commands.md).
- **Dual-pane SFTP.** Local and remote panes with navigation, sorting, hidden files, create, rename and delete.
- **Transfer queue.** Upload and download files and folders by selection or drag and drop, with progress, cancel, and overwrite, skip or keep both on conflicts.
- **Built-in editor** for remote text files up to 5 MiB, with syntax highlighting and detection of changes made on the server.
- **External editor.** Open a remote file in a local editor; each save is uploaded back, with conflict detection when the server copy changed. The **Edited files** page tracks every file being edited.
- **SSH keys.** Generate Ed25519 (default) or RSA 4096 keys with an optional passphrase, import existing OpenSSH keys, and deploy a public key to a host's `authorized_keys`.

## Documentation

- [Installation](docs/installation.md)
- [Getting started](docs/getting-started.md): Home, projects, collections, hosts, SSH config import, first connection
- [Variables](docs/variables.md)
- [HTTP requests](docs/http-requests.md)
- [Jump hosts](docs/jump-hosts.md)
- [SSH keys](docs/ssh-keys.md)
- [Terminal](docs/terminal.md)
- [Saved commands](docs/commands.md)
- [Files and transfers](docs/file-transfer.md)
- [External editor](docs/external-editor.md)
- [Settings](docs/settings.md)
- [Security](docs/security.md)
- [FAQ and troubleshooting](docs/faq.md)

## Security model

- Secrets (passwords, passphrases, secret variables) live only in the OS keychain: never in `data.json`, logs, error messages or messages to the interface.
- `known_hosts` verification is always on. There is no option to disable it.
- Private keys generated by Carapace are written owner-only (mode 600, or an owner-only ACL on Windows).

Details in [docs/security.md](docs/security.md). Report vulnerabilities as described in [SECURITY.md](SECURITY.md).

## Privacy

Your hosts, requests, credentials and files stay on your machine. Carapace sends anonymous usage data, which it shows you on first launch before anything is sent and which you can turn off category by category. It also checks GitHub for new releases once a day, which you can turn off. See [PRIVACY.md](PRIVACY.md) for exactly what is and is never sent.

## Where data lives

Carapace stores its data in `$CARAPACE_HOME`, `~/.carapace` by default (`%USERPROFILE%\.carapace` on Windows). The variable must be an absolute path or start with `~/`.

- `data.json`: projects, collections, hosts, requests, commands, variables and key paths. No secrets.
- `settings.toml`: app settings (theme, language, key type, terminal font size, external editor, request history, usage data choices).
- `history.db`: the history of HTTP requests, encrypted with a key kept in the OS keychain. Ids, times and sizes are in clear. It can be turned off in Settings.
- `known_hosts`: the host keys you accepted. Carapace also reads `~/.ssh/known_hosts` but never writes to it.
- `keys/`: private keys generated by Carapace, with their `.pub` files. Imported keys stay where they are; Carapace only records their path.
- `transfers.jsonl`: the temporary files of transfers under way or interrupted, so that Carapace can remove them later. It holds their paths, and a digest in place of the server's name. Empty when nothing is left to remove.
- `edit/`: local copies of files open in an external editor, deleted when you stop editing.

Passwords, passphrases, secret variable values and the key of the request history are in the OS keychain under the service `org.tbounsiar.carapace`.

## Build from source

Carapace is a native Rust app built on [GPUI](https://gpui.rs) and GPUI Kit. `rust-toolchain.toml` pins Rust 1.100.1; rustup installs it on the first build.

- **Windows**: Microsoft C++ Build Tools.
- **macOS**: Xcode Command Line Tools (`xcode-select --install`).
- **Linux** (Debian, Ubuntu):

  ```
  sudo apt install libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libx11-xcb-dev libxcb1-dev libfontconfig-dev libfreetype-dev libvulkan-dev libdbus-1-dev libssl-dev
  ```

Then:

```
cargo run -p carapace-app             # run the app in development
cargo build -p carapace-app --release # build target/release/carapace-gpui
```

## Development

```
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

Layout: `crates/core` holds SSH, SFTP, transfers, keys, secrets, configuration and HTTP, with no UI. `crates/app` is the GPUI app; its translations are in `crates/app/i18n/<lang>/`.

The app can be driven from a script for end-to-end checks: build it with `cargo build -p carapace-app --features driver`, set `CARAPACE_HOME` to a scratch folder and `GPUI_KIT_DRIVER=stdin`, then send commands such as `click label:"Connect"` or `find role:button` on standard input; each answer is a JSON line. A disposable OpenSSH server for these checks runs in Docker; see [e2e/README.md](e2e/README.md).

CI runs the checks on Windows, macOS and Linux.

## Known limitations

- The host key is checked on the initial key exchange only; a different key presented on a later rekey is not detected.
- Agent use is untested on Windows.
- On a server that asks questions to sign in (one-time codes), the extra connections opened when `MaxSessions` is reached are not available, since they never prompt.
- The terminal can stall the whole connection (other terminals, keepalive) while a very large output is still being displayed.
- Transfers of a host share its connection, so several large jobs on the same host share its speed.
- Deploying a key reads and rewrites `authorized_keys`; a concurrent edit of that file can be lost.
- On Windows, downloaded files inherit the permissions of their folder.
- A crash or a lost connection during a transfer leaves a hidden `.carapace-part` file. Carapace removes it at the next start, or for an upload the next time it opens files on the same server (same address, port, user and host key). It leaves the file when it cannot tell that it is its own, for example one from a version before this cleanup, or one it could not record because the data folder was not writable.
- The host dialog cannot reference a secret variable that does not exist yet; create it in the variables editor first.
- RSA key signing relies on a crate with a known advisory (RUSTSEC-2023-0071) that has no upstream fix. Prefer Ed25519.
- Windows, macOS and Linux are supported. Scripted end-to-end checks have been run on Windows only.

## Contributing

Bug reports and pull requests are welcome; see [CONTRIBUTING.md](CONTRIBUTING.md). Report security issues privately as described in [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE)
