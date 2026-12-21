use protocol::StatusCode;

use crate::server::{outbox, transport::SendError};

/// How a connection ends.
pub(super) enum Exit {
    ClientClosed,

    /// We close it with `code`; `cause` is why, for the log.
    Close {
        code: StatusCode,
        cause: Option<anyhow::Error>,
    },

    /// Internal error.
    Drop(anyhow::Error),
}

impl Exit {
    /// We're shutting down: nobody's fault, the client reconnects elsewhere.
    pub(super) const fn restart() -> Self {
        Self::Close {
            code: StatusCode::Restart,
            cause: None,
        }
    }

    pub(super) fn close(code: StatusCode, cause: anyhow::Error) -> Self {
        Self::Close {
            code,
            cause: Some(cause),
        }
    }
}

impl From<SendError> for Exit {
    fn from(e: SendError) -> Self {
        match e {
            SendError::Shutdown => Self::restart(),
            // peer isn't reading or the stream is broken: a close frame would stall or fail the same way;
            // a serialization failure is our bug, nothing the client can act on
            SendError::Failed(_) | SendError::TimedOut => Self::Drop(e.into()),
        }
    }
}

impl From<outbox::SendError> for Exit {
    fn from(e: outbox::SendError) -> Self {
        Self::Drop(anyhow::Error::from(e).context("queueing a message"))
    }
}
