# SSH tunnels

A tunnel forwards a port of this computer to a service the SSH server can reach: a database that only listens on the server, an admin page on its private network. It is the same as `ssh -L 127.0.0.1:<local port>:<remote host>:<remote port>`. Each host keeps its own list of tunnels.

## Open the Tunnels tab

Right-click a host in the sidebar (or use the host's menu on the dashboard card) and pick **Tunnels**. The tab lists the host's tunnels with their state. Opening it does not connect.

## Add a tunnel

Click **Add tunnel** and fill in:

- **Local port**: the port on this computer, 1 to 65535. It always listens on `127.0.0.1`, so only programs on this computer can use it. There is no option to listen on other addresses.
- **Remote host**: the address as seen from the SSH server. `localhost` is the server itself. It may use `${var}` variables.
- **Remote port**: a number or a `${var}` variable.
- **Label**: optional, shown instead of `127.0.0.1:<port>`.
- **Start when <host> connects**: starts the tunnel each time the host connects.

Two tunnels of the same host cannot use the same local port.

## Start and stop

**Start** runs the tunnel on the host's connection for the active environment. When the host is not connected, it connects first with the usual prompts (host key, password or passphrase). Variables are resolved at that moment; editing a running tunnel applies the next time it starts.

Point your client at `127.0.0.1:<local port>` rather than `localhost`: some clients try the IPv6 address `::1` first, which the tunnel does not listen on.

While it runs, the row shows **Listening**, the number of open connections and the bytes in each direction. Each client that connects to the local port gets its own forwarding channel (`direct-tcpip`) on the SSH connection; the server resolves the remote host and opens the TCP connection. A tunnel carries at most 64 clients at once; more wait until one closes.

**Stop** closes the listening port and every open connection of the tunnel. Disconnecting the host, losing the connection, deleting the host or moving it to another project stops its tunnels too; the row then says it stopped with the connection.

A tunnel started under one environment keeps running there when you switch the active environment. The tab shows those tunnels on a separate line with **Stop them**.

## Errors

- **Port in use**: another program, or another tunnel of Carapace, already listens on that local port. Carapace does not pick another port. When it is one of its own tunnels, the message names it. Two hosts, or one host under two environments, can save the same local port; only one of them can run at a time.
- **Administrator rights**: on Linux, ports below 1024 need them. Pick a port above 1023.
- **The host does not allow port forwarding**: the server refused the forwarding channel (`AllowTcpForwarding no` or a `PermitOpen` rule in OpenSSH). The tunnel stops.
- **Could not reach the target**: the server could not connect to the remote host and port. The tunnel keeps listening and shows the last failure until a connection succeeds.
- **Missing variables**: the remote host or port uses a variable that has no value in the active environment.

## Data

Tunnels are saved with their host in `data.json` and are part of export and import. They hold no secret. An imported tunnel that is new, or differs from the one you had, comes in with **Start when <host> connects** off.

As with `ssh -L`, any program or user on this computer can connect to the local port while the tunnel runs and reach the target through your SSH session.
