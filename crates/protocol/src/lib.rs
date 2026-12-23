//! The messages a client and a server node exchange over a WebSocket.

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{Error as _, Unexpected},
};
use serde_json::value::RawValue;
use serde_tag_first::DeserializeTagFirst;
use ts_rs::TS;

/// The longest channel name a `join` may carry, in bytes of UTF-8.
/// A longer one is refused with [`JoinRefusal::ChannelNameTooLong`].
pub const MAX_CHANNEL_NAME_BYTES: usize = 256;

/// Extra fields that server adds to the outgoing message, needed to extend the max message size cap.
pub const MAX_ENVELOPE_BYTES: usize = 1024;

/// A client's message to the node.
#[derive(Debug, Serialize, DeserializeTagFirst, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export_to = "client-message.ts")]
pub enum ClientMessage {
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
        #[serde(deserialize_with = "raw_object")]
        #[ts(type = "Record<string, unknown>")]
        payload: Box<RawValue>,
        epoch: u32,
    },
    PresencePatch {
        channel: String,
        #[serde(deserialize_with = "raw_object")]
        #[ts(type = "Record<string, unknown>")]
        payload: Box<RawValue>,
        epoch: u32,
    },
}

/// `RawValue` holds only valid JSON, and valid JSON that starts with `{` is an object.
fn raw_object<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Box<RawValue>, D::Error> {
    let raw = Box::<RawValue>::deserialize(deserializer)?;

    if raw.get().starts_with('{') {
        Ok(raw)
    } else {
        Err(D::Error::invalid_type(
            Unexpected::Other(raw.get()),
            &"a JSON object",
        ))
    }
}

/// The node's message to a client.
#[derive(Debug, Serialize, DeserializeTagFirst, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export_to = "server-message.ts")]
pub enum ServerMessage {
    AuthSuccess,
    AuthPending,
    AuthError {
        code: u16,
    },
    Joined {
        /// The name the client asked to join.
        channel: String,
        /// The channel's id: it names the channel in every message other than `join`.
        #[serde(rename = "as")]
        id: String,
    },
    Left {
        channel: String,
    },
    PresenceArrived {
        channel: String,
        from: PresenceOwner,
        #[ts(type = "Record<string, unknown>")]
        payload: Box<RawValue>,
    },
    PresencePatched {
        channel: String,
        from: PresenceOwner,
        /// The patch, as the client wrote it.
        #[ts(type = "Record<string, unknown>")]
        payload: Box<RawValue>,
    },
    PresenceDeparted {
        channel: String,
        from: PresenceOwner,
    },
    JoinRefused {
        /// The name the client asked to join.
        channel: String,
        code: JoinRefusal,
        message: String,
    },
    PresenceRefused {
        channel: String,
        code: PresenceRefusal,
        message: String,
        epoch: u32,
        /// The value the node holds, `null` when there's no presence.
        #[ts(type = "Record<string, unknown> | null")]
        presence: Box<RawValue>,
    },
    NotAMember {
        channel: String,
    },
}

/// The connection a presence belongs to, and its user.
#[derive(Debug, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "presence-owner.ts")]
pub struct PresenceOwner {
    pub user_id: String,
    pub conn_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "join-refusal.ts")]
pub enum JoinRefusal {
    InvalidChannelName,
    ChannelNameTooLong,

    /// The channel has as many listeners as it holds.
    LimitExceeded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "presence-refusal.ts")]
pub enum PresenceRefusal {
    LimitExceeded,
}

/// A code the node reports to the client:
/// in a close frame when the connection ends,
/// or in a message when it carries on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, TS)]
#[ts(repr(enum), export_to = "status-code.ts")]
#[repr(u16)]
pub enum StatusCode {
    /// A message that violates the protocol.
    UnsupportedData = 1003,

    /// A message that breaks one of the protocol rules, when no other code names the rule.
    PolicyViolation = 1008,

    /// A frame or message over its size limit.
    MessageTooBig = 1009,

    /// The node is shutting down: not an error, the client reconnects to another one.
    Restart = 1012,

