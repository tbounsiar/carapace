//! The transport of a request sent through a saved host: a `direct-tcpip` channel on the
//! host's SSH connection. The server resolves and connects to the target; nothing listens on
//! this computer, and TLS still runs end to end against the URL's host.

use std::time::Duration;

use russh::ChannelOpenFailure;

use super::error::{HttpError, ViaKind};
use super::target::Endpoint;
use super::transport::{BoxIo, Connecting, Transport};
use crate::ssh::SessionRef;

/// Answered for the originator of every channel: the real local address is not the server's
/// business, and RFC 4254 leaves the value to the client.
const ORIGINATOR: (&str, u32) = ("127.0.0.1", 0);

pub struct SshChannel {
    session: SessionRef,
    /// The saved host's name, for errors.
    via: String,
    /// For the log only.
    connection_id: String,
}

impl SshChannel {
    pub fn new(session: SessionRef, via: String, connection_id: String) -> Self {
        Self {
            session,
            via,
            connection_id,
        }
    }

    fn ended(&self) -> bool {
        self.session.handle.is_closed() || self.session.ended.borrow().is_some()
    }
}

fn kind_of(reason: &ChannelOpenFailure) -> ViaKind {
    match reason {
        ChannelOpenFailure::AdministrativelyProhibited | ChannelOpenFailure::UnknownChannelType => {
            ViaKind::Prohibited
        }
        ChannelOpenFailure::ConnectFailed => ViaKind::Unreachable,
        ChannelOpenFailure::ResourceShortage | ChannelOpenFailure::Other { .. } => ViaKind::Other,
    }
}

impl Transport for SshChannel {
    fn connect<'a>(&'a self, host: &'a str, port: u16, budget: Duration) -> Connecting<'a> {
        Box::pin(async move {
            let fail = |kind| HttpError::Via {
                kind,
                host: Endpoint {
                    https: false,
                    host: host.to_owned(),
                    port,
                }
                .display(),
                via: self.via.clone(),
            };
            if self.ended() {
                return Err(fail(ViaKind::Ended));
            }
            // The open runs in its own task: a send cancelled or timed out while the server has
            // not answered yet would otherwise drop the open half-way, and russh would register
            // the late confirmation with no owner and never close it (a dropped `Channel`
            // sends no CHANNEL_CLOSE; only a dropped stream does).
            let (tx, rx) = tokio::sync::oneshot::channel();
            let handle = self.session.handle.clone();
            let target = host.to_owned();
            tokio::spawn(async move {
                let opened = handle
                    .channel_open_direct_tcpip(target, u32::from(port), ORIGINATOR.0, ORIGINATOR.1)
                    .await;
                if let Err(Ok(late)) = tx.send(opened) {
                    let _ = late.close().await;
                }
            });
            match tokio::time::timeout(budget, rx).await {
                Ok(Ok(Ok(channel))) => Ok(Box::new(channel.into_stream()) as BoxIo),
                Ok(Ok(Err(russh::Error::ChannelOpenFailure(reason)))) => {
                    // The reason code only: the description the server sent is peer text.
                    log::warn!(
                        "connection {}: the server refused a forwarding channel (reason code {})",
                        self.connection_id,
                        reason.code()
                    );
                    Err(fail(kind_of(&reason)))
                }
                Ok(_) if self.ended() => Err(fail(ViaKind::Ended)),
                Ok(_) => Err(fail(ViaKind::Other)),
                Err(_) => Err(fail(ViaKind::Other)),
            }
        })
    }
}
