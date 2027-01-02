# FAQ and troubleshooting

## Installing

### Windows says "Windows protected your PC"

The program is not code-signed, so SmartScreen does not know them. Choose **More info**, then **Run anyway**. Check the download against `SHA256SUMS.txt` first if you want to be sure it is the published file; see [Verify a download](../README.md#download).

### macOS says Carapace cannot be opened, or is damaged

The program is not signed or notarized by Apple, so Gatekeeper blocks it. Remove the quarantine flag and make it executable:

```
xattr -d com.apple.quarantine carapace-macos-arm64
chmod +x carapace-macos-arm64
```

### Carapace does not start on Linux

Make it executable (`chmod +x carapace-linux-x64`). If it reports a missing library, install the desktop libraries listed in [Installation](installation.md#linux).

## Connecting

### "Host key has changed"

The server presented a key that differs from the one stored for this host, so the connection was refused. Common reasons are a reinstalled server, regenerated host keys, or a different machine now answering at that address (a new VM on a reused IP). It can also mean someone is intercepting the connection.

Ask the server administrator for the new fingerprint, or read it on the server:

```
for f in /etc/ssh/ssh_host_*_key.pub; do ssh-keygen -lf "$f"; done
```

If it matches the **Presented** fingerprint, choose **Replace stored key**: Carapace stores the new key and connects. If the old key came from your `~/.ssh/known_hosts`, Carapace stores the new key in its own file and leaves yours unchanged; update yours with `ssh-keygen -R <host>` if you also use `ssh`.

### "Missing variables: …"

The host uses `${name}` references that are not defined for its scope. A host at Home sees only global variables; a project host sees its project's variables and the global ones. Define them in the variables editor, or edit the host. See [Variables](variables.md#missing-variables).

### Authentication fails although the password is right

The server may want something else than the method set for the host. Carapace supports password, public key and SSH agent authentication, and answers the server's own questions (keyboard-interactive) after or instead of them. When the server allows neither the host's method nor questions, check `PasswordAuthentication`, `PubkeyAuthentication` and `KbdInteractiveAuthentication` in its `sshd_config`.

If a saved password was refused, Carapace deletes it and asks again on the next connection. If the server gave no clear answer, for example because the connection was lost during the sign-in, Carapace keeps the saved password but asks for it until a connection succeeds. See [Security](security.md#questions-of-the-server).

### The server asks for a code

Servers with two-factor authentication ask their own questions, in the **Server questions** dialog. See [Getting started](getting-started.md#questions-of-the-server).

"The server accepted the first step, then asked for a method this host is not set up for" means that the server wants, for example, a key and then a password. A host has one method, so this is not supported, unless the server asks for the password as a question.

### "the server allows no more sessions on this connection"

The server refused another terminal or file explorer on the host's connection (OpenSSH `MaxSessions`). Each running transfer also uses a session, until about ten seconds after it ends. Carapace opens an extra connection in that case, but only with credentials it can reuse without asking: a saved password or passphrase, a secret variable, an unencrypted key or the SSH agent. A server that asks for a code at each connection never gets one. Otherwise, save the password when you connect, close another tab of the host, wait for its transfers to end, or raise `MaxSessions` in the server's `sshd_config`. See [Terminal](terminal.md).

### Finding out why something failed

Carapace writes a log file with connection ids, error codes and the reason a server gave for refusing a session. It never contains passwords, keys, terminal content or commands.

| System | Log file |
| - | - |
| Windows | `%LOCALAPPDATA%\org.tbounsiar.carapace\logs\Carapace.log` |
| macOS | `~/Library/Logs/org.tbounsiar.carapace/Carapace.log` |
| Linux | `~/.local/share/org.tbounsiar.carapace/logs/Carapace.log` |

The file is limited to 1 MiB; one older file is kept next to it. Attach it to a bug report if the error message is not enough.

### "the server cannot replace authorized_keys atomically"

Deploying a key to a host that already has an `authorized_keys` file needs the `posix-rename@openssh.com` SFTP extension, which OpenSSH provides. Add the public key by hand on such servers: use **Copy public key** on the SSH keys page.

## Keychain

### The keychain is unavailable on Linux

Messages such as "Unlock or enable the system keychain, then try again" mean Carapace could not reach a Secret Service provider. Carapace needs one to store and read passwords, passphrases and secret variables.

- Check that GNOME Keyring or KWallet is installed and running in your session, and that the keyring is unlocked. On GNOME it usually starts with the session; on KDE enable KWallet and its Secret Service integration.
- On minimal window managers, start `gnome-keyring-daemon` with your session (with the `secrets` component), or install another Secret Service provider such as KeePassXC with its Secret Service integration turned on.
- Over SSH or without a desktop session there is usually no Secret Service.

### Where are my passwords?

In the system keychain under the service `org.tbounsiar.carapace`: Credential Manager on Windows, Keychain Access on macOS, Seahorse or KWalletManager on Linux. See [Security](security.md#secrets-and-the-system-keychain).

## Data

### Where is my data?

In the data folder: `~/.carapace` by default, `%USERPROFILE%\.carapace` on Windows.

| Path | Content |
| - | - |
| `data.json` | Projects, collections, hosts, requests, commands, variables (secret ones without value), registered key paths |
| `settings.toml` | App settings: theme, language, default key type, terminal font size, last key folder, external editor, usage data choices, sidebar filter |
| `transfers.jsonl` | Paths of the temporary files of transfers under way or interrupted, to remove them later. `transfers.lock` next to it is always empty |
| `known_hosts` | Host keys you accepted in Carapace |
| `keys/` | Keys generated in the default folder |
| `edit/` | Copies of files open in an external editor |
| `backups/` | Copies of `data.json` taken before each import (the last 10) |
| `instance.lock` | Empty file, locked while Carapace runs on this folder |

Passwords and passphrases are in the system keychain, not in this folder.

### "Carapace is already open"

Only one Carapace runs on a data folder at a time: two would overwrite each other's `data.json` and `settings.toml`. A second start shows this message in a small window and changes nothing. Switch to the window that is already open.

If no window shows, Carapace may still be closing: leave the message open, and Carapace starts by itself once the one before has closed. It watches for about ten seconds. If nothing happens, end the Carapace process in Task Manager, Activity Monitor or your system monitor, then start Carapace again. The lock goes away with the process, so after a crash the next start is not blocked. Do not delete `instance.lock` to get around the message.

When the data folder is on a network share, the Carapace holding it can run on another computer. After a crash or a lost connection, the file server may also keep the lock for a while: wait, then start Carapace again.

On a file system without file locks, Carapace logs a warning and starts without this check.

To run two Carapaces side by side, give each its own data folder (below).

### Using another data folder (`$CARAPACE_HOME`)

Set the `CARAPACE_HOME` environment variable before starting Carapace. It must be an absolute path or start with `~/`; an empty value is ignored.

macOS:

```
CARAPACE_HOME=~/work-carapace /Applications/Carapace.app/Contents/MacOS/Carapace
```

Linux:

```
CARAPACE_HOME=~/work-carapace ./carapace-linux-x64
```

Windows (PowerShell), for the current user:

```powershell
[Environment]::SetEnvironmentVariable('CARAPACE_HOME', 'D:\carapace-data', 'User')
```

On Windows, sign out and in again (or restart Explorer) so apps started from the Start menu see the new variable. Keychain entries are not tied to the folder: two data folders share the same keychain service.

### Backing up or moving to another computer

Copy the data folder, or use **Settings > Data > Export…** and **Import…** on the other computer (see [Settings](settings.md#data)); export also works for a single project you want to share. Either way, secret variable values and saved passwords are in the keychain and do not move: set them again on the new computer. Key files are not copied either: copy them and register them again if needed.

### "data.json" cannot be read

If `data.json` is damaged or was edited by hand into an invalid state, Carapace does not overwrite it and reports an error on every action. Move `data.json` out of the data folder to start fresh, or restore it from a backup. When Carapace upgrades the file format it keeps the previous file next to it (for example `config.json.v4.bak`, the single file used before data and settings were split).

### "settings.toml" cannot be read

`settings.toml` can be edited by hand while Carapace is closed. If it is not valid TOML, Carapace starts with default settings and usage data stays off; your file is kept. The first time you change a setting, Carapace saves a copy as `settings.toml.bak` before writing a new file. A value it does not understand falls back to its default. When Carapace saves a setting it only changes that value: your comments and the rest of the file are kept.

### Leftover `.carapace-part` files

An interrupted transfer (crash, lost connection) leaves a hidden file named like `.name.1a2b3c4d.carapace-part` next to the target. The part before `.carapace-part` is random. Carapace records the temporary files it creates and removes the ones left behind: local files at the next start, files on a server the next time you open its files. The server must be the same one: same address, port, user and host key. A file on a drive that is not connected is tried again at a later start. When the server did not answer the request that creates the file, it can still create it later: for a day, Carapace looks again each time you reconnect and open the server's files. Such a late file stays when the server creates it after the last of these looks, or when Carapace was killed while it waited for the answer.

Some files stay, because Carapace deletes only what it can tell is its own:

- files left by a version without this cleanup, or left more than 90 days ago;
- files Carapace could not record, because the data folder was not writable or another Carapace was still using it;
- a local file that was replaced since, or a link;
- on Linux and macOS, a local file on a disk whose device number changed when the computer restarted: Carapace cannot tell it from another disk mounted in the same place. It goes if the disk gets its number back within the 90 days.

Delete these by hand once no transfer is running.
