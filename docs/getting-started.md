# Getting started

This page walks through organizing hosts and opening a first connection.

## The window

- **Title bar**: the app name and the **Settings** button (theme, language and the other preferences).
- **Sidebar**: at the top, the scope selector (Home or a project) and, in a project, the environment selector. Below, the tree of the current scope, where collections hold hosts, requests and [commands](commands.md), with a **Filter** box (Ctrl+K) and an **All** / **Hosts** / **Requests** / **Commands** switch that shows only one kind with the collections that hold it. In a narrow sidebar the kinds are shown as icons. Carapace remembers the switch. At the bottom, the **App** block: **Global variables**, **SSH keys** and **Edited files**.
- **Main area**: the open tabs, when there are any, and the current page.
- **Notifications**: at the bottom right. Errors, warnings and notifications with a button stay until you close them or until their cause is solved, for example when the host connects; the others go after 5 seconds. Ctrl+Shift+X (Cmd+Shift+X on macOS) closes the newest one.

![Home with a collection tree and a project](images/home-light.png)

## Home, projects and collections

**Home** is the default scope. Hosts at Home use [global variables](variables.md) only.

A **project** groups hosts that share variables: for example one project per customer or per application. A project host uses the project's variables first, then the global ones. Create a project with **New project** in the scope selector at the top of the sidebar, which also switches between Home and projects.

**Collections** are folders. They can be nested, exist both at Home and inside projects, and hold hosts, requests and commands together: for example a collection per service, with its servers and its API calls. They only organize the tree; they do not change how variables resolve.

Home shows the cards of its hosts, requests and commands, grouped by collection, with a search box (host names and addresses, request names and URLs, command names, texts and descriptions) and an **All** / **Hosts** / **Requests** / **Commands** / **Connected** filter. A project's page has the same cards in a **Hosts** tab, a **Requests** tab and a **Commands** tab, and a **Variables** tab.

Click a collection in the sidebar, or a group heading on a dashboard, to open its page: its path, everything under it at any depth, the same search and filter, the add buttons, and a **...** menu to rename, move or delete it.

### Moving and deleting

Drag a host, a request, a command or a collection in the sidebar onto a collection to move it there, or onto a row at the top level of the tree to move it to the top level. **Move to…**, in the right-click menu of a sidebar row or in a host card's **…** menu, does the same and also reaches other projects.

Moving a host, a request or a collection to another scope (Home to a project, or between projects) changes the variables they resolve with, and Carapace asks first. The open connections of the moved hosts are closed and their saved passwords are forgotten. A command moves without a question.

Deleting a collection or a project deletes everything in it. The confirmation says how many collections, hosts, requests and commands that is. Saved secrets of the deleted hosts are removed from the keychain.

## Add a host

