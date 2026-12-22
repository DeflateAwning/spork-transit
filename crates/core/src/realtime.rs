//! The subset of GTFS-Realtime we use, plus a decoder that survives damage.
//!
//! Calgary's trip updates are frequently published half-written, so a file is
//! decoded entity by entity and everything before the damage is kept.

use prost::Message;
use prost::bytes::Buf;
use prost::encoding::{DecodeContext, WireType, decode_key, decode_varint, skip_field};

#[derive(Clone, PartialEq, Message)]
pub struct Header {
    #[prost(uint64, optional, tag = "3")]
    pub timestamp: Option<u64>,
}
#[derive(Clone, PartialEq, Message)]
pub struct Entity {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(bool, optional, tag = "2")]
    pub is_deleted: Option<bool>,
    #[prost(message, optional, tag = "3")]
    pub trip_update: Option<TripUpdate>,
    #[prost(message, optional, tag = "4")]
    pub vehicle: Option<VehiclePosition>,
    #[prost(message, optional, tag = "5")]
    pub alert: Option<Alert>,
}
#[derive(Clone, PartialEq, Message)]
pub struct TripDescriptor {
    #[prost(string, optional, tag = "1")]
    pub trip_id: Option<String>,
    #[prost(string, optional, tag = "3")]
    pub start_date: Option<String>,
    /// 3 = CANCELED
    #[prost(int32, optional, tag = "4")]
    pub schedule_relationship: Option<i32>,
    #[prost(string, optional, tag = "5")]
    pub route_id: Option<String>,
}
#[derive(Clone, PartialEq, Message)]
pub struct VehicleDescriptor {
    #[prost(string, optional, tag = "1")]
    pub id: Option<String>,
    #[prost(string, optional, tag = "2")]
    pub label: Option<String>,
}
#[derive(Clone, PartialEq, Message)]
pub struct Position {
    #[prost(float, tag = "1")]
    pub latitude: f32,
    #[prost(float, tag = "2")]
    pub longitude: f32,
}
#[derive(Clone, PartialEq, Message)]
pub struct VehiclePosition {
    #[prost(message, optional, tag = "1")]
    pub trip: Option<TripDescriptor>,
    #[prost(message, optional, tag = "2")]
    pub position: Option<Position>,
    #[prost(uint64, optional, tag = "5")]
    pub timestamp: Option<u64>,
    #[prost(message, optional, tag = "8")]
    pub vehicle: Option<VehicleDescriptor>,
}
#[derive(Clone, PartialEq, Message)]
pub struct StopTimeEvent {
    #[prost(int32, optional, tag = "1")]
    pub delay: Option<i32>,
    #[prost(int64, optional, tag = "2")]
    pub time: Option<i64>,
}
#[derive(Clone, PartialEq, Message)]
pub struct StopTimeUpdate {
    #[prost(uint32, optional, tag = "1")]
    pub stop_sequence: Option<u32>,
    #[prost(message, optional, tag = "2")]
    pub arrival: Option<StopTimeEvent>,
    #[prost(message, optional, tag = "3")]
    pub departure: Option<StopTimeEvent>,
    #[prost(string, optional, tag = "4")]
    pub stop_id: Option<String>,
    /// 1 = SKIPPED
    #[prost(int32, optional, tag = "5")]
    pub schedule_relationship: Option<i32>,
}
#[derive(Clone, PartialEq, Message)]
pub struct TripUpdate {
    #[prost(message, optional, tag = "1")]
    pub trip: Option<TripDescriptor>,
    #[prost(message, repeated, tag = "2")]
    pub stop_time_update: Vec<StopTimeUpdate>,
    #[prost(message, optional, tag = "3")]
    pub vehicle: Option<VehicleDescriptor>,
}
#[derive(Clone, PartialEq, Message)]
pub struct TimeRange {
    #[prost(uint64, optional, tag = "1")]
    pub start: Option<u64>,
    #[prost(uint64, optional, tag = "2")]
    pub end: Option<u64>,
}
#[derive(Clone, PartialEq, Message)]
pub struct EntitySelector {
    #[prost(string, optional, tag = "2")]
    pub route_id: Option<String>,
    #[prost(message, optional, tag = "4")]
    pub trip: Option<TripDescriptor>,
    #[prost(string, optional, tag = "5")]
    pub stop_id: Option<String>,
}
#[derive(Clone, PartialEq, Message)]
pub struct TranslatedString {
    #[prost(message, repeated, tag = "1")]
    pub translation: Vec<Translation>,
}
#[derive(Clone, PartialEq, Message)]
pub struct Translation {
    #[prost(string, tag = "1")]
    pub text: String,
    #[prost(string, optional, tag = "2")]
    pub language: Option<String>,
}
#[derive(Clone, PartialEq, Message)]
pub struct Alert {
    #[prost(message, repeated, tag = "1")]
    pub active_period: Vec<TimeRange>,
    #[prost(message, repeated, tag = "5")]
    pub informed_entity: Vec<EntitySelector>,
    #[prost(int32, optional, tag = "7")]
    pub effect: Option<i32>,
    #[prost(message, optional, tag = "8")]
    pub url: Option<TranslatedString>,
    #[prost(message, optional, tag = "10")]
    pub header_text: Option<TranslatedString>,
    #[prost(message, optional, tag = "11")]
    pub description_text: Option<TranslatedString>,
}

