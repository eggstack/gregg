//! Client-daemon modules and same-host IPC boundary. The daemon owns network
//! state; frontends receive complete documents over a versioned local protocol.
//! See `architecture/gregg-client.md` for ownership and lifecycle rules.

pub mod cron;
pub mod daemon;
pub mod frontend;
pub mod identity;
pub mod ipc;
pub mod launch;
pub mod protocol;
pub mod snapshot;
pub mod startup;

pub use daemon::{
    attach, run_daemon, status, stop, AttachError, Attachment, DaemonError, DaemonStatus,
};
pub use frontend::{
    ControlSink, EggpoolIntentRequest, FrameStream, FrontError, FrontendLink, FrontendSender,
};
pub use identity::{
    client_daemon_id, fallback_socket_path, primary_socket_path, socket_candidates,
    ClientDaemonIdentity,
};
pub use ipc::{BoundEndpoint, Connection, TransportError};
pub use launch::{
    adjacent_daemon_executable, ensure_running, ensure_running_with_executable, restart,
    verify_gregg_client_executable, DaemonExecutable, EnsureError,
};
pub use protocol::{
    classify, encode_frame, parse_length, DaemonRequest, DecodeError, EncodeError,
    FrameDisposition, FrontendFrame, HelloPayload, VersionMismatchPayload, LEN_PREFIX_BYTES,
    MAX_FRAME_BYTES, PROTOCOL_VERSION,
};
pub use snapshot::{FrontendSnapshot, PresentationState, SystemSnapshotDto};
pub use startup::{
    candidate_methods, inspect, inspect_all, inspect_all_with, install, render_instructions,
    uninstall, uninstall_all, uninstall_all_with, uninstall_with, Installed, MethodInspection,
    MethodRemoval, StartupMethod, StartupTarget, UninstallAll, UninstallStep,
};
