# Changelog

## 0.9.0 (2027-01-02)

### Features

- Saved commands: keep the shell commands you retype at Home or in a project, next to your hosts and requests, and insert or run them from a terminal with Ctrl+Shift+P (Cmd+Shift+P on macOS). A command uses the variables of the terminal's environment as `{{name}}`, and the exact text is shown before it is sent. A text with several lines asks before it runs. Secret variables are not allowed in a command. Once a command is saved, older versions of Carapace refuse `data.json`, and exported files that hold commands. See [Saved commands](docs/commands.md).

### Changes

- Transfers: the distance to the server slows a single upload or download far less. A job sends more requests at once while that makes it faster, and fewer when they start to wait. Measured with one file on a fast link: at 20 ms of latency, from 6 to 90 MB/s down and from 9 to 90 MB/s up; at 100 ms, from 1 to 20 MB/s down and from 2 to 20 MB/s up. See [Transfers](docs/file-transfer.md#transfers).
- Folders open faster during a transfer: in 0.7 s instead of 1.1 s during a download at 10 Mbit/s with 50 ms of latency.
- Connections send small requests without waiting for the server to confirm the previous one (`TCP_NODELAY`, as `ssh` does).

### Fixes

- Transfers: three jobs at once on a very slow link (256 kbit/s) could fail because an answer took over 30 seconds. Each job now starts with a single request, and fails after 30 seconds without any answer instead of when one answer takes that long.
- Transfers: the empty `.carapace-part` file that a stalled server makes after Carapace has looked for it is removed too. For a day, Carapace looks again each time you reconnect and open the server's files. Before, the file stayed for good. See [the FAQ](docs/faq.md#leftover-carapace-part-files).
- Jump hosts: a server that sends its data in very small packets no longer makes Carapace use up to 370 MB of memory per connection while that data waits to be read. It now takes about 10 MB.
- HTTP requests: **Cancel** right after **Send** always stops the send. Before, a cancel that came before the send had started was lost, and the request went on.
- Dialogs: Enter presses the button or the link that has the focus: **Cancel**, the close button, **Browse** in a form, **Accept and connect** for a host key. Before, it ran the main action of the dialog, or closed it, wherever the focus was. Delete questions open with the focus on **Cancel**, where an Enter typed too early deletes nothing, and Enter deletes on **Delete** only: on **Also delete the key files**, it changes the checkbox. A question that loses nothing opens on its main button.
- Host keys and passwords: when a question opens while you type, the dialog ignores every key until you pause, Tab included. Before, a Tab meant for the shell could move the focus to **Accept and connect**.
- External editor: the question about a file that may hold secrets opens on **Cancel**.
- Dialogs: holding Enter no longer goes past the dialog it opened or closed. Before, the repeats could answer the question that came up, or run the line waiting in the terminal behind.
- Sidebar: when it is too narrow for the words, the switch above the tree shows icons with the word as a tooltip. Before, the longest words were cut.

## 0.8.0 (2027-01-01)

### Changes

- Project cards on Home count saved requests too.
- Sizes of HTTP bodies are in KiB and MiB, as in Files. Limits in texts use the same units.
- Transfers: each running job uses an SFTP session of its own. On a server with a slow or busy disk, folders open without waiting for the transfers, and several jobs no longer wait for each other. Nothing changes when the network is the limit. A server that allows no more sessions gets the jobs on the file explorer's session, as before. See [Transfers](docs/file-transfer.md#transfers).

### Fixes

- Sidebar: the **All**, **Hosts** and **Requests** buttons stay inside a narrow sidebar, the list no longer scrolls right up to the pickers, the blocks no longer light up under the pointer, and the keyboard focus ring of a row keeps its sides.
- Deleting an environment says that it cannot be undone.
- History: the reason of a failed send ends with a full stop.
- Files: selecting a row no longer moves its content.
- Import curl: **Add variables** is checked by default, as for Postman collections. It was always unchecked, so a credential in the command was left out.
- Import curl: with the variables unchecked, the notes under the credentials no longer say that variables are created.
- The host editor tabs have no status dot.
- The menu of an environment has icons and a name for screen readers. In a narrow window it is no longer pushed out of the page, nor is **Make active**.
- German and Chinese use one word for secrets.
- Transfers: the hidden `.carapace-part` file of an upload cut by a lost connection is also removed when you reconnect before the upload has finished stopping. Before, it could stay until the server's files were opened again. An empty one that the server made while the connection was lost is removed too. Before, it stayed for good.
- Transfers on Windows: a download into a path over 240 characters with a folder name ending in a dot no longer fails.

## 0.7.0 (2026-12-31)

### Features

- **Import SSH config…** creates hosts from `~/.ssh/config`, read with the system's `ssh_config` as `ssh` does, or from another OpenSSH client config, with their jump hosts (`ProxyJump`) and local port forwards (`LocalForward`). A preview comes first and lists what differs from `ssh`. A host that Carapace would reach another way, for example one with `ProxyCommand`, is listed with the reason and not imported. No command of the file is run, and key files are not opened. It is in the **Import** menu and in the menus of projects and collections. See [Getting started](docs/getting-started.md#import-hosts-from-an-ssh-config).
- Keyboard-interactive authentication: Carapace shows the questions of servers that ask for a one-time code or use PAM, alone or after the host's password or key. A question that asks only for the password is answered with the host's password. It also works through jump hosts and with **Test connection**. See [Getting started](docs/getting-started.md#questions-of-the-server).

### Fixes

- Password prompt: **Cancel** also works while the server checks the password, and Enter on **Cancel** cancels. Before, it sent the password.
- A saved password that got no clear answer, for example because the connection was lost during the sign-in, is not sent again on its own: Carapace says so and asks for the password. Before, a wrong one could be sent at each connect and lock the account.
- The dialogs of a connection wait for their turn: they no longer open over another dialog or while you type somewhere else.
- Editor: when the environment of an open file is deleted, the bar gives the environment's name. Before, it showed its internal id.
- Editor: when a jump host ends, the bar names it and the dot of the tab shows the connection as lost. Before, the file only read "Disconnected".
- Transfers: the hidden `.carapace-part` file left by a crash is removed at the next start, and one left on a server by a crash or a lost connection is removed the next time its files are opened. Only a file that Carapace recorded as its own is deleted; the files left by earlier versions stay.
- Only one Carapace runs on a data folder. A second start says that Carapace is already open, and starts by itself if the first one was only closing. Before, two could run and overwrite each other's `data.json` and `settings.toml`. Each `CARAPACE_HOME` folder can have its own Carapace. See [the FAQ](docs/faq.md#carapace-is-already-open).
- Quitting stops an update download and waits a few seconds at most for other work still running. Before, Carapace could keep running without a window.

## 0.6.0 (2026-12-31)

### Features

- Ctrl+Shift+X (Cmd+Shift+X on macOS) closes the newest notification, from a terminal too.

### Changes

- Notifications show at the bottom right instead of over the buttons at the top of the pages. Errors and warnings stay until they are closed; before, most of them went after 5 seconds. A text over 6 lines is cut.
- A notification about the same thing replaces the previous one: a host that cannot be reached, a lost jump host, a new version. It goes when the host connects or the update is opened.
- Files: the failed transfers of a connection share one notification with their number, the first names and the reason, instead of one each. Clearing the finished transfers closes it.
- Files: when the connection ends, the remote pane keeps its list, selection and sort order under a bar that says why, with **Reconnect** (**Cancel** while connecting). Reconnecting uses the environment the list came from and lists the same folder again. Until then nothing is sent to the server: opening, editing, renaming, deleting, uploads and downloads are disabled, and a key such as Enter or F5 goes to **Reconnect**. After a refused host key or another failure, the bar shows the reason.
- Host cards show the connection state on one line and, under it, how the host connects: the authentication, the jump host and the open tunnels. A line that does not fit is cut, with its full text in a tooltip. A lost or failed connection has an icon instead of a dot, and a missing jump host has a line of its own.

### Fixes

- Files: a failed upload when the connection drops no longer replaces the remote list with "Not connected".
- Files: the dot of the tab follows the tab's own connection. Before, it stayed green after a disconnect and could show the connection of another environment.
- Terminal: screen readers announce that the connection ended.
- Files: in a narrow window, the lists drop the permissions, then the date, then the size, so that the names stay readable. Before, the names disappeared.
- Home: in a narrow window, the add buttons go under the title instead of squeezing it to one letter per line.
- The notification about a failed connection names the host.
- HTTP responses: HTML with unquoted attribute values (`<html lang=en>`, `href=/a?b=c`) is formatted. Before, it was shown as received. Attribute values are still shown exactly as the server sent them.

## 0.5.0 (2026-12-26)

### Features

- Find in the terminal: Ctrl+Shift+F or Ctrl+Shift+R (Cmd+F on macOS), or **Find** in the terminal menu, opens a search bar over the scrollback. Enter or F3 goes to the older match, Shift+Enter or Shift+F3 to the newer one, Esc closes it. Matches on screen are highlighted.
- Ctrl+= / Ctrl+- / Ctrl+0 (Cmd on macOS) change the font size of the current terminal. Ctrl+Shift+K (Cmd+K) clears the scrollback. On AZERTY keyboards, where the 0 key types `à`, that key resets the zoom too. On Linux this covers French and Belgian AZERTY only, and Ctrl+à also resets the zoom on layouts that have `à` on another key. After switching keyboard layout while Carapace runs, the new layout's key is bound and the previous one keeps resetting the zoom.
- **New system terminal** in a host's sidebar menu opens the host in the operating system's terminal (Windows Terminal or PowerShell, Terminal.app, or a supported Linux terminal) running the installed `ssh`. Carapace passes the user, hostname, port and key path only; that `ssh` asks for passwords itself and uses `~/.ssh/known_hosts` and `~/.ssh/config`. See [Getting started](docs/getting-started.md#open-a-host-in-your-system-terminal).
- HTTP requests can be sent through a saved host of their project: pick it next to **Send** (**Direct** sends from this computer). The request goes over that host's SSH connection for the active environment as a forwarding channel, opened with the usual prompts when not connected; nothing listens on a local port, and HTTPS is still verified against the URL's host. The response shows `via <host> · <environment>`. Redirects are followed only to the same host and port. The server must allow TCP forwarding. See [HTTP requests](docs/http-requests.md#send-through-a-host).
- Jump hosts: a host can be reached through another saved host of its project (or of Home), which can have a jump host of its own, up to four in a row. Pick it in the host editor. Each host of the route has its own host key check and its own password or key, and the prompts, the status and the errors name the host they are about. A connect can be cancelled from the terminal and files tabs or the host's menu. Disconnecting a jump host lists the hosts connected through it and asks first. A host whose jump host is missing is refused, never connected directly. **New system terminal** is not available for these hosts. Files that hold a jump host (`data.json` and exports, now format version 3) are refused by older versions of Carapace. See [Jump hosts](docs/jump-hosts.md).
- SSH tunnels: a host keeps a list of local port forwards (local port on `127.0.0.1` only, remote host and port as seen from the server, `${var}` allowed in both). **Tunnels** in a host's menu opens a tab to add, edit, start and stop them, with their state, open connections and bytes. A tunnel runs on the host's connection for the active environment, connects first with the usual prompts, can start each time the host connects, and stops with the connection. A local port already in use is refused, never replaced by another one. Tunnels are saved in `data.json` and included in export and import. See [SSH tunnels](docs/tunnels.md). Older versions of Carapace read a `data.json` that holds tunnels but drop the tunnels the next time they save it.
- HTTP responses are formatted by type, not only JSON: XML (SOAP, Atom, RSS, SVG), HTML, CSS and form bodies, picked from `Content-Type` or the first characters of the body. **Format** works on Text bodies in JSON, XML, HTML or CSS and keeps `${name}` references. Formatting only changes whitespace (CSS may also get the optional `;` before a `}`); a body that does not parse is shown as received. See [HTTP requests](docs/http-requests.md#responses).
- Import requests from a curl command or a Postman collection (v2.0 and v2.1). **Import curl…** creates one request from a pasted command in bash, cmd or PowerShell quoting. **Import Postman collection…** creates a collection tree with its requests and can add the collection's variables to the project. Credentials are moved into secret variables and are stored in the keychain only after you confirm; scripts, file bodies and other unsupported parts are listed in the preview before anything is written. See [HTTP requests](docs/http-requests.md).
- HTTP requests: **API key** authentication, sent in a header or a query parameter from a secret variable. Files that hold an API key (`data.json` and exports, now format version 4) are refused by older versions of Carapace. See [HTTP requests](docs/http-requests.md#secrets-in-requests).
- HTTP requests: a query typed in the URL moves to **Params** when you leave the field, send or save. When it cannot, a line says why.
- HTTP requests: **History** lists the past sends of a request, with what was sent and the response headers, and can put an old request back in the editor. Entries are encrypted with a key kept in the system keychain. Response bodies are kept only if you turn them on in Settings, where the history can also be turned off or cleared. Up to 50 entries per request. See [HTTP requests](docs/http-requests.md#history).
- HTTP requests: **Secret not set** and **Missing variables** have a button that opens the variables to fill in, with the focus on the secret's value.

### Changes

- Request tabs show a spinner while sending and a warning icon after a failed send, instead of a status dot.
- HTTP requests: a space in a query parameter is sent as `%20` instead of `+`. Form bodies keep `+`.
- Ctrl+Shift+R opens Find instead of sending Ctrl+R to the shell. Ctrl+R still goes to the shell.
- Ctrl+- zooms out instead of sending Ctrl+_; Ctrl+/ still sends readline's undo.

### Fixes

- HTTP requests: **Cancel** while the host is being connected stops the connect and closes its prompt, unless another tab waits for it. Before, the prompt stayed open.
- Variables: a page of variables left open no longer overwrites variables added elsewhere, by an import for example. Before, saving it could remove them and delete their secrets from the keychain.
- Import: a request whose **Send through** host changes shows it in the preview, its secrets are listed when they take another route, and a request that would be sent directly from now on has to be accepted first. Before, nothing said so.
- Tab and Shift+Tab reach the shell in a terminal (completion) instead of moving the focus.
- The new-terminal button and Ctrl+Shift+T (Cmd+T) do nothing when the active tab's host was deleted.
- Files: pressing Enter in the Rename or New folder dialog with a name that is already taken keeps the dialog open and shows why, as the button did; before, the dialog closed and nothing was renamed.
- Files: a transfer saved with **Keep both** shows its final name (`a (1).txt`) in the transfer list, and **Show in pane** selects that file.
- Files: a pane shows a spinner with "Loading…" or "Deleting…" while it works. Delete during a deletion says to wait instead of doing nothing.
- Files: when the folder a pane last showed cannot be opened, the pane says so above the home folder it shows instead.
- Home: when the configuration cannot be read, the reason starts with a capital like other error messages.
- Dashboards: the Hosts or Requests filter with an empty search says "No hosts yet" or "No requests yet" when there are none, instead of "Nothing matches".
- Messages that used to be lost when no window was active, after a transfer for example, are shown.
- Error texts: errors inside other errors read as sentences instead of raw data, a host name keeps its own case, and a host edited while connecting is no longer said to be deleted.
- HTTP requests: the line about authentication dropped on a redirect says that the credentials were not sent, since they can be an API key header and not only "Authorization".
- The **Move to...** search filters the list.
- Carapace follows the system's reduced-motion setting, also when it changes while Carapace runs.
- Settings: the **Colors** list is no longer cut off on the right, and "Last checked" shows a short local time.
- Warning texts and table headings have enough contrast in both themes.
- The links at the bottom of the sidebar stay in the window when a page is long, and the active tab scrolls into view when there are many tabs.
- Host key dialogs show whole fingerprints, the stored one included.
- Tunnels: the state and traffic line has more room, and the buttons stay visible in a narrow window.
- German, French, Spanish and Chinese: texts that were cut off or had the wrong punctuation.
- Deleting an environment with no variables no longer mentions them.

## 0.4.0 (2026-12-18)

### Features

- Environments per project, such as Dev, Staging and Prod. Each one holds its own values for the project's variables, plain or secret. Pick the active environment next to the project selector; it overrides project and global variables for every host of the project. Switching never disconnects anything: a connection keeps the environment it was opened with, and the same host can be open in Dev and Prod at once. Tabs, cards and breadcrumbs show the environment, production in red with a shield. The project's **Variables** tab edits each environment and has an **Overview** that shows what every environment resolves to and which values are missing.
- Export and import include environments. Secret values are never exported.
- HTTP requests, saved at Home, in a project or in a collection next to the hosts. A request has a method, URL, query parameters, headers, a body (text, JSON, form or multipart text parts) and Basic or Bearer authentication, and opens as a workspace tab. It uses the variables of its scope and the active environment; secrets come from secret variables only, are refused in the URL host and path, and are masked as `••••••` in the response and in what was sent. Ctrl+Enter sends, Ctrl+S saves. Responses show the body (JSON formatted), headers and the request as sent, and stay in memory. Certificates are verified against the system trust store, with no bypass. See [HTTP requests](docs/http-requests.md).
- Export files use data format version 2, which older versions cannot import. Files in version 1 still import.

### Changes

- Carapace is now a native app built on GPUI, with no web view. Each release is a single program per system (`carapace-windows-x64.exe`, `carapace-macos-arm64`, `carapace-linux-x64`...) instead of installers and packages. Data, settings, `known_hosts` and keychain entries are the same, so an existing `~/.carapace` keeps working.
- Updates replace the program in place on Windows and Linux after checking its signature. On macOS, and when the program's folder is not writable, the update notice opens the release page. Versions 0.3.0 and earlier cannot update to this one automatically, and their update check may report an error: download it once by hand.
- The Home dashboard shows hosts and requests as cards grouped by collection, with a search over both and an All, Hosts, Requests or Connected filter. It has **New host**, **New request** and **New collection**, also when Home is empty.
- A project's **Requests** tab groups its requests by collection, like the **Hosts** tab.
- Each collection has a page, opened from the sidebar or a dashboard heading: its path, everything under it, search, filter, add buttons and its actions.
- **Move to…** is in the right-click menu of every sidebar row, requests included, and opens a dialog listing the destinations. Moving a request or a collection to another scope asks first and says how many hosts and requests change variables.
- **New request** asks for the request's location as well as its name. An open request shows its scope and collection above the URL, and follows its request when it moves to another project.
- Saved passwords are kept per host and per environment.
- `data.json` is now version 5. Files from earlier versions are read and rewritten on the next save. Writes and exports larger than 8 MB are refused.
- Host rows in the sidebar show a server icon, with the connection dot after the name.
- Hosts, requests and collections move by drag and drop in the sidebar: onto a collection, or onto a top-level row for the top level. Moves have no undo.
- The sidebar shows one tree per scope: a collection holds its hosts and its requests together. An **All** / **Hosts** / **Requests** switch above the tree shows only one kind, with the collections that hold it; empty collections always show. The choice is kept across restarts (`sidebar_filter` in `settings.toml`).

### Fixes

- The Windows build starts on a machine without the Visual C++ runtime: it no longer needs VCRUNTIME140.dll.
- When the main window cannot open (for example, no usable graphics device), a message says why and the app quits, instead of running with no window.
- Host cards show the address with variables resolved for the active environment, such as `deploy@web-1.dev.shop.example.com`, instead of `${domain}`.
- The host editor shows what the address resolves to, or which variables are missing, under the address fields.
- A production environment's tab in **Variables** showed only its warning icon, without its name.
- In **Variables**, the **Value** heading lines up with the value fields.
- A request stayed highlighted in the sidebar after its tab was closed.
- A long warning on an SSH key ran into the **Actions** column instead of wrapping.
- A host editor tab is titled "web-1 · Edit host" instead of "web-1 · web-1".
- A long path in the file explorer keeps the current folder visible and cuts the start instead.
- In **Edited files**, the file name is aligned left instead of centered.
- The "File changed on the server" dialog says which button each warning is about, and warns that **Overwrite server** loses the server's changes.
- The alert for a file changed on the server goes away once the conflict is resolved.
- The app opens on the project that was open when it closed, or Home if that project was deleted.
- Text on green, red, amber and blue badges and buttons stays readable in both themes.
- A host card shows its full address on hover when the card cuts it.
- The thin line at the left of Settings is gone.
- Screen readers can select a row in the file explorer; Enter opens it.
- A checkbox's focus outline fits the checkbox and its label instead of the whole dialog width.
- Closing a request tab with unsaved changes asks first (Save, Don't save, Cancel), and quitting lists unsaved requests with unsaved files.
- On macOS, closing the window quits the app instead of leaving it running without a window.
- Update notices and save errors show even when Carapace is not the active window.
- Closing Settings returns to the tab that was open, even if tabs were opened or closed meanwhile.
- A terminal tab closed while its shell was opening no longer leaves that shell open on the server.
- A file conflict raised while no window could show it is kept until one can.

### Security

- The updater checks that a package was signed for this platform as well as for this version, so a signed binary for another system cannot be installed over the running one.
- If an update cannot put the old program back after a failed swap, the downloaded copy is kept next to it instead of being deleted.
- The variables editor no longer reads every secret value when it opens: a value is read from the keychain only when you press its eye, and cleared from the field when you hide it again unchanged.
- A private key path on a network share, or reached through a link to one, is refused, so connecting never sends your Windows credentials to that host.
- Responses kept for **Save body** stay under 128 MB in total; the oldest are dropped first.

## 0.3.0 (2026-11-22)

### Features

- German, Spanish, Brazilian Portuguese and Simplified Chinese interface, next to English and French. The language setting is now a list. With **System**, Traditional Chinese systems get English.
- Carapace checks GitHub for a new release after it starts and once a day, and offers it with **Update**, **Later** or **Skip this version**. Updates are signed and checked before they are installed; nothing is installed without your choice. **Settings > Updates** shows the version, checks on demand and turns the automatic check off. `.deb` and `.rpm` installs get a link to the release page instead of an in-place update.
- Color sets in **Settings > Colors**: Default, High contrast, Pine and Plum, each with a light and a dark version. A custom accent color can replace the set's accent; it is adjusted when text would be hard to read.
- Ctrl+Shift+R in a terminal searches the shell history, like Ctrl+R.

### Changes

- Host names must be unique within their collection only, not across the whole project or Home. Hosts in different collections can share a name.

### Known limitations

- 0.2.0 and earlier have no update check: install 0.3.0 by hand once. Later versions are offered in the app.

## 0.2.0 (2026-11-07)

### Features

- Right-click menus on file and folder rows, the empty area of a pane, transfers, SSH keys, edited files, Home project cards and the empty part of the sidebar. They open at the pointer and offer the same entries as the row's **…** menu.
- In the file panes, a right click on a selected row acts on the whole selection: transfer, copy paths, or delete with one confirmation. New entries **Open**, **Upload to remote** / **Download to local** and **Copy path**.
- Terminal menu with **Copy**, **Paste**, **Select all** and **Clear scrollback**, and the shortcuts Ctrl+Shift+C / V / A (Cmd+C / V / A on macOS). Shift+right-click opens the menu while a program uses the mouse.
- Tab titles show the collections above the host (`clavis / production · Terminal 1`); the hint gives the full location.
- When a server refuses another session on the host's connection (OpenSSH `MaxSessions`, Dropbear's channel limit), the new terminal or file explorer opens on an extra connection to the same host. It is limited to four extra connections. The server must present the same host key, and only credentials that need no input are reused.
- A log file in the app log folder records connection ids, error codes and refusal reasons, never secrets or terminal content. See the FAQ.

### Changes

- Delete removes the whole selection in a file pane, not only the focused row.
- The webview's own menu (Back, Refresh, Print) no longer opens outside text fields: its Refresh reloaded the app and closed every session.
- "Open files" is now "Browse files".
- Opening a terminal or the file explorer reports why it failed: the server refused another session, a terminal (pty), a shell or SFTP, or did not answer in time. Before, every case said to check the network.

### Fixes

- A right click on a sidebar row opened two menus at once, and the menu was squeezed against the window edge.
- A long name in a nested collection scrolled the sidebar sideways.
- The tab hint covered the sidebar.

### Security

- Pasted text loses its control characters (except tabs and line breaks), so a copied escape sequence cannot end bracketed paste and run commands.
- The clipboard is read through the Tauri clipboard plugin, allowed to read and write plain text only.

### Known limitations

- Installers are not code-signed: Windows SmartScreen and macOS Gatekeeper warn on first launch.
- Host key checked on the initial key exchange only, not on rekey.
- No keyboard-interactive authentication; SSH agent use is less tested on Windows.
- Heavy terminal output can stall the shared connection.
- Transfers on one host share a single SFTP channel.
- The right-click menus and the clipboard were checked by hand on Windows only, and the Dropbear session limit against a test server only.

## 0.1.0 (2026-11-05)

First public release, for Windows (x64, ARM64), macOS (Apple Silicon, Intel) and Linux (x64, ARM64: AppImage, deb, rpm).

### Features

- Hosts at Home or in projects, grouped in nested collections and movable between them, with a host filter and dashboards for Home and each project.
- Global and per-project variables (the project value wins) and `${var}` templates in host fields; secret variables live in the OS keychain.
- Host key verification against the app `known_hosts` and `~/.ssh/known_hosts`, with explicit prompts for unknown and changed keys.
- Password, passphrase-protected key, unencrypted key and SSH agent authentication, and a test connection in the host dialog. Passwords and passphrases are stored in the OS keychain.
- Terminal tabs sharing one SSH connection per host.
- Dual-pane SFTP explorer (local and remote) and a transfer queue with progress, cancel, conflict handling, multi-selection and drag and drop.
- A built-in editor for remote text files, and opening remote files in a local editor of your choice: saves are uploaded back with conflict detection, listed on the Edited files page.
- SSH key generation (Ed25519, RSA 4096) in a folder of your choice, import, and deployment to `authorized_keys`, with owner-only private key files.
- Dark and light themes following the system, with a manual toggle.
- English and French interface, following the system language or chosen in Settings.
- Settings: theme, language, default key type, terminal font size, external editor, privacy, stored in a readable `settings.toml`; data (projects, collections, hosts, variables, key paths) in `data.json`.
- Anonymous usage data and crash reports in four categories (launch count, feature usage, connection results, crash reports), shown at first launch before anything is sent and switchable per category, in that question and in Settings > Privacy. `DO_NOT_TRACK` turns it all off. See PRIVACY.md.
- Import and export of data as JSON (everything, Home or one project), with a preview, merge / replace / keep both, a backup before every import and Undo. Secret values are never exported.
- Installers with fixed file names, so the README download links always point to the latest version, and user documentation in `docs/`.

### Known limitations

- Installers are not code-signed: Windows SmartScreen and macOS Gatekeeper warn on first launch.
- Host key checked on the initial key exchange only, not on rekey.
- No keyboard-interactive authentication; SSH agent use is less tested on Windows.
- Heavy terminal output can stall the shared connection.
- Transfers on one host share a single SFTP channel.
- Concurrent edits of `authorized_keys` during a key deployment can be lost.
- Downloaded files on Windows inherit the folder permissions; leftover `.carapace-part` files are not removed automatically.
- Secret variables must exist before a host can reference them.
- RSA signing depends on a crate with an unfixed advisory (RUSTSEC-2023-0071).
