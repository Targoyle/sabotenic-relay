use crate::syntax::{is_token, split_unquoted, trim};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeflateOffer {
    pub server_no_context_takeover: bool,
    pub client_no_context_takeover: bool,
    pub server_max_window_bits: Option<u8>,
    pub client_max_window_bits: ClientWindow,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClientWindow {
    #[default]
    NotOffered,
    Supported,
    Limited(u8),
}

pub(crate) fn is_well_formed(value: &[u8]) -> bool {
    extensions(value).all(|extension| {
        let mut parts = split_unquoted(extension, b';');
        parts.next().is_some_and(|name| is_token(trim(name)))
            && parts.all(|param| parse_param(param).is_some())
    })
}

pub(crate) fn offers(value: &[u8]) -> impl Iterator<Item = DeflateOffer> {
    extensions(value).filter_map(parse_offer)
}

fn extensions(value: &[u8]) -> impl Iterator<Item = &[u8]> {
    split_unquoted(value, b',')
        .map(trim)
        .filter(|extension| !extension.is_empty())
}

fn parse_param(param: &[u8]) -> Option<(&[u8], Option<&[u8]>)> {
    let mut halves = param.splitn(2, |&b| b == b'=');
    let name = trim(halves.next()?);
    let value = halves.next().map(|value| match trim(value) {
        [b'"', inner @ .., b'"'] => inner,
        value => value,
    });
    (is_token(name) && value.is_none_or(is_token)).then_some((name, value))
}

fn parse_offer(extension: &[u8]) -> Option<DeflateOffer> {
    let mut parts = split_unquoted(extension, b';');
    if trim(parts.next()?) != b"permessage-deflate" {
        return None;
    }
    let mut offer = DeflateOffer::default();
    for part in parts {
        match parse_param(part)? {
            (b"server_no_context_takeover", None) if !offer.server_no_context_takeover => {
                offer.server_no_context_takeover = true;
            }
            (b"client_no_context_takeover", None) if !offer.client_no_context_takeover => {
                offer.client_no_context_takeover = true;
            }
            (b"server_max_window_bits", Some(bits)) if offer.server_max_window_bits.is_none() => {
                offer.server_max_window_bits = Some(window_bits(bits)?);
            }
            (b"client_max_window_bits", bits)
                if offer.client_max_window_bits == ClientWindow::NotOffered =>
            {
                offer.client_max_window_bits = match bits {
                    None => ClientWindow::Supported,
                    Some(bits) => ClientWindow::Limited(window_bits(bits)?),
                };
            }
            _ => return None,
        }
    }
    Some(offer)
}

fn window_bits(value: &[u8]) -> Option<u8> {
    match value {
        [digit @ b'8'..=b'9'] => Some(digit - b'0'),
        [b'1', digit @ b'0'..=b'5'] => Some(10 + digit - b'0'),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(value: &str) -> Vec<DeflateOffer> {
        offers(value.as_bytes()).collect()
    }

    #[test]
    fn reads_offers_in_order() {
        assert_eq!(collect("permessage-deflate"), [DeflateOffer::default()]);
        assert_eq!(
            collect("permessage-deflate; client_max_window_bits; server_max_window_bits=10"),
            [DeflateOffer {
                server_max_window_bits: Some(10),
                client_max_window_bits: ClientWindow::Supported,
                ..DeflateOffer::default()
            }]
        );
        assert_eq!(
            collect(
                "foo, permessage-deflate ;server_no_context_takeover;client_no_context_takeover ; \
                 client_max_window_bits = \"15\", ,permessage-deflate"
            ),
            [
                DeflateOffer {
                    server_no_context_takeover: true,
                    client_no_context_takeover: true,
                    server_max_window_bits: None,
                    client_max_window_bits: ClientWindow::Limited(15),
                },
                DeflateOffer::default(),
            ]
        );
    }

    #[test]
    fn declines_unacceptable_offers() {
        for params in [
            "unknown",
            "server_max_window_bits",
            "server_max_window_bits=7",
            "server_max_window_bits=16",
            "server_max_window_bits=08",
            "client_max_window_bits=abc",
            "server_no_context_takeover=1",
            "server_no_context_takeover; server_no_context_takeover",
            "client_max_window_bits; client_max_window_bits=8",
        ] {
            let value = format!("permessage-deflate; {params}, permessage-deflate");
            assert!(is_well_formed(value.as_bytes()), "{value}");
            assert_eq!(collect(&value), [DeflateOffer::default()], "{value}");
        }
    }

    #[test]
    fn detects_malformed_lists() {
        for value in ["", "a", "a, b; c; d=e; f=\"g\"", " , a ,"] {
            assert!(is_well_formed(value.as_bytes()), "{value}");
        }
        for value in [
            "a b",
            ";",
            "a;",
            "a; =1",
            "a; b=",
            "a; b=\"",
            "a; b=\"\"",
            "a; b=\"x y\"",
            "a; b=c=d",
            "é",
        ] {
            assert!(!is_well_formed(value.as_bytes()), "{value}");
        }
    }
}