impl TranslatedString {
    /// English if present, else whatever there is.
    pub fn best(&self) -> &str {
        self.translation
            .iter()
            .find(|t| t.language.as_deref().is_some_and(|l| l.starts_with("en")))
            .or(self.translation.first())
            .map_or("", |t| t.text.trim())
    }
}

#[derive(Debug, Default)]
pub struct Feed {
    pub timestamp: Option<i64>,
    pub entities: Vec<Entity>,
    /// False if the file was cut short or damaged. Absence from an incomplete
    /// feed must not be read as removal.
    pub complete: bool,
}

pub fn decode_feed(mut buf: &[u8]) -> Feed {
    let mut feed = Feed::default();
    let mut seen_header = false;
    while buf.has_remaining() {
        let Ok((tag, wire)) = decode_key(&mut buf) else { return feed };
        if wire != WireType::LengthDelimited || !(tag == 1 || tag == 2) {
            if skip_field(wire, tag, &mut buf, DecodeContext::default()).is_err() {
                return feed;
            }
            continue;
        }
        let Ok(len) = decode_varint(&mut buf) else { return feed };
        let Some((body, rest)) = usize::try_from(len).ok().and_then(|n| buf.split_at_checked(n))
        else {
            return feed;
        };
        buf = rest;
        if tag == 1 {
            let Ok(header) = Header::decode(body) else { return feed };
            feed.timestamp = header.timestamp.and_then(|t| i64::try_from(t).ok());
            seen_header = true;
        } else {
            let Ok(entity) = Entity::decode(body) else { return feed };
            feed.entities.push(entity);
        }
    }
    feed.complete = seen_header;
    feed
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::encoding::encode_varint;

    fn sample() -> Vec<u8> {
        let mut out = Vec::new();
        let mut push = |tag: u8, body: Vec<u8>| {
            out.push(tag << 3 | 2);
            encode_varint(body.len() as u64, &mut out);
            out.extend(body);
        };
        push(1, Header { timestamp: Some(1000) }.encode_to_vec());
        for id in ["a", "b"] {
            push(2, Entity { id: id.into(), ..Default::default() }.encode_to_vec());
        }
        out
    }

    #[test]
    fn whole_feed() {
        let feed = decode_feed(&sample());
        assert!(feed.complete);
        assert_eq!((feed.timestamp, feed.entities.len()), (Some(1000), 2));
    }

    #[test]
    fn truncated_feed_keeps_intact_entities() {
        let bytes = sample();
        let feed = decode_feed(&bytes[..bytes.len() - 1]);
        assert!(!feed.complete);
        assert_eq!((feed.timestamp, feed.entities.len()), (Some(1000), 1));
        assert!(!decode_feed(&[]).complete);
    }
}
