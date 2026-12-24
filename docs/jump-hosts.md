# Jump hosts

A host that this computer cannot reach directly can be reached through another saved host, like `ProxyJump` in OpenSSH. That other host is its jump host (often called a bastion). A jump host can have a jump host of its own, up to four in a row.

## Choose a jump host

Edit the host and pick one under **Jump host**. The list holds the other hosts of the same project, or of Home for a host saved at Home. **None (direct connection)** is the default. The line under the field shows the resulting route, for example `Route: bastion → app-gw → db-1`.

Hosts that would make a loop, or a route of more than four jump hosts, are not listed. **Test connection** tests the whole route as it is in the form.

A bastion used by several projects has to be saved in each of them.

## Connect

Connecting opens each host of the route in order, then the host. The status names the one being connected: `Connecting to bastion (1 of 3)`. Every host of the route has its own host key check and its own password or passphrase; the prompts say which host they are for.

- A jump host that is already connected in the same environment is reused, without prompts.
- A jump host opened this way stays connected until you disconnect it, and starts its own tunnels marked **Start when <host> connects**.
- **Cancel**, or refusing a host key, stops the connect and closes the jump hosts it opened, unless something else uses them.
- When a host of the route fails, the message names it. The ones before it stay connected, so a retry does not ask for their passwords again.

Terminals, files, tunnels, HTTP requests sent through the host, key deployment and the external editor all use the route.

Editing a host does not change an open connection: a new address or jump host applies the next time it connects. Hosts already connected through a jump host you edit stay connected. New connections through it are refused until you disconnect it, so that nothing goes over the old route.

## Disconnect

Disconnecting a jump host also disconnects the hosts reached through it; Carapace lists them and asks first. When the connection to a jump host is lost, the hosts behind it are lost too.

## Missing jump host

A host whose jump host was deleted, or moved to another project, shows **Host missing** and does not connect until you choose another one or **None**. It is never connected directly instead. The delete and move confirmations name the hosts concerned.

## What a jump host can see

Each connection is a full SSH connection from this computer, carried by a forwarding channel (`direct-tcpip`) of the host before it. The jump host sees the address of the next host and encrypted traffic. It never receives the next host's password, key or passphrase, and your SSH agent is not forwarded.

A password saved for a host behind a jump host is tied to its whole route: change the route and Carapace asks for it again.

Known host keys are stored by address and port. Two servers with the same private address behind different jump hosts share an entry, so the second one is reported as a changed key, as in OpenSSH.

## Errors

- **The jump host does not allow port forwarding**: its SSH server refuses forwarding (`AllowTcpForwarding no` or a `PermitOpen` rule in OpenSSH).
- **The jump host could not reach the address**: the next host is down, or its address is not valid from the jump host's network.
- **The jump host was edited since it connected**: disconnect it, then connect again.
- **The host changed while connecting**: it was edited while a password or host key prompt was open. What you typed was not sent; connect again.

## Limits

- **New system terminal** is not available for a host with a jump host.
- A host behind a jump host that sends data faster than it is used slows down once 8 MB are waiting. If less than 64 KB is used in 10 seconds after that, its connection is closed, so that it does not block the other hosts behind the same jump host.
- Jump hosts from `~/.ssh/config` are not read, and a jump host cannot be typed by hand.

## Data

The jump host is saved in `data.json` and is part of export and import. Files that hold a jump host use a newer format version, which older versions of Carapace refuse instead of connecting directly. An imported host whose jump host is not in the file or the target project is imported with **Host missing**. The import dialog lists every host whose jump host changes, and every request whose **Send through** host does. When they would connect directly from now on, it asks you to accept that first. Connected hosts that an import disconnects are named too, the ones behind a deleted jump host included.
