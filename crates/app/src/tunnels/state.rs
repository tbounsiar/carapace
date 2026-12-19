//! What a tunnel row shows, from the core's status and the app's own pending state. Plain
//! functions so the texts are tested without a window.

use carapace_core::tunnel::{Ended, Fault, State, Status};
use gpui_kit::SharedString;

use crate::files::listing::format_size;
use crate::i18n::{t, tf};

/// App-side state of a (connection, tunnel) the core does not know about yet, or failed to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pending {
    Starting,
    Failed(SharedString),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Stopped,
    /// Ended with its connection; stays until the next start or stop.
    Closed,
    Starting,
    Listening {
        open: usize,
        bytes_in: u64,
        bytes_out: u64,
        /// The target of the last failed client, while no later client got through.
        unreachable: Option<String>,
    },
    Refused,
    Failed(SharedString),
}

impl Row {
    pub fn of(status: Option<&Status>, pending: Option<&Pending>) -> Self {
        if pending == Some(&Pending::Starting) {
            return Self::Starting;
        }
        if let Some(s) = status
            && s.state == State::Listening
        {
            return Self::Listening {
                open: s.open,
                bytes_in: s.bytes_in,
                bytes_out: s.bytes_out,
                unreachable: (s.fault == Some(Fault::Unreachable)).then(|| s.target.clone()),
            };
        }
        if let Some(Pending::Failed(text)) = pending {
            return Self::Failed(text.clone());
        }
        match status.map(|s| s.state) {
            Some(State::Ended(Ended::Refused)) => Self::Refused,
            Some(State::Ended(Ended::ConnectionClosed)) => Self::Closed,
            _ => Self::Stopped,
        }
    }

    /// Start/Stop shows Stop while the tunnel listens.
    pub fn running(&self) -> bool {
        matches!(self, Self::Listening { .. })
    }

    pub fn failed(&self) -> bool {
        matches!(self, Self::Refused | Self::Failed(_))
    }

    pub fn word(&self) -> SharedString {
        match self {
            Self::Stopped | Self::Closed => t("tunnels.state.stopped", "Stopped"),
            Self::Starting => t("tunnels.state.starting", "Starting…"),
            Self::Listening { .. } => t("tunnels.state.listening", "Listening"),
            Self::Refused | Self::Failed(_) => t("tunnels.state.failed", "Failed"),
        }
    }

    /// The second line and whether it is a warning.
    pub fn line(&self, host: &str) -> Option<(SharedString, bool)> {
        match self {
            Self::Stopped | Self::Starting => None,
            Self::Closed => Some((
                t("tunnels.closed", "Stopped when the connection closed."),
                false,
            )),
            Self::Listening {
                unreachable: Some(target),
                ..
            } => Some((
                tf(
                    "tunnels.unreachable",
                    "Last connection failed: {host} could not reach {target}.",
                    &[("host", host), ("target", target)],
                ),
                true,
            )),
            Self::Listening {
                open,
                bytes_in,
                bytes_out,
                ..
            } => Some((activity(*open, *bytes_in, *bytes_out), false)),
            Self::Refused => Some((
                tf(
                    "tunnels.refused",
                    "{host} does not allow port forwarding.",
                    &[("host", host)],
                ),
                false,
            )),
            Self::Failed(text) => Some((text.clone(), false)),
        }
    }
}

pub fn activity(open: usize, bytes_in: u64, bytes_out: u64) -> SharedString {
    tf(
        "tunnels.activity",
        "{open} open · {in} in · {out} out",
        &[
            ("open", &open.to_string()),
            ("in", &format_size(bytes_in)),
            ("out", &format_size(bytes_out)),
        ],
    )
}

/// `127.0.0.1:5432 → db:5432`, the remote side as typed.
pub fn route(local_port: u16, remote_host: &str, remote_port: &str) -> String {
    format!("127.0.0.1:{local_port} → {remote_host}:{remote_port}")
}

/// Field errors of the tunnel form; `None` everywhere when it can be saved.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct FieldErrors {
    pub local_port: Option<SharedString>,
    pub remote_port: Option<SharedString>,
}

impl FieldErrors {
    pub fn is_empty(&self) -> bool {
        self.local_port.is_none() && self.remote_port.is_none()
    }
}

/// A literal port from 1 to 65535.
pub fn port_number(text: &str) -> Option<u16> {
    text.trim().parse::<u16>().ok().filter(|p| *p > 0)
}

/// Checks the form: `taken` are the local ports of the host's other tunnels.
pub fn check(local_port: &str, remote_port: &str, taken: &[u16], host: &str) -> FieldErrors {
    let local_port = match port_number(local_port) {
        None => Some(t(
            "tunnels.errors.localPort",
            "Enter a port from 1 to 65535.",
        )),
        Some(port) if taken.contains(&port) => Some(tf(
            "tunnels.errors.portTaken",
            "Another tunnel of {host} uses port {port}.",
            &[("host", host), ("port", &port.to_string())],
        )),
        Some(_) => None,
    };
    let remote = remote_port.trim();
    // A variable is checked by the core when saved and resolved when the tunnel starts.
    let remote_port = (port_number(remote).is_none() && !remote.contains("${")).then(|| {
        t(
            "tunnels.errors.remotePort",
            "Enter a port number or a variable such as ${db_port}.",
        )
    });
    FieldErrors {
        local_port,
        remote_port,
    }
}
