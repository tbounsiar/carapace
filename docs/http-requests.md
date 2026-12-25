# HTTP requests

A request is an HTTP call saved next to your hosts: a method, a URL, query parameters, headers, a body and authentication. It uses the same variables and environments as the hosts of its project, so one request can be sent to Dev or Prod by switching the active environment.

![A request with its query parameters and a JSON response](images/http-request-light.png)

## Create and open a request

A request can live wherever a host can: at Home, in a project, or in any collection. Create one with **New request** on the Home page or in a project's **Requests** tab, or **New request here** in a collection's menu. The dialog asks for its name and its **Location**: the top level or a collection of the scope. Its name must be unique among the requests of its collection; a host and a request can share a name.

Click a request in the sidebar to open it in a workspace tab, next to the terminal and file tabs. A request has at most one tab. The sidebar filter also matches request URLs, and each project's page has a **Requests** tab with search. Requests also show as cards on Home and on collection pages, next to the hosts.

Rename, duplicate, **Move to…** and delete are in the right-click menu of the request in the sidebar. **Duplicate** copies the saved request, not unsaved edits. Moving a request to another scope changes the variables it resolves with, so Carapace asks first. An open request shows where it is (scope and collections) above its URL.

## Edit and send

The request bar holds the method, the URL, **Send** and **Save**. Below it, the tabs **Params**, **Headers**, **Body**, **Auth** and **Settings** edit the rest.

- **Ctrl+Enter** sends from anywhere in the tab. While a request is running, **Send** becomes **Cancel**.
- **Ctrl+S** saves. Send uses the request as it is in the tab, saved or not. Closing a tab or quitting with unsaved changes asks first.
- A query typed in the URL moves to **Params** when you leave the field, press Enter, send or save. It moves whole: when a part has no `=`, is not valid text, uses a plain variable whose value holds `%`, `&`, `+` or `#`, or would make more than 100 rows, the query stays in the URL and a line says why. It is sent either way. Params encodes special characters, so `t=12:00` goes out as `t=12%3A00`, which servers read the same. A request saved with a query in its URL keeps it until you edit the URL. Unchecked rows stay in the table but are not sent.
- **Body** is None, Text (with its content type, `text/plain` by default), JSON, Form (`application/x-www-form-urlencoded`) or Multipart. Multipart carries text parts only; file parts are not supported yet. JSON is sent as typed, even when it does not parse. **Format** re-indents a JSON body, and a Text body in JSON, XML, HTML or CSS (by its content type, or by its first characters when the content type is blank or `text/plain`). `${name}` references stay as typed. Only whitespace changes, plus the optional `;` before a `}` in CSS. In HTML only the whitespace between and inside tags moves: an HTML body is left unchanged when formatting would touch the whitespace inside its text, a multi-line script or style, or a `pre` or `textarea`. A body that does not parse is left unchanged, and a warning line below says why: not valid, not formattable without changing its content, or formatting stopped (too slow, nested too deeply, or other bodies still formatting).
- **Headers** lists the headers Carapace adds when you don't set them under **Automatic headers**: `Host`, `User-Agent: Carapace/<version>`, `Accept: */*`, `Content-Type` from the body, `Content-Length` and `Accept-Encoding: gzip, deflate`. A header you add with the same name replaces the automatic one.
- **Settings** has **Follow redirects** (on by default, at most 10) and **Timeout** (30 seconds by default, 1 to 300). The timeout covers connecting, TLS and the whole response.

Limits: the URL is at most 8 KB, the body text at most 1 MB, and each table at most 100 rows.

## Variables and environments

Every text field accepts `${name}`, with the rules described in [Variables](variables.md). A project request looks a name up in the active environment, then the project, then the global variables. A request at Home uses global variables only.

The line under the request bar shows the resolved URL and the environment the request will be sent in. Switching the active environment updates it at once. A missing variable is named there, with a link to add it. Sending with a missing variable, or with a secret that has no value on this computer, sends nothing. The error has a button that opens the variables to fill in; the request tab stays open with your edits.

There is no confirmation before sending in a production environment. The production marker (red, with a shield) is shown next to the URL and on the response.

## Secrets in requests

A request never stores a secret value. It references secret variables:

- **Auth** > **Basic** takes a username and a password picked from the secret variables. **Bearer** takes a token picked the same way and sends `Authorization: Bearer …`.
- **API key** sends a secret variable in a header (`X-API-Key` by default) or in a query parameter (`api_key` by default). An enabled row with the same name in **Headers** or **Params** is sent instead of the key, and a line says so. `Host`, `Content-Length` and `Transfer-Encoding` are refused as header names.
- Query values, header values, the body and form or multipart values can also reference a secret variable with `${name}`.
- A secret variable cannot appear in the URL's scheme, host, port, path or fragment, nor in a parameter or header name. Put it in a header or a query parameter instead.