Choose **New host** (on a dashboard, or **New host here** in a collection's menu). The editor's **Location** field says where the host goes.

![The host editor](images/host-dialog-light.png)

- **Name**: unique within its collection (or at the top of its scope). Hosts in different collections can share a name.
- **Hostname**, **Port**, **Username**: plain values or [variables](variables.md) such as `${host}`. Write `$$` for a literal `$`. Below the address fields, the editor shows what the host resolves to ("Resolves to user@host:port") or which variables are missing.
- **Jump host**: another saved host to go through, when this computer cannot reach the host directly. See [Jump hosts](jump-hosts.md).
- **Authentication**:
  - **Password**: pick a secret variable, or leave **Ask when connecting**.
  - **Private key file**: a key path (for example `~/.ssh/id_ed25519`). The key button picks a key registered in [SSH keys](ssh-keys.md); the folder button browses for a file. **Passphrase**: a secret variable, or **Ask when connecting**. It is only used for an encrypted key.
  - **SSH agent**: keys offered by the running agent (`SSH_AUTH_SOCK` on macOS and Linux; the OpenSSH agent service or Pageant on Windows).

**Test connection** connects with the current values, reports the result and disconnects. It does not save anything; a password typed for a test is not remembered.

## Import hosts from an SSH config

**Import SSH config…** creates hosts from an OpenSSH client config. It is in the **Import** menu of Home, of a collection page and of an empty project, in a project's **…** menu and in a collection's menu. The hosts go to that place, by default in a new collection when there are two or more.

**Read ~/.ssh/config** reads that file, **Choose file…** another one. Nothing is read before you press one of them. With `~/.ssh/config`, Carapace also reads the system file (`/etc/ssh/ssh_config`, `%ProgramData%\ssh\ssh_config` on Windows), as `ssh` does: a value of your file wins, and hosts named only in the system file are not listed. A system file that your account may not open is skipped, as `ssh` does, and each host has a note about it. If it cannot be read to its end for another reason, a host it could still route is not imported. A file you choose is read alone, like `ssh -F`. The files named by `Include` are read too; key files are only checked for existence.

The preview lists one host per alias. Select a row to see its notes under the list. Nothing is written until you press **Import**.

- The hostname, user, port, `IdentityFile`, `ProxyJump` and `LocalForward` are imported, with the values `ssh` would use for that alias. A `LocalForward` on the loopback address becomes a [tunnel](tunnels.md) with **Start when <host> connects** off.
- A [jump host](jump-hosts.md) that a selected host needs is selected with it. One written directly in `ProxyJump`, without an alias, becomes a host too.
- **Check** marks a host with an option that Carapace does not apply, or with another name than in the file.
- **Already here** marks a host whose user, address, port and route are those of a saved host of the same project, or of Home. It is not selected.
- **Not imported** marks a host that Carapace would reach another way than `ssh`, for example one with `ProxyCommand`. The reason is next to it.
- `StrictHostKeyChecking` and the other host key options are never applied: the first connection to each host shows the [host key prompt](#the-host-key-prompt).

No command of the file is run, and no password or passphrase is imported. The import creates hosts and does not follow later changes of the file.

## Connect

Connect from the plug icon next to a host in the sidebar, the **Connect** button on its card, or the host page. Opening a **Terminal** or **Files** connects first if needed. A green dot marks a connected host.

### The host key prompt

The first time you connect to a server, Carapace does not know its host key and shows **Unknown host key** with the host, the key algorithm and its SHA256 fingerprint.

![Unknown host key prompt](images/host-key-unknown-light.png)

Compare the fingerprint with one you got from the server administrator, or from the server itself through a trusted channel. On the server, this prints the fingerprints:

```
for f in /etc/ssh/ssh_host_*_key.pub; do ssh-keygen -lf "$f"; done
```

Choose **Accept and connect** if it matches. The key is written to Carapace's own `known_hosts` file, and later connections are silent. **Reject** stops the connection. Hosts already in your `~/.ssh/known_hosts` are recognized without a prompt.

If a known server presents a different key, the connection is refused and **Host key has changed** appears. See [Security](security.md#host-key-verification) before choosing **Replace stored key**.

### Passwords and passphrases

When a password or passphrase is needed and none is stored, Carapace asks for it. Tick **Remember in the system keychain** to save it for this host. It is stored only after the server accepted it.

A saved secret is tied to the host's resolved address (user, hostname, port) or key path. If you change those, the saved secret is no longer used and Carapace asks again. To remove it yourself, open the host page and choose **Forget saved password** (or passphrase).

### Questions of the server

Some servers ask their own questions to sign in: a one-time code, or a password asked by PAM. This is called keyboard-interactive authentication. It can come after the host's password or key, or replace it. Carapace shows the questions in the **Server questions** dialog, with the address of the host asking. The text is the server's own. Fill in the fields and choose **Continue**. The server can ask several times in a row, and after a wrong answer it can ask again. **Cancel** stops the connection.

Answers are not saved, so a server that asks for a code asks again at each connection. When the server does not accept the password method and its only question asks for a password, Carapace answers it once with the host's password, if there is one, without showing the dialog. Any other question, such as a code, is shown.

When the server takes more than a second to reply, a dialog says so and shows what the server wrote, for example a request to approve the sign-in on your phone. **Cancel** works during that time too. In all, the server has two minutes to reply, not counting the time you take to answer.

A question waits until no other dialog is open and you have not pressed a key for a second. In the half second after it opens, keys are ignored, so that what you were typing somewhere else does not end up in it.

## Open a host in your system terminal

Right-click a host in the sidebar and choose **New system terminal**. Carapace opens your operating system's terminal running the `ssh` client installed on your computer, with the host's user, hostname, port and key file, resolved with the environment selected for its project.

| OS | Terminal |
| - | - |
| Windows | A new Windows Terminal tab when `wt.exe` is in `PATH`, else Windows PowerShell in a new window. The window stays open after `ssh` ends, so its errors can be read. |
| macOS | A new Terminal window. The first time, macOS asks whether Carapace may control Terminal; allow it in the prompt or later in System Settings > Privacy & Security > Automation. |
| Linux | `$TERMINAL`, else the first one found of `x-terminal-emulator`, `gnome-terminal`, `konsole`, `xterm`, `kgx`, `ptyxis`, `xfce4-terminal`, `mate-terminal`, `terminator`, `alacritty`, `kitty`, `foot`, `wezterm`. |

On Linux, only terminals that pass the command's arguments through unchanged are used: xterm, uxterm, konsole, alacritty, urxvt, st, gnome-terminal, kgx, ptyxis, xfce4-terminal, mate-terminal, terminator, kitty, foot and wezterm. Others, such as lxterminal, qterminal, sakura, terminology or tilix, are skipped, including when `x-terminal-emulator` or `$TERMINAL` points to them.

This session is separate from Carapace's own connections:

- `ssh` asks for passwords and passphrases itself. Carapace passes it no password, passphrase or saved secret.
- `ssh` checks host keys against your `~/.ssh/known_hosts`, not Carapace's own `known_hosts`, so a host you accepted in Carapace may still be unknown to it. It also reads your `~/.ssh/config`.
- On Linux and macOS, a key path, user name or `ssh` location holding a space or a shell character (`` "'`$;|&<>(){}[]*?!#~\ ``) is refused, and Carapace shows why.

If no terminal or no `ssh` client is found, a notification says so.

## The host page

Select a host in the sidebar to open its page: address, status, authentication, **Edit**, **Connect** / **Disconnect**, and its open tabs. **New terminal** and **Files** open tabs for that host.

Next: [Terminal](terminal.md), [Files and transfers](file-transfer.md).
