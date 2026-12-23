use sabotenic_proto::Pubkey;
use sabotenic_ws::{Request, ResponseError, write_response, write_response_head};

use super::response::{CLOSE, NOSTR_JSON, VARY, answer_without_body, with_cors};
use crate::config::Config;
use crate::info::relay_information;
use crate::search_page::SearchPage;

const HTML: &str = "text/html";
const PLAIN_TEXT: (&str, &str) = ("Content-Type", "text/plain; charset=utf-8");
const INVITATION: &[u8] = b"This is a Nostr relay. Connect with a WebSocket client.\n";

#[derive(Debug)]
pub(super) struct RootPages {
    information: Vec<u8>,
    search_page: Option<SearchPage>,
}

impl RootPages {
    pub(super) fn new(
        config: &Config,
        relay_pubkey: Option<&Pubkey>,
        icon_path: Option<&str>,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self {
            information: relay_information(config, relay_pubkey)?,
            search_page: config.web.search_page.then(|| SearchPage::new(icon_path)),
        })
    }

    pub(super) fn answer(
        &self,
        request: &Request<'_>,
        out: &mut Vec<u8>,
    ) -> Result<(), ResponseError> {
        match request.method() {
            "GET" | "HEAD" => self.answer_by_accept(request, out),
            other => answer_without_body(other, out),
        }
    }

    fn answer_by_accept(
        &self,
        request: &Request<'_>,
        out: &mut Vec<u8>,
    ) -> Result<(), ResponseError> {
        if request.accepts(NOSTR_JSON) {
            return self.write_information(request, out);
        }
        match &self.search_page {
            Some(page) if request.accepts(HTML) => write_search_page(page, request, out),
            _ => write_invitation(request, out),
        }
    }

    fn write_information(
        &self,
        request: &Request<'_>,
        out: &mut Vec<u8>,
    ) -> Result<(), ResponseError> {
        let headers = with_cors(&[("Content-Type", NOSTR_JSON), VARY, CLOSE]);
        match request.method() {
            "HEAD" => write_response_head(out, 200, &headers, self.information.len()),
            _ => write_response(out, 200, &headers, &self.information),
        }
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
