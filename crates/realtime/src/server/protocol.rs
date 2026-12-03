use jose::verifying::VerifyError;
use serde::{Deserialize, Serialize};
use tokio_tungstenite::tungstenite::{
    Message, Utf8Bytes,
    protocol::{CloseFrame, frame::coding::CloseCode},
};

use crate::auth::session::RenewError;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum IncomingMessage {
    Auth {
        token: String,
    },
    Join {
        channel: String,
    },
    Leave {
        channel: String,
    },
    PresenceSet {
        _channel: String,
        _payload: Box<serde_json::value::RawValue>,
    },
    #[serde(skip_deserializing)]
    Unrecognized(Message),
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum OutgoingMessage {
    AuthSuccess,
    AuthPending,
    AuthError {
        code: u16,
    },
    Joined {
        channel: String,
        #[serde(rename = "as")]
        _as: String,
    },
    Left {
        channel: String
    },
    /// A request on `channel` was refused; the connection carries on.
    Error {
        channel: String,
        code: ErrorCode,
        message: String,
    },
    Echo {
        data: String,
    },
}

/// Why a request on a channel was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ErrorCode {
    /// The channel name in a `join` is empty.
    InvalidChannelName,
}

/// A code the server reports to the client:
/// in a close frame when the connection ends,
/// or in a message when it carries on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatusCode {
    /// A binary message: the protocol is JSON text.
    UnsupportedData,

    /// A message other than `auth` in the waiting room.
    PolicyViolation,

    /// A frame or message over its size limit.
    MessageTooBig,

    /// The node is shutting down: not an error, the client reconnects to another one.
    Restart,

    /// No `auth` message within the waiting room's time limit.
    AuthTimeout,

    /// `exp` has passed.
    TokenExpired,

    /// Signed with a key the node doesn't hold.
    UnknownKey,

    /// Anything else wrong with the token, or a renewal for another subject.
    InvalidToken,
}

impl StatusCode {
    pub(crate) const fn code(self) -> u16 {
        match self {
            Self::UnsupportedData => 1003,
            Self::PolicyViolation => 1008,
            Self::MessageTooBig => 1009,
            Self::Restart => 1012,
            Self::AuthTimeout => 4000,
            Self::TokenExpired => 4001,
            Self::UnknownKey => 4002,
            Self::InvalidToken => 4003,
        }
    }

    /// Never says which check failed: that's only for our logs.
    pub(crate) const fn reason(self) -> &'static str {
        match self {
            Self::UnsupportedData => "expected a text message",
            Self::PolicyViolation => "expected an auth message",
            Self::MessageTooBig => "message too big",
            Self::Restart => "server restarting",
            Self::AuthTimeout => "waiting room timeout",
            Self::TokenExpired => "token expired",
            Self::UnknownKey => "unknown key",
            Self::InvalidToken => "invalid token",
        }
    }

    /// Ends the connection with this error.
    pub(crate) fn close_frame(self) -> CloseFrame {
        CloseFrame {
            code: CloseCode::from(self.code()),
            reason: Utf8Bytes::from_static(self.reason()),
        }
    }
}

/// An error the client is told about, by its [`StatusCode`].
pub(crate) trait ToStatusCode {
    fn to_status_code(&self) -> StatusCode;
}

impl ToStatusCode for VerifyError {
    fn to_status_code(&self) -> StatusCode {
        match self {
            Self::Expired => StatusCode::TokenExpired,
            Self::UnknownKey => StatusCode::UnknownKey,
            Self::NoKid | Self::Invalid(_) => StatusCode::InvalidToken,
        }
    }
}

impl ToStatusCode for RenewError {
    fn to_status_code(&self) -> StatusCode {
        match self {
            Self::Verify(e) => e.to_status_code(),
            Self::SubjectChanged => StatusCode::InvalidToken,
        }
    }
}

#[cfg(test)]
mod tests {
    use jose::verifying::VerifyError;
    use jsonwebtoken::errors::ErrorKind;
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

    use super::{ErrorCode, OutgoingMessage, StatusCode, ToStatusCode};
    use crate::auth::session::RenewError;

    #[test]
    fn auth_error_has_the_wire_format_the_sdk_reads() {
        let json = serde_json::to_string(&OutgoingMessage::AuthError { code: 4003 }).unwrap();

        assert_eq!(json, r#"{"type":"auth_error","code":4003}"#);
    }

    #[test]
    fn error_has_the_wire_format_the_sdk_reads() {
        let json = serde_json::to_string(&OutgoingMessage::Error {
            channel: String::new(),
            code: ErrorCode::InvalidChannelName,
            message: "channel name is empty".to_owned(),
        })
        .unwrap();

        assert_eq!(
            json,
            r#"{"type":"error","channel":"","code":"invalid_channel_name","message":"channel name is empty"}"#
        );
    }

    #[test]
    fn joined_has_the_wire_format_the_sdk_reads() {
        let json = serde_json::to_string(&OutgoingMessage::Joined {
            channel: "canvas:42".to_owned(),
            _as: "T0nMGF0mGukMGIjoa3GBYQ".to_owned(),
        })
        .unwrap();

        assert_eq!(
            json,
            r#"{"type":"joined","channel":"canvas:42","as":"T0nMGF0mGukMGIjoa3GBYQ"}"#
        );
    }

    #[test]
    fn close_frame_carries_the_code_and_reason() {
        let policy = StatusCode::PolicyViolation.close_frame();
        let unknown_key = StatusCode::UnknownKey.close_frame();

        assert_eq!(policy.code, CloseCode::Policy);
        assert_eq!(
            StatusCode::UnsupportedData.close_frame().code,
            CloseCode::Unsupported
        );
        assert_eq!(
            StatusCode::MessageTooBig.close_frame().code,
            CloseCode::Size
        );
        assert_eq!(StatusCode::Restart.close_frame().code, CloseCode::Restart);
        assert_eq!(unknown_key.code, CloseCode::from(4002));
        assert_eq!(unknown_key.reason.as_str(), "unknown key");
    }

    #[test]
    fn verify_errors_map_to_their_codes() {
        for (e, error) in [
            (VerifyError::Expired, StatusCode::TokenExpired),
            (VerifyError::UnknownKey, StatusCode::UnknownKey),
            (VerifyError::NoKid, StatusCode::InvalidToken),
            (
                VerifyError::Invalid(ErrorKind::InvalidSignature.into()),
                StatusCode::InvalidToken,
            ),
        ] {
            assert_eq!(e.to_status_code(), error, "{e}");
        }
    }

    #[test]
    fn renew_errors_map_to_their_codes() {
        assert_eq!(
            RenewError::Verify(VerifyError::Expired).to_status_code(),
            StatusCode::TokenExpired
        );
        assert_eq!(
            RenewError::SubjectChanged.to_status_code(),
            StatusCode::InvalidToken
        );
    }
}
