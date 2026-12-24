mod cut;
mod ends;
mod error;
mod known_hosts;
mod manager;
#[cfg(any(test, feature = "test-support"))]
pub mod test_server;
#[cfg(any(test, feature = "test-support"))]
pub mod test_sftp;

pub use ends::{ConnectionEnd, ConnectionEvent, EndReason};
pub use error::SshError;
#[cfg(test)]
pub use manager::MAX_EXTRAS;
pub use manager::{
    AuthKind, ChannelError, ConnectEvent, ConnectState, Connected, ConnectionInfo, Credential,
    Emit, Hop, HostIdentity, HostTestResult, IsCurrent, Lease, RegisteredKey, SecretSource,
    SessionEnd, SessionRef, SshManager, Target, TargetAuth, TestTicket, connection_id,
    split_connection_id,
};