Secret values are resolved from the system keychain when the request is sent, and never reach the interface. Everywhere the request or its response is shown, a secret value is replaced by `••••••`, with the variable's name next to it. If the server sends a secret value back in its headers or body, the response shows `••••••` there too and says so.

When the URL uses plain `http://` to a host other than `localhost`, `127.0.0.1` or `::1`, and the request uses a secret, a warning says the secret goes over an unencrypted connection. The request is still sent.

On a redirect to another origin (scheme, host or port), Carapace drops `Authorization`, `Cookie`, `Proxy-Authorization` and every header that used a secret. The **Request** tab of the response lists the hosts they were not sent to. A 307 or 308 redirect to another origin is not followed when the body holds a secret.

## Responses

The response shows the status, the total time (including redirects), the size and the environment it was sent in. Its tabs are:

- **Body**: shown formatted (**Pretty**) or as received (**Raw**). Ctrl+F searches. Bodies compressed with gzip or deflate are decoded.
- **Headers**: the response headers in received order.
- **Request**: what was actually sent after resolving variables, with the secrets that were used and where, and the redirects followed.

**Pretty** picks the format from the `Content-Type` header, or from the first characters of the body when the header names none of these:

| Format | Content types | Shown as |
|---|---|---|
| JSON | `application/json`, `*+json` | indented with two spaces |
| XML | `application/xml`, `text/xml`, `*+xml` (SOAP, Atom, RSS, SVG) | one element per line; elements that hold text or have `xml:space="preserve"` are kept as received |
| HTML | `text/html` | indented; inline text and `<pre>` stay as received, scripts and styles are only re-indented |
| CSS | `text/css` | one declaration per line |
| Form | `application/x-www-form-urlencoded` | one decoded `name = value` per line |

Formatting only changes whitespace (CSS may also get the optional `;` before a `}`). A body that does not parse, is nested very deeply, takes more than 2 seconds to format or is larger than 1 MB is shown as received. YAML, JavaScript and other types are always shown as received.

The first 5 MB of a text body are shown. Carapace reads at most 50 MB of a response; past that, the download stops and the response says so. A body that is not text (an image, an archive) is not shown: save it instead.

**Save body…** writes the body as received to a file you pick, owner-only. **The saved file is not redacted**: if the server sent a secret value back, the file contains it.

The current response stays in memory only. It is dropped when you send again, close the tab or quit. Responses are never written to `data.json` or logs; what the history keeps of them is described below.

## History

**History**, at the right of the response, lists the past sends of the request, newest first: status, method, URL, time, duration, size, environment and host sent through. Failed and cancelled sends are listed too. A send refused before anything left this computer (a missing variable, a secret with no value, an invalid URL, a host that is not connected) is not.

Click an entry, or press Enter, to see what was sent and the response headers. Esc goes back one level, Delete deletes the entry after asking.

**Restore request** puts the request of an entry back in the editor, as an unsaved change: the saved request changes only when you save. When the tab has unsaved changes, Carapace asks before replacing them. **Undo**, below the URL, puts the previous text back until the next edit, send or save. The active environment does not change; when it is not the one the entry was sent in, the line below the URL says so.

What is kept, in **Settings** > **HTTP requests** > **Request history**:

- **Without response bodies** (default): everything but the response body.
- **With response bodies**: also the first 1 MB of text bodies. Other bodies (images, archives) are never stored. A response body can hold a credential that Carapace cannot recognise, such as an access token a login returns.
- **Off**: new sends are not recorded. What is already stored stays until you clear it.

Each request keeps its last 50 entries, and all requests together at most 2,000 entries and 100 MB; the oldest go first. **Clear…** in the history empties the one of the request, **Clear all history…** in Settings empties all of them. Deleting a request, a collection or a project deletes the history of its requests; the history of requests an import removed goes at the next start. The history is never exported.

Entries are in `history.db`, in the Carapace folder. Their contents are encrypted (XChaCha20-Poly1305) with a random key kept in the system keychain. The file shows in clear only the ids of the entries and requests, the times and the sizes. Without the keychain nothing is recorded, and the response says so. A program that runs in your unlocked session can read the key, as for any keychain entry.

- Secret variables are stored as `••••••`, as on screen.
- The values of sensitive response headers (`Set-Cookie`, `Authorization`, names with "token", "secret" or similar) and of parameters with such names in the addresses they hold are replaced by `••••••` before they are stored. A credential under a name Carapace does not recognise is stored, encrypted like the rest.
- A password typed as plain text in a URL, a header or a body is part of the request, so it is in the entry, encrypted like the rest.
- Deleted entries are overwritten in the file. The disk itself may keep older copies of its blocks.

If the key is gone (keychain entry removed, folder copied from another computer) or the file is damaged, the history says so and offers **Start a new history…**. Carapace never deletes it on its own. Sending works in all these cases.

## Certificates and network

