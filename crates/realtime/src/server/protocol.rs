use jose::verifying::VerifyError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio_tungstenite::tungstenite::{
    Utf8Bytes,
    protocol::{CloseFrame, frame::coding::CloseCode},
};

use crate::auth::session::RenewError;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IncomingMessage {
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
        channel: String,
        payload: Map<String, Value>,
    },
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OutgoingMessage {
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
        channel: String,
    },
    PresenceArrived {
        channel: String,
        from: PresenceOwner,
        payload: Value,
    },
    PresenceDeparted {
        channel: String,
        from: PresenceOwner,
    },
    /// A request on `channel` was refused; the connection carries on.
    Error {
        channel: String,
        code: ErrorCode,
        message: String,
    },
}

/// The connection a presence belongs to, and its user.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresenceOwner {
    pub user_id: String,
    pub conn_id: String,
}

/// Why a request on a channel was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The channel name in a `join` is empty.
    InvalidChannelName,

    /// A client's message size hit our config's ceiling.
    LimitExceeded,

    /// An attempt to perform an action in the channel current connection doesn't belong to.
    NotAMember,
}

/// A code the server reports to the client:
/// in a close frame when the connection ends,
/// or in a message when it carries on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatusCode {
    /// A binary message, or text that violates the protocol.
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
            Self::UnsupportedData => "unsupported message",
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

    use serde_json::{Value, json};

    use super::{
        ErrorCode, IncomingMessage, OutgoingMessage, PresenceOwner, StatusCode, ToStatusCode,
    };
    use crate::auth::session::RenewError;

    #[test]
    fn auth_error_serialization() {
        let json = serde_json::to_string(&OutgoingMessage::AuthError { code: 4003 }).unwrap();

        assert_eq!(json, r#"{"type":"auth_error","code":4003}"#);
    }

    #[test]
    fn error_serialization() {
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
    fn joined_serialization() {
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
    fn presence_arrived_serialization() {
        let json = serde_json::to_string(&OutgoingMessage::PresenceArrived {
            channel: "T0nMGF0mGukMGIjoa3GBYQ".to_owned(),
            from: PresenceOwner {
                user_id: "user".to_owned(),
                conn_id: "AAAAAAAAAAAAAAAAAAAAAA".to_owned(),
            },
            payload: json!({"a": 1}),
        })
        .unwrap();

        assert_eq!(
            json,
            r#"{"type":"presence_arrived","channel":"T0nMGF0mGukMGIjoa3GBYQ","from":{"userId":"user","connId":"AAAAAAAAAAAAAAAAAAAAAA"},"payload":{"a":1}}"#
        );
    }

    #[test]
    fn presence_departed_serialization() {
        let json = serde_json::to_string(&OutgoingMessage::PresenceDeparted {
            channel: "T0nMGF0mGukMGIjoa3GBYQ".to_owned(),
            from: PresenceOwner {
                user_id: "user".to_owned(),
                conn_id: "AAAAAAAAAAAAAAAAAAAAAA".to_owned(),
            },
        })
        .unwrap();

        assert_eq!(
            json,
            r#"{"type":"presence_departed","channel":"T0nMGF0mGukMGIjoa3GBYQ","from":{"userId":"user","connId":"AAAAAAAAAAAAAAAAAAAAAA"}}"#
        );
    }

    #[test]
    fn presence_set_carries_its_payload() {
        let msg = serde_json::from_str::<IncomingMessage>(
            r#"{"type":"presence_set","channel":"T0nMGF0mGukMGIjoa3GBYQ","payload":{"b":2,"a":1}}"#,
        );

        let Ok(IncomingMessage::PresenceSet { channel, payload }) = msg else {
            panic!("expected presence_set");
        };

        assert_eq!(channel, "T0nMGF0mGukMGIjoa3GBYQ");
        assert_eq!(Value::Object(payload), json!({"a": 1, "b": 2}));
    }

    #[test]
    fn text_other_than_a_defined_message_is_not_one() {
        for text in [
            r#"{"type":"echo","data":"hello"}"#,
            r#"{"type":"join"}"#,
            r#"{"type":"presence_set","channel":"T0nMGF0mGukMGIjoa3GBYQ","payload":42}"#,
            r#"{"channel":"canvas:42"}"#,
            "hello",
        ] {
            assert!(
                serde_json::from_str::<IncomingMessage>(text).is_err(),
                "{text}"
            );
        }
    }

    #[test]
    fn error_codes_serialization() {
        for (code, name) in [
            (ErrorCode::InvalidChannelName, "invalid_channel_name"),
            (ErrorCode::LimitExceeded, "limit_exceeded"),
            (ErrorCode::NotAMember, "not_a_member"),
        ] {
            assert_eq!(serde_json::to_string(&code).unwrap(), format!("\"{name}\""));
        }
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
