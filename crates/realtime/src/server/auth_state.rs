use crate::{auth::session::Session, server::connection::ConnId};

/// A connection's progress through authentication.
///
/// ```text
///                     auth, key unknown
///   WaitingRoom ─────────────────────────▶ PendingToken
///    │      │                               │      │
///    │      │ auth, verified                │      │ key arrives, verified
///    │      ▼                               │      ▼
///    │   Authenticated ◀────────────────────┼──────┘
///    │    │   │    ▲                        │
///    │    │   │    │ renewal verified,      │
///    │    │   │    │ or rejected (auth_error, the connection carries on)
///    │    │   ▼    │                        │
///    │    │  Authenticated, renewal pending │  auth while authenticated, key unknown
///    │    │   │                             │
///    ▼    ▼   ▼                             ▼
///   closed:
///   - WaitingRoom:   no auth in time (4000); token invalid (4002, 4003)
///   - PendingToken:  key not found in time (4002); token invalid once the key arrives
///   - Authenticated: token expired without a renewal (4001); its signing key was removed
/// ```
#[derive(Debug)]
pub(super) enum AuthState {
    /// Connected, and no `auth` message yet.
    WaitingRoom,

    /// Sent a token signed with a key the node doesn't hold yet.
    PendingToken(String),

    /// Verified: the connection may now send messages other than `auth`.
    Authenticated {
        session: Session,

        /// A renewal signed with a key the node doesn't hold yet.
        pending_token: Option<String>,

        /// Given once, when the connection authenticates; renewals keep it.
        conn_id: ConnId,
    },
}
