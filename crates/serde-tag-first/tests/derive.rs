#![allow(clippy::unwrap_used)]

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;
use serde_tag_first::DeserializeTagFirst;

#[derive(Debug, PartialEq, Serialize, DeserializeTagFirst)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Message {
    Ping,
    Join {
        channel: String,
    },
    #[serde(rename = "bye")]
    Leave {
        channel: String,
    },
    PresenceSet {
        channel: String,
        #[serde(default)]
        version: u64,
        #[serde(rename = "data", deserialize_with = "doubled")]
        value: u64,
    },
}

fn doubled<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    u64::deserialize(deserializer).map(|value| value * 2)
}

#[derive(Debug, Serialize, DeserializeTagFirst)]
#[serde(tag = "kind")]
enum Raw {
    Text { body: Box<RawValue> },
}

fn parse(text: &str) -> Result<Message, serde_json::Error> {
    serde_json::from_str(text)
}

#[test]
fn reads_each_variant_by_its_tag_value() {
    assert_eq!(parse(r#"{"type":"ping"}"#).unwrap(), Message::Ping);
    assert_eq!(
        parse(r#"{"type":"join","channel":"c"}"#).unwrap(),
        Message::Join {
            channel: "c".to_owned()
        }
    );
    assert_eq!(
        parse(r#"{"type":"bye","channel":"c"}"#).unwrap(),
        Message::Leave {
            channel: "c".to_owned()
        }
    );
}

#[test]
fn field_attributes_apply_as_on_struct() {
    assert_eq!(
        parse(r#"{"type":"presence_set","channel":"c","data":21}"#).unwrap(),
        Message::PresenceSet {
            channel: "c".to_owned(),
            version: 0,
            value: 42,
        }
    );
}

#[test]
fn object_without_tag_first_is_refused() {
    for text in [
        r#"{"channel":"c","type":"join"}"#,
        "{}",
        r#"{"kind":"join","channel":"c"}"#,
    ] {
        let err = parse(text).unwrap_err().to_string();

        assert!(err.contains("`type` isn't the first key"), "{text}: {err}");
    }
}

#[test]
fn input_other_than_defined_message_is_refused() {
    for text in [
        r#"{"type":"echo"}"#,
        r#"{"type":"leave","channel":"c"}"#,
        r#"{"type":"join"}"#,
        r#"{"type":"join","channel":1}"#,
        r#"{"type":"join","channel":"c"} {}"#,
        r#"["join","c"]"#,
        "null",
    ] {
        assert!(parse(text).is_err(), "{text}");
    }
}

#[test]
fn keys_after_fields_are_skipped() {
    assert_eq!(
        parse(r#"{"type":"ping","extra":{"a":[1]}}"#).unwrap(),
        Message::Ping
    );
}

#[test]
fn reads_owned_strings_as_well_as_borrowed() {
    let text = br#"{"type":"join","channel":"c"}"#;

    assert_eq!(
        serde_json::from_reader::<_, Message>(&text[..]).unwrap(),
        Message::Join {
            channel: "c".to_owned()
        }
    );
}

#[test]
fn raw_value_field_keeps_input_text() {
    let Raw::Text { body } =
        serde_json::from_str::<Raw>(r#"{"kind":"Text","body": {"b": 2, "a": 1} }"#).unwrap();

    assert_eq!(body.get(), r#"{"b": 2, "a": 1}"#);
}

#[test]
fn reads_what_serialize_writes() {
    for msg in [
        Message::Ping,
        Message::Join {
            channel: "c".to_owned(),
        },
        Message::Leave {
            channel: "c".to_owned(),
        },
    ] {
        let text = serde_json::to_string(&msg).unwrap();

        assert_eq!(parse(&text).unwrap(), msg, "{text}");
    }
}
