# Saved commands

Save the shell commands you retype on your hosts, then insert or run them from a terminal. Commands live in the same tree as hosts and requests, at Home or in a project, and use the same variables and environments.

## Save a command

**New command** is a button on Home, on a collection's page, in a project's **Commands** tab and in the list a terminal opens (see [Insert or run](#insert-or-run)). It is also in a project's **…** menu. **New command here** is in the right-click menu of a collection in the sidebar. In a terminal, select text and choose **Save as command…** in the right-click menu: the editor opens with that text.

- **Name**: unique among the commands of its collection (or of the top of its scope).
- **Command**: one or several lines, up to 8192 characters. Tab goes to the next field. Ctrl+Enter (Cmd+Enter on macOS) saves.
- **Description**: optional, up to 500 characters. It is searched too.

Click a command in the sidebar or its card on a dashboard to edit it. Its menu has **Edit**, **Duplicate**, **Move to…** and **Delete**.

A command is saved as plain text in `data.json`. Do not put passwords in it.

## Variables

Write `{{name}}` to use a [variable](variables.md). `${name}` is left to the shell, unlike in host and request fields.

| Text | Sent |
| - | - |
| `journalctl -u {{service}} -f`, with `service` = `app` | `journalctl -u app -f` |
| `echo ${HOME}` | `echo ${HOME}` |
| `docker ps --format '\{{name}}'` | `docker ps --format '{{name}}'` |
| `dir C:\logs\\{{service}}`, with `service` = `app` | `dir C:\logs\app` |

Anything else between braces, such as `{{.Names}}` or `{{ name }}`, stays as it is. Values are inserted without quotes: put quotes in the command when a value can hold spaces or characters that the shell reads.

The values are those of the terminal's host: the environment the terminal was opened with, then the project, then the global variables. A command of Home used on a project host gets the values of that project.

Secret variables are not allowed: the value would show on screen and stay in the shell history. The editor refuses them, and a command whose variable became secret later cannot be inserted or run. Let the program ask for the value, or have the command read it from a protected file on the host.

## Insert or run

Press Ctrl+Shift+P (Cmd+Shift+P on macOS) in a terminal, or choose **Insert command…** in its right-click menu. The list has the commands of the host's project, then those of Home. Type to search the names, the texts and the descriptions.

Under the list, **Text to send** shows the start of the text with its values, and the line below says whether it can be sent, or why not.

| Key | Action |
| - | - |
| Enter | **Insert**: puts the text at the cursor. You press Enter to run it. |
| Ctrl+Enter, Cmd+Enter on macOS | **Run**: sends the text, then Enter |
| Esc | Clears the search, then closes |

The text goes to the terminal that opened the list, as a paste does.

**Run** shows the whole text and asks first when it has several lines, when it is too long for the preview, or when a variable it uses is empty: with an empty `dir`, `rm -rf {{dir}}/*` is another command. For an empty variable, the question opens on **Cancel**. If the terminal changes while the question is open, nothing is sent and Carapace asks again.

**Insert** needs bracketed paste for a text with several lines or with tabs. zsh, fish and bash 5.1 or later turn it on at their prompt. Without it, the shell would run each line as it arrives and complete on each tab, so **Insert** is disabled. **Run** still works, and asks first.

Carapace does not know what is on screen: in an editor or at a password question, the text goes there.

## Export, import and older versions

Commands are part of [export and import](settings.md#data), written as you typed them. Check that none holds a password before you share a file.

As soon as you save a command, `data.json` uses a newer format. Versions of Carapace before commands refuse that file, and an exported file that holds commands, instead of dropping them. When the last command is deleted, `data.json` goes back to the earlier format.
