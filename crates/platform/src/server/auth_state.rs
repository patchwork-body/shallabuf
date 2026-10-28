use crate::auth::session::Session;

pub(super) enum AuthState {
    WaitingRoom,
    PendingToken(String),
    Authenticated((Session, Option<String>)),
}