HTTPS certificates are verified against the operating system's trust store. There is no option to accept an untrusted, expired or mismatched certificate. Carapace does not read the `HTTP_PROXY` or `HTTPS_PROXY` variables and does not add custom certificate authorities. Requests use HTTP/1.1.

## Send through a host

A request can be sent from one of your saved SSH hosts instead of from this computer, for an API that is only reachable from that server's network (an internal service, `http://localhost:8080` on the server itself). Pick the host with the button between the URL and **Send**: **Direct** sends from this computer, the menu lists the hosts of the request's project (the Home hosts for a Home request). The choice is saved with the request.

- The request goes over the host's SSH connection for the active environment, the one terminals and files of that host use. When it is not open, **Send** opens it first with the usual prompts (host key, password or passphrase); closing a prompt cancels the send, and **Cancel** closes the prompt unless a terminal or another tab waits for the same connection. Nothing connects without them.
- Carapace opens an SSH forwarding channel (`direct-tcpip`) to the URL's host and port for each request and each redirect. The server resolves the name and opens the TCP connection; nothing listens on a port of this computer. A redirect is followed only when it stays on the request's host and port. A redirect to any other host or port is not followed: the response is the 3xx itself, with a note naming where it pointed. Following it would let the server you called send your next request to an address inside the SSH host's network (`127.0.0.1`, a cloud metadata address, a private range).
- HTTPS is still verified on this computer against the URL's host name, as for a direct request. The SSH server only sees encrypted bytes. With `http://`, the part between the server and the target is not encrypted.
- The response shows `via <host> · <environment>`.
- The server must allow TCP forwarding (`AllowTcpForwarding` in OpenSSH, on by default). When it refuses, the response says that the host does not allow port forwarding; when the server cannot reach the target, it says so with the target's host and port.
- A host that was deleted or moved to another project shows **Host missing**. The request still saves; sending is refused until you pick another host or **Direct**.

## Import from curl or Postman

**Import curl…** and **Import Postman collection…** are in the **Import** menu of Home, a project and a collection page, and in the context menu of a collection. They create requests in that place. Nothing is written until you press **Import**.

### curl

Paste a command; the preview updates as you type. Quoting from bash, Windows cmd (`^`) and PowerShell (`` ` ``) is read. Shell variables such as `$TOKEN` are not expanded: they stay as text.

Read: the method (`-X`, or POST when there is a body, HEAD with `-I`), the URL and its query, `-H`, `-d`, `--data-raw`, `--data-binary`, `--data-urlencode`, `--json`, `-G`, `-u`, `--oauth2-bearer`, `-F` text fields, `-b`, `-A`, `-e` and `-m`. A JSON body becomes a JSON body, `a=b&c=d` a form, `-F` a multipart body. `-L`, `--compressed` and the usual output options have no effect. `-k` is reported and not applied: certificates are always verified. A body or part that reads a file (`@file`), digest and NTLM authentication and curl options Carapace has no equivalent for are listed in the preview.

### Postman

Pick a collection file in format v2.0 or v2.1 (up to 8 MB). The collection becomes a collection, its folders become nested collections, and each request keeps its method, URL, query, headers, body (raw, JSON, urlencoded, form data text fields) and Basic or Bearer authentication, inherited from its folder or the collection when it sets none. `{{name}}` becomes `${name}`. A Postman environment file is also accepted and gives variables only.

Listed in the preview, and not imported: pre-request and test scripts, file bodies and file fields, GraphQL bodies, other authentication types, dynamic variables such as `{{$guid}}` (kept as text), requests with a method Carapace does not send, and folders nested more than 16 levels deep.

### Variables and credentials

The variables of the collection (or of the environment file) can be added to the scope you import into: the project's, or the global ones at Home. A variable that already exists there is kept as it is.

Credentials are never written in a request. A bearer token, a Basic password, a value in a sensitive header (`Authorization`, `Cookie`, `X-Api-Key`...), query parameter or form field, and every Postman variable that is secret by type, by name or by use, becomes a secret variable that the request refers to with `${name}`. The preview lists them by name and place, not by value. Without your confirmation the secret variables are created empty; with **Store these credentials in the keychain** their values go to the system keychain, as for any secret variable, and not to `data.json`.

Only fields and variables with a sensitive name are recognised. A credential inside a raw or JSON body stays in the body, and the preview warns when the body mentions a password, token or secret. A collection variable with a neutral name keeps its value as a plain variable. Check both before you import.

## Import and export

Exported files include requests, in data format version 2, 3 when a host has a jump host, or 4 when a request uses an API key. They contain the `${name}` references, never secret values. When an import would send a secret variable to a new address, the import summary lists the request and the origin, as it does for hosts. A request keeps the host it is sent through when that host is imported with it into the same project; otherwise it shows **Host missing** and is not sent until you pick a host or **Direct**. Older versions of Carapace cannot import a file that contains requests. A version that does not know API keys refuses an export or a `data.json` that holds one, instead of dropping the authentication.
