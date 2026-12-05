// SPDX-License-Identifier: Apache-2.0

//! Typed RCL client and transport layer.
//!
//! [`transport::Transport`] owns the socket and performs the TCP or UDP
//! handshake. [`op::RclClient`] builds typed [`crate::wire::Request`] values,
//! sends them through the transport, and decodes the responses into model
//! types. [`status::TargetState`] and [`status::status_error`] describe the
//! debugger state and map nonzero response statuses to typed errors.

use std::time::Duration;

use tokio::time::Instant;

pub mod op;
pub mod status;
pub mod transport;

pub use op::{MAX_PACKET_SIZE, RclClient, RemoteMessage, chunk_len, next_id};
pub use status::{TargetState, status_error};
pub use transport::Transport;

/// A century-scale span used when a caller asks for no deadline, or when the
/// requested span cannot be represented by [`Instant`].
const FAR_FUTURE: Duration = Duration::from_secs(100 * 365 * 24 * 60 * 60);

/// The deadline after `timeout`, or a far-future deadline for `None`.
///
/// `Instant::checked_add` is used throughout so that `Duration::MAX` (and any
/// other span beyond the platform clock's range) saturates instead of
/// panicking. The progressively shorter fallbacks only matter on platforms
/// whose clock cannot represent a century.
pub(crate) fn deadline_after(timeout: Option<Duration>) -> Instant {
    let now = Instant::now();
    let requested = timeout.unwrap_or(FAR_FUTURE);
    now.checked_add(requested)
        .or_else(|| now.checked_add(FAR_FUTURE))
        .or_else(|| now.checked_add(Duration::from_secs(365 * 24 * 60 * 60)))
        .or_else(|| now.checked_add(Duration::from_secs(24 * 60 * 60)))
        .unwrap_or(now)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::Instant;

    use super::{FAR_FUTURE, deadline_after};

    #[test]
    fn duration_max_timeout_saturates_instead_of_panicking() {
        // `Transport::open` computes its handshake deadline through this
        // helper, so a huge configured timeout must not overflow `Instant`.
        let deadline = deadline_after(Some(Duration::MAX));
        let after = Instant::now();

        assert!(
            deadline > after,
            "a Duration::MAX timeout must still yield a future deadline"
        );
        if let Some(upper) = after.checked_add(FAR_FUTURE) {
            assert!(
                deadline <= upper,
                "the saturated deadline must fall back to the far-future span"
            );
        }
    }
}
