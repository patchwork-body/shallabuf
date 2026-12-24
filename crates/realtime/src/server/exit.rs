use protocol::StatusCode;

use crate::server::{outbox::PushError, transport::SendError};

/// How a connection ends.
pub(super) enum Exit {
    /// The client closed it: nothing is sent back.
    ClientClosed,

    /// A graceful close that sends a close frame back to the client.
    Close {
        /// Tells the client what went wrong and whether to reconnect.
        code: StatusCode,
        /// Why, for the node's log: never sent to the client.
        cause: Option<anyhow::Error>,
    },

    /// An abrupt end, without a close frame:
    /// one couldn't get through (the client isn't reading, or the stream is broken),
    /// or the client couldn't act on it (a bug in the node).
    /// The client sees code 1006 and reconnects.
    Drop(anyhow::Error),
}

impl Exit {
    /// The node is shutting down: nobody's fault, the client reconnects to another node.
    pub(super) const fn restart() -> Self {
        Self::Close {
            code: StatusCode::Restart,
            cause: None,
        }
    }

    /// Ends with a close frame carrying `code`, for `cause`.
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
            // the peer isn't reading or the stream is broken: a close frame would stall or fail the same way;
            // a serialization failure is a bug in the node, nothing the client can act on
            SendError::Failed(_) | SendError::TimedOut => Self::Drop(e.into()),
        }
    }
}

impl From<PushError> for Exit {
    fn from(e: PushError) -> Self {
        // a full outbox means the peer isn't reading: a close frame would wait behind the same backlog;
        // the other failures are bugs in the node, or mean the connection is already gone
        Self::Drop(anyhow::Error::from(e).context("queueing a message"))
    }
}