    /// No `auth` message within the waiting room's time limit.
    AuthTimeout = 4000,

    /// `exp` has passed.
    TokenExpired = 4001,

    /// Signed with a key the node doesn't hold.
    UnknownKey = 4002,

    /// Anything else wrong with the token, or a renewal for another subject.
    InvalidToken = 4003,
}

impl StatusCode {
    pub const fn code(self) -> u16 {
        self as u16
    }

    /// Never says which check failed: that's only for the node's logs.
    pub const fn reason(self) -> &'static str {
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
}

#[cfg(test)]
mod tests {
    use serde_json::value::RawValue;

    use super::{
        ClientMessage, JoinRefusal, PresenceOwner, PresenceRefusal, ServerMessage, StatusCode,
    };

    fn owner() -> PresenceOwner {
        PresenceOwner {
            user_id: "user".to_owned(),
            conn_id: "AAAAAAAAAAAAAAAAAAAAAA".to_owned(),
        }
    }

    #[test]
    fn auth_error_serialization() {
        let json = serde_json::to_string(&ServerMessage::AuthError { code: 4003 }).unwrap();

        assert_eq!(json, r#"{"type":"auth_error","code":4003}"#);
    }

    #[test]
    fn join_refused_serialization() {
        let json = serde_json::to_string(&ServerMessage::JoinRefused {
            channel: String::new(),
            code: JoinRefusal::InvalidChannelName,
            message: "channel name is empty".to_owned(),
        })
        .unwrap();

        assert_eq!(
            json,
            r#"{"type":"join_refused","channel":"","code":"invalid_channel_name","message":"channel name is empty"}"#
        );
    }

    #[test]
    fn presence_refused_serialization() {
        let json = serde_json::to_string(&ServerMessage::PresenceRefused {
            channel: "T0nMGF0mGukMGIjoa3GBYQ".to_owned(),
            code: PresenceRefusal::LimitExceeded,
            message: "presence is 2048 bytes, over the limit of 1024".to_owned(),
            epoch: 1,
            presence: RawValue::from_string(r#"{"a":1}"#.to_owned()).unwrap(),
        })
        .unwrap();

        assert_eq!(
            json,
            r#"{"type":"presence_refused","channel":"T0nMGF0mGukMGIjoa3GBYQ","code":"limit_exceeded","message":"presence is 2048 bytes, over the limit of 1024","epoch":1,"presence":{"a":1}}"#
        );
    }

    #[test]
    fn presence_refused_without_presence_carries_null() {
        let json = serde_json::to_string(&ServerMessage::PresenceRefused {
            channel: "T0nMGF0mGukMGIjoa3GBYQ".to_owned(),
            code: PresenceRefusal::LimitExceeded,
            message: "presence is 2048 bytes, over the limit of 1024".to_owned(),
            epoch: 1,
            presence: RawValue::NULL.to_owned(),
        })
        .unwrap();

        assert!(json.ends_with(r#","epoch":1,"presence":null}"#), "{json}");
    }

    #[test]
    fn presence_refused_requires_presence_field() {
        let json = r#"{"type":"presence_refused","channel":"T0nMGF0mGukMGIjoa3GBYQ","code":"limit_exceeded","message":"over the limit","epoch":1}"#;

        assert!(serde_json::from_str::<ServerMessage>(json).is_err());
    }

    #[test]
    fn not_a_member_serialization() {
        let json = serde_json::to_string(&ServerMessage::NotAMember {
            channel: "T0nMGF0mGukMGIjoa3GBYQ".to_owned(),
        })
        .unwrap();

        assert_eq!(
            json,
            r#"{"type":"not_a_member","channel":"T0nMGF0mGukMGIjoa3GBYQ"}"#
        );
    }

    #[test]
    fn joined_serialization() {
        let json = serde_json::to_string(&ServerMessage::Joined {
            channel: "canvas:42".to_owned(),
            id: "T0nMGF0mGukMGIjoa3GBYQ".to_owned(),
        })
        .unwrap();

        assert_eq!(
            json,
            r#"{"type":"joined","channel":"canvas:42","as":"T0nMGF0mGukMGIjoa3GBYQ"}"#
        );
    }

    #[test]
    fn presence_arrived_serialization() {
        let json = serde_json::to_string(&ServerMessage::PresenceArrived {
            channel: "T0nMGF0mGukMGIjoa3GBYQ".to_owned(),
            from: owner(),
            payload: RawValue::from_string(r#"{"a":1}"#.to_owned()).unwrap(),
        })
        .unwrap();

        assert_eq!(
            json,
            r#"{"type":"presence_arrived","channel":"T0nMGF0mGukMGIjoa3GBYQ","from":{"userId":"user","connId":"AAAAAAAAAAAAAAAAAAAAAA"},"payload":{"a":1}}"#
        );
    }

    #[test]
    fn presence_departed_serialization() {
        let json = serde_json::to_string(&ServerMessage::PresenceDeparted {
            channel: "T0nMGF0mGukMGIjoa3GBYQ".to_owned(),
            from: owner(),
        })
        .unwrap();

        assert_eq!(
            json,
            r#"{"type":"presence_departed","channel":"T0nMGF0mGukMGIjoa3GBYQ","from":{"userId":"user","connId":"AAAAAAAAAAAAAAAAAAAAAA"}}"#
        );
    }

    #[test]
    fn presence_set_carries_its_payload() {
        let msg = serde_json::from_str::<ClientMessage>(
            r#"{"type":"presence_set","channel":"T0nMGF0mGukMGIjoa3GBYQ","payload":{"b":2,"a":1},"epoch":3}"#,
        );

        let Ok(ClientMessage::PresenceSet {
            channel,
            payload,
            epoch,
        }) = msg
        else {
            panic!("expected presence_set");
        };

        assert_eq!(channel, "T0nMGF0mGukMGIjoa3GBYQ");
        assert_eq!(payload.get(), r#"{"b":2,"a":1}"#);
        assert_eq!(epoch, 3);
    }

    #[test]
    fn text_other_than_defined_message_is_not_one() {
        for text in [
            r#"{"type":"echo","data":"hello"}"#,
            r#"{"type":"join"}"#,
            r#"{"type":"presence_set","channel":"T0nMGF0mGukMGIjoa3GBYQ","payload":42,"epoch":0}"#,
            r#"{"type":"presence_set","channel":"T0nMGF0mGukMGIjoa3GBYQ","payload":[{}],"epoch":0}"#,
            r#"{"type":"presence_set","channel":"T0nMGF0mGukMGIjoa3GBYQ","payload":"{}","epoch":0}"#,
            r#"{"type":"presence_set","channel":"T0nMGF0mGukMGIjoa3GBYQ","payload":{"a":},"epoch":0}"#,
            r#"{"type":"presence_patch","channel":"T0nMGF0mGukMGIjoa3GBYQ","payload":42,"epoch":0}"#,
            // every write carries its epoch
            r#"{"type":"presence_set","channel":"T0nMGF0mGukMGIjoa3GBYQ","payload":{}}"#,
            r#"{"type":"presence_patch","channel":"T0nMGF0mGukMGIjoa3GBYQ","payload":{}}"#,
            r#"{"type":"presence_set","channel":"T0nMGF0mGukMGIjoa3GBYQ","payload":{},"epoch":-1}"#,
            r#"{"channel":"canvas:42"}"#,
            r#"{"channel":"T0nMGF0mGukMGIjoa3GBYQ","type":"join"}"#,
            r#"{"type":"join","channel":"T0nMGF0mGukMGIjoa3GBYQ"} {}"#,
            "[]",
            "hello",
        ] {
            assert!(
                serde_json::from_str::<ClientMessage>(text).is_err(),
                "{text}"
            );
        }
    }

    #[test]
    fn every_client_message_parses_back_from_its_serialization() {
        let payload = || RawValue::from_string(r#"{"a":1}"#.to_owned()).unwrap();
        let channel = || "T0nMGF0mGukMGIjoa3GBYQ".to_owned();

        for msg in [
            ClientMessage::Auth {
                token: "token".to_owned(),
            },
            ClientMessage::Join { channel: channel() },
            ClientMessage::Leave { channel: channel() },
            ClientMessage::PresenceSet {
                channel: channel(),
                payload: payload(),
                epoch: 0,
            },
            ClientMessage::PresencePatch {
                channel: channel(),
                payload: payload(),
                epoch: 7,
            },
        ] {
            let text = serde_json::to_string(&msg).unwrap();
            let parsed = serde_json::from_str::<ClientMessage>(&text).unwrap();

            assert_eq!(serde_json::to_string(&parsed).unwrap(), text);
        }
    }

    #[test]
    fn every_server_message_parses_back_from_its_serialization() {
        let payload = || RawValue::from_string(r#"{"a":1}"#.to_owned()).unwrap();
        let channel = || "T0nMGF0mGukMGIjoa3GBYQ".to_owned();

        for msg in [
            ServerMessage::AuthSuccess,
            ServerMessage::AuthPending,
            ServerMessage::AuthError { code: 4003 },
            ServerMessage::Joined {
                channel: "canvas:42".to_owned(),
                id: channel(),
            },
            ServerMessage::Left { channel: channel() },
            ServerMessage::PresenceArrived {
                channel: channel(),
                from: owner(),
                payload: payload(),
            },
            ServerMessage::PresencePatched {
                channel: channel(),
                from: owner(),
                payload: payload(),
            },
            ServerMessage::PresenceDeparted {
                channel: channel(),
                from: owner(),
            },
            ServerMessage::JoinRefused {
                channel: "canvas:42".to_owned(),
                code: JoinRefusal::ChannelNameTooLong,
                message: "too long".to_owned(),
            },
            ServerMessage::PresenceRefused {
                channel: channel(),
                code: PresenceRefusal::LimitExceeded,
                message: "over the limit".to_owned(),
                epoch: 2,
                presence: payload(),
            },
            ServerMessage::PresenceRefused {
                channel: channel(),
                code: PresenceRefusal::LimitExceeded,
                message: "over the limit".to_owned(),
                epoch: 1,
                presence: RawValue::NULL.to_owned(),
            },
            ServerMessage::NotAMember { channel: channel() },
        ] {
            let text = serde_json::to_string(&msg).unwrap();
            let parsed = serde_json::from_str::<ServerMessage>(&text).unwrap();

            assert_eq!(serde_json::to_string(&parsed).unwrap(), text);
        }
    }

    #[test]
    fn join_refusals_serialization() {
        for (code, name) in [
            (JoinRefusal::InvalidChannelName, "invalid_channel_name"),
            (JoinRefusal::ChannelNameTooLong, "channel_name_too_long"),
            (JoinRefusal::LimitExceeded, "limit_exceeded"),
        ] {
            assert_eq!(serde_json::to_string(&code).unwrap(), format!("\"{name}\""));
        }
    }

    #[test]
    fn presence_refusals_serialization() {
        assert_eq!(
            serde_json::to_string(&PresenceRefusal::LimitExceeded).unwrap(),
            r#""limit_exceeded""#
        );
    }

    #[test]
    fn status_codes_carry_their_numbers_and_reasons() {
        for (status, code, reason) in [
            (StatusCode::UnsupportedData, 1003, "unsupported message"),
            (
                StatusCode::PolicyViolation,
                1008,
                "expected an auth message",
            ),
            (StatusCode::MessageTooBig, 1009, "message too big"),
            (StatusCode::Restart, 1012, "server restarting"),
            (StatusCode::AuthTimeout, 4000, "waiting room timeout"),
            (StatusCode::TokenExpired, 4001, "token expired"),
            (StatusCode::UnknownKey, 4002, "unknown key"),
            (StatusCode::InvalidToken, 4003, "invalid token"),
        ] {
            assert_eq!(status.code(), code, "{status:?}");
            assert_eq!(status.reason(), reason, "{status:?}");
        }
    }
}
