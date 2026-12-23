use sabotenic_ws::{Request, ResponseError, write_response, write_response_head};

use super::response::{
    CLOSE, NOSTR_JSON, READ_ONLY, VARY, WITH_POST, answer_without_body, with_cors,
};
use crate::config::Config;
use crate::moderation::Moderation;
use crate::search_page::SearchPage;

const HTML: &str = "text/html";
const PLAIN_TEXT: (&str, &str) = ("Content-Type", "text/plain; charset=utf-8");
const INVITATION: &[u8] = b"This is a Nostr relay. Connect with a WebSocket client.\n";

#[derive(Debug)]
pub(super) struct RootPages {
    allowed_methods: &'static str,
    search_page: Option<SearchPage>,
}

impl RootPages {
    pub(super) fn new(config: &Config, icon_path: Option<&str>) -> Self {
        Self {
            allowed_methods: if config.nips.nip86 {
                WITH_POST
            } else {
                READ_ONLY
            },
            search_page: config.web.search_page.then(|| SearchPage::new(icon_path)),
        }
    }

    pub(super) fn answer(
        &self,
        request: &Request<'_>,
        moderation: &Moderation,
        out: &mut Vec<u8>,
    ) -> Result<(), ResponseError> {
        match request.method() {
            "GET" | "HEAD" => self.answer_by_accept(request, moderation, out),
            other => answer_without_body(other, self.allowed_methods, out),
        }
    }

    fn answer_by_accept(
        &self,
        request: &Request<'_>,
        moderation: &Moderation,
        out: &mut Vec<u8>,
    ) -> Result<(), ResponseError> {
        if request.accepts(NOSTR_JSON) {
            return write_information(&moderation.information(), request, out);
        }
        match &self.search_page {
            Some(page) if request.accepts(HTML) => write_search_page(page, request, out),
            _ => write_invitation(request, out),
        }
    }
}

fn write_information(
    information: &[u8],
    request: &Request<'_>,
    out: &mut Vec<u8>,
) -> Result<(), ResponseError> {
    let headers = with_cors(&[("Content-Type", NOSTR_JSON), VARY, CLOSE]);
    match request.method() {
        "HEAD" => write_response_head(out, 200, &headers, information.len()),
        _ => write_response(out, 200, &headers, information),
    }
}

fn write_search_page(
    page: &SearchPage,
    request: &Request<'_>,
    out: &mut Vec<u8>,
) -> Result<(), ResponseError> {
    let policy = page.content_security_policy(request.host());
    let mut headers = with_cors(&SearchPage::HEADERS);
    headers.extend([("Content-Security-Policy", policy.as_str()), VARY, CLOSE]);
    write_response_head(out, 200, &headers, page.body().len())?;
    if request.method() == "GET" {
        out.extend_from_slice(page.body());
    }
    Ok(())
}

fn write_invitation(request: &Request<'_>, out: &mut Vec<u8>) -> Result<(), ResponseError> {
    let headers = with_cors(&[
        PLAIN_TEXT,
        ("Upgrade", "websocket"),
        ("Connection", "Upgrade, close"),
        VARY,
    ]);
    write_response_head(out, 426, &headers, INVITATION.len())?;
    if request.method() == "GET" {
        out.extend_from_slice(INVITATION);
    }
    Ok(())
}
