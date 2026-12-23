use crate::event::Id;
use crate::hyperloglog::HyperLogLog;
use crate::json::{Controls, write_hex, write_string, write_uint};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EoseHint {
    Auth,
    Finish,
    More,
}

impl EoseHint {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auth => "auth",
            Self::Finish => "finish",
            Self::More => "more",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayMessage<'a> {
    Event {
        subscription_id: &'a str,
        event_json: &'a [u8],
    },
    Ok {
        event_id: &'a Id,
        accepted: bool,
        message: &'a str,
        params: Option<&'a str>,
    },
    Eose {
        subscription_id: &'a str,
        hints: &'a [EoseHint],
    },
    Closed {
        subscription_id: &'a str,
        message: &'a str,
        params: Option<&'a str>,
    },
    Notice {
        message: &'a str,
    },
    Count {
        subscription_id: &'a str,
        count: u64,
        approximate: bool,
        hll: Option<&'a HyperLogLog>,
    },
    Auth {
        challenge: &'a str,
    },
    NegMsg {
        subscription_id: &'a str,
        message: &'a [u8],
    },
    NegErr {
        subscription_id: &'a str,
        message: &'a str,
        max_records: Option<u64>,
    },
}

impl RelayMessage<'_> {
    pub fn write_to(&self, out: &mut Vec<u8>) {
        match *self {
            Self::Event {
                subscription_id,
                event_json,
            } => {
                out.reserve(event_json.len() + subscription_id.len() + 16);
                Self::write_event_prefix(subscription_id, out);
                out.extend_from_slice(event_json);
                out.extend_from_slice(Self::EVENT_SUFFIX);
            }
            Self::Ok {
                event_id,
                accepted,
                message,
                params,
            } => {
                out.extend_from_slice(b"[\"OK\",");
                write_hex(event_id, out);
                out.extend_from_slice(if accepted { b",true," } else { b",false," });
                write_text(message, out);
                write_params(params, out);
                out.push(b']');
            }
            Self::Eose {
                subscription_id,
                hints,
            } => {
                out.extend_from_slice(b"[\"EOSE\",");
                write_text(subscription_id, out);
                write_hints(hints, out);
                out.push(b']');
            }
            Self::Closed {
                subscription_id,
                message,
                params,
            } => {
                out.extend_from_slice(b"[\"CLOSED\",");
                write_text(subscription_id, out);
                out.push(b',');
                write_text(message, out);
                write_params(params, out);
                out.push(b']');
            }
            Self::Notice { message } => {
                out.extend_from_slice(b"[\"NOTICE\",");
                write_text(message, out);
                out.push(b']');
            }
            Self::Count {
                subscription_id,
                count,
                approximate,
                hll,
            } => {
                out.extend_from_slice(b"[\"COUNT\",");
                write_text(subscription_id, out);
                out.extend_from_slice(b",{\"count\":");
                write_uint(count, out);
                if approximate {
                    out.extend_from_slice(b",\"approximate\":true");
                }
                if let Some(hll) = hll {
                    out.extend_from_slice(b",\"hll\":");
                    write_hex(hll.registers(), out);
                }
                out.extend_from_slice(b"}]");
            }
            Self::Auth { challenge } => {
                out.extend_from_slice(b"[\"AUTH\",");
                write_text(challenge, out);
                out.push(b']');
            }
            Self::NegMsg {
                subscription_id,
                message,
            } => {
                out.reserve(message.len() * 2 + subscription_id.len() + 18);
                out.extend_from_slice(b"[\"NEG-MSG\",");
                write_text(subscription_id, out);
                out.push(b',');
                write_hex(message, out);
                out.push(b']');
            }
            Self::NegErr {
                subscription_id,
                message,
                max_records,
            } => {
                out.extend_from_slice(b"[\"NEG-ERR\",");
                write_text(subscription_id, out);
                out.push(b',');
                write_text(message, out);
                if let Some(max_records) = max_records {
                    out.push(b',');
                    write_uint(max_records, out);
                }
                out.push(b']');
            }
        }
    }

    pub fn write_event_prefix(subscription_id: &str, out: &mut Vec<u8>) {
        out.extend_from_slice(b"[\"EVENT\",");
        write_text(subscription_id, out);
        out.push(b',');
    }

    pub const EVENT_SUFFIX: &'static [u8] = b"]";
}

fn write_params(params: Option<&str>, out: &mut Vec<u8>) {
    if let Some(params) = params {
        out.push(b',');
        write_text(params, out);
    }
}

fn write_hints(hints: &[EoseHint], out: &mut Vec<u8>) {
    for (index, hint) in hints.iter().enumerate() {
        out.extend_from_slice(if index == 0 { b",[" } else { b"," });
        write_text(hint.as_str(), out);
    }
    if !hints.is_empty() {
        out.push(b']');
    }
}

fn write_text(text: &str, out: &mut Vec<u8>) {
    let _ = write_string(text, Controls::Escaped, out);
}
