//! Room sessions on top of `orbit-network`.
//!
//! - [`HostRoom`]: listens on one adapter, admits participants holding a
//!   valid invite, relays every shared screen to the participants subscribed
//!   to it (per-participant congestion handling and encode choice), and gives
//!   the host full control over membership and sharing.
//! - [`ViewerSession`]: joins a room, receives the chosen screens, shares its
//!   own screen through [`Uplink`], survives network interruptions by resuming
//!   its identity, and reports why a session ended.
//! - Handover: a leaving host asks a participant to open a room
//!   ([`HostRoom::hand_over`]), checks it is reachable ([`probe_room`]) and
//!   moves everyone there ([`HostRoom::close_moved`]).
//!
//! Media crosses into the session through plain, bounded channels so capture
//! and decode threads never block on the network.

mod host;
mod link;
mod receive;
mod reorder;
mod router;
mod sender;
mod viewer;

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub use host::{HostError, HostEvent, HostRoom, HostSettings, InternetStatus, LeaveReason, MediaSink, ViewerStat};
pub use orbit_network::{PeerInfo, RejectReason, Subscription, ViewerReport};
pub use router::{Delivery, MediaRouter};
pub use viewer::{
    EndReason, NetStats, Uplink, ViewerCommandHandle, ViewerEvent, ViewerSession, ViewerSettings, probe_room,
};

/// Event callback. Called from network tasks; implementations must not block.
pub type EventSink<E> = Arc<dyn Fn(E) + Send + Sync>;

pub(crate) fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}
