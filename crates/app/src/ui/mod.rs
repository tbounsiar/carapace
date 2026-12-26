//! App-specific components shared by screens. Each is a `RenderOnce` builder that implements
//! `Styled`, so callers adjust layout and spacing (`.w_full()`, `.p_2()`) without new variants.

mod empty_state;
mod file_header;
mod file_row;
mod host_card;
mod kv_table;
mod method_badge;
mod notice;
mod path_bar;
mod request_card;
mod status_dot;
mod transfer_row;

pub use empty_state::EmptyState;
pub use file_header::FileHeader;
pub use file_row::FileRow;
pub use host_card::HostCard;
pub use kv_table::{KvRow, KvTable};
pub use method_badge::{MethodBadge, method_label};
pub use notice::{any_window, notify};
pub use path_bar::PathBar;
pub use request_card::RequestCard;
pub use status_dot::{DotStatus, StatusDot};
pub use transfer_row::{TransferRow, TransferTone};
