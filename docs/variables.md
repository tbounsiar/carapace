# Variables

Variables let several hosts share values, such as a jump hostname, a username or a password, and change them in one place.

![Project variables, with a missing variables message](images/variables-light.png)

## Global and project variables

- **Global variables** (sidebar, bottom) apply everywhere.
- **Project variables** apply to the hosts of one project. Open them from the project's **Variables** tab.

A project host looks up a name in its project first, then in the global variables: **a project variable wins over a global one** with the same name. A host at Home uses global variables only.

Edit the table, then **Save**. **Cancel** drops unsaved changes; leaving the page with unsaved changes asks first.

## Environments

A project can have environments, such as Dev, Staging and Prod. Each environment holds its own values, plain or secret, for any variable name. Create one with **New environment…** in the environment selector at the top of the sidebar, or with **+** in the project's **Variables** tab. Its kind (Development, Staging, Production, Other) sets its color; production environments also show a shield.

The active environment is picked in the selector, per project. A host then looks up a name in the active environment, then the project, then the global variables. **No environment** uses project and global variables only.

- Switching the active environment never disconnects anything. A connection keeps the environment it was opened with, and its tabs show it. The same host can be connected in Dev and Prod at the same time.
- The **Overview** in the **Variables** tab shows, for each variable, what every environment resolves to, where the value comes from, and which ones are missing.
- **Duplicate** copies an environment's plain values; secret variables are copied without their values.
- Deleting an environment deletes its secret values and the passwords saved for it, and closes the connections opened with it.
- Passwords saved when connecting are kept per host and per environment.

## Using variables in hosts

In the host editor, the **Hostname**, **Port**, **Username** and **Key path** fields accept `${name}` anywhere in the text:

| Field | Value | Variables | Result |
| - | - | - | - |
| Hostname | `${env}.db.example.com` | `env` = `staging` | `staging.db.example.com` |
| Username | `${user}` | `user` = `deploy` | `deploy` |
| Key path | `~/.ssh/${key}` | `key` = `id_ed25519` | `~/.ssh/id_ed25519` |

- Write `$$` for a literal `$`. Any other `$` is kept as is, but `${` must start a valid reference.
- Names start with a letter or `_`, then letters, digits, `_`, `.` or `-`, up to 64 characters. Lookup is case-sensitive, but two variables in one scope cannot differ only by case.
- Values are inserted as they are; a value that contains `${other}` is not expanded again.

The host editor previews the result ("Resolves to …") as you type.

[Saved commands](commands.md#variables) write a variable as `{{name}}` instead, because `${name}` belongs to the shell.

## Secret variables

Set the **Type** of a variable to **Secret** for passwords and passphrases. Its value is stored in the system keychain, never in `data.json`. The field shows it masked; press the eye to show or hide it. An empty field reads **Not set**.

- The host's **Password** and **Passphrase** fields only take a secret variable, picked from a list. The other fields only take plain variables, because they are displayed and appear in messages.
- The variable must exist before a host can pick it. Create it here first.
- Renaming a secret variable keeps its value: the editor saves it under the new name.
- If a secret variable has no value when you connect, Carapace uses the password saved for that host and environment, if any, or asks.

## Missing variables

If a host references a variable that is not defined in its scope, the connection is not attempted and a notification lists the names:

> **Missing variables**
> Missing variables: host, login. Define them in the global, project or environment variables.

The host card and the host page show the same list in place of the address. Define the variables in the active environment, the project or the global variables, or edit the host. With an environment active, the message names it ("Missing variables in Prod") and links to its variables.
