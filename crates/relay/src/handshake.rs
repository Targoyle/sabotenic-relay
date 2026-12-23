mod call;
mod icon;
mod response;
mod root;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use sabotenic_geoip::CountryCode;
use sabotenic_ws::{Request, ResponseError, parse_request};

pub use self::call::{CONTINUE, write_call_response};
use self::response::{CLOSE, write_refusal};
pub use self::response::{REFUSAL_FOR_SOURCE, REFUSAL_WHEN_FULL, status_of};
use self::root::RootPages;
use crate::client_address::{ClientAddressPolicy, Source};
use crate::clock::unix_now;
use crate::config::Config;
use crate::country_rules::CountryRules;
use crate::icon::{ICON_PATH, Icon};
use crate::management::{IncomingCall, Management};
use crate::metrics::{self, ConnectionRefusal};
use crate::moderation::Moderation;

#[derive(Debug)]
pub struct HandshakeRules {
    pub addresses: ClientAddressPolicy,
    pub countries: Option<CountryRules>,
    pub moderation: Arc<Moderation>,
    pub management: Option<Arc<Management>>,
    max_head_bytes: usize,
    root: RootPages,
    icon: Option<Icon>,
}

#[derive(Debug, Clone, Copy)]
enum Route<'r> {
    Root(&'r RootPages),
    Icon(&'r Icon),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer<'r> {
    Upgraded { head_len: usize },
    Finished,
    FinishedWithSharedBody(&'r [u8]),
    Called(IncomingCall),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestSummary<'b> {
    pub method: &'b str,
    pub path: &'b str,
    pub user_agent: Option<&'b [u8]>,
    pub origin: Option<&'b [u8]>,
}

impl<'b> From<&Request<'b>> for RequestSummary<'b> {
    fn from(request: &Request<'b>) -> Self {
        Self {
            method: request.method(),
            path: request.path(),
            user_agent: request.user_agent(),
            origin: request.origin(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Visit<'b> {
    pub source: Source,
    pub country: Option<CountryCode>,
    pub request: Option<RequestSummary<'b>>,
}

impl Visit<'_> {
    pub fn without_request(peer: Source) -> Self {
        Self {
            source: peer,
            country: None,
            request: None,
        }
    }
}

#[derive(Debug)]
pub struct Reply<'r, 'b> {
    pub answer: Answer<'r>,
    pub visit: Visit<'b>,
}

impl HandshakeRules {
    pub fn new(
        config: &Config,
        moderation: Arc<Moderation>,
        countries: Option<CountryRules>,
        icon: Option<Icon>,
    ) -> Self {
        Self {
            addresses: ClientAddressPolicy::new(
                &config.server.client_ip_header,
                &config.server.trusted_proxies,
            ),
            countries,
            management: Management::new(config, Arc::clone(&moderation)).map(Arc::new),
            moderation,
            max_head_bytes: config.limits.max_http_head_bytes,
            root: RootPages::new(config, icon.is_some().then_some(ICON_PATH)),
            icon,
        }
    }

    pub fn max_head_bytes(&self) -> usize {
        self.max_head_bytes
    }

    pub fn answer<'b>(
        &self,
        head: &'b [u8],
        peer: Source,
        admit: impl FnOnce(Source) -> bool,
        out: &mut Vec<u8>,
    ) -> Option<Reply<'_, 'b>> {
        let mut visit = Visit::without_request(peer);
        let request = match parse_request(head, self.max_head_bytes) {
            Ok(None) => return None,
            Ok(Some(request)) => request,
            Err(error) => {
                if write_refusal(out, error.status(), error.headers()).is_err() {
                    out.clear();
                }
                return Some(Reply {
                    answer: Answer::Finished,
                    visit,
                });
            }
        };
        visit.request = Some((&request).into());
        let written = self.answer_request(&request, &mut visit, admit, out);
        Some(Reply {
            answer: written.unwrap_or(Answer::Finished),
            visit,
        })
    }

    fn answer_request(
        &self,
        request: &Request<'_>,
        visit: &mut Visit<'_>,
        admit: impl FnOnce(Source) -> bool,
        out: &mut Vec<u8>,
    ) -> Result<Answer<'_>, ResponseError> {
        let peer = visit.source;
        let finished = |written: Result<(), ResponseError>| written.map(|()| Answer::Finished);
        let source = match self.addresses.resolve(peer, request) {
            Ok(source) => source,
            Err(error) => {
                tracing::debug!(%peer, %error, "refused a request whose source cannot be determined");
                metrics::count_refused_connection(ConnectionRefusal::SourceUnknown);
                return finished(write_refusal(out, 400, &[CLOSE]));
            }
        };
        visit.source = source;
        if self.moderation.blocks(source) {
            tracing::debug!(%source, "refused a request from a blocked address");
            metrics::count_refused_connection(ConnectionRefusal::SourceBlocked);
            return finished(write_refusal(out, 403, &[CLOSE]));
        }
        if let Some(countries) = &self.countries {
            let checked = countries.check(source, self.addresses.trusts(peer), request);
            visit.country = checked.country;
            if let Err(refusal) = checked.result {
                countries.report(refusal, source);
                metrics::count_refused_connection(ConnectionRefusal::Country);
                return finished(write_refusal(out, 403, &[CLOSE]));
            }
        }
        let Some(route) = self.route_to(request.path()) else {
            return finished(write_refusal(out, 404, &[CLOSE]));
        };
        if !admit(source) {
            tracing::debug!(%source, "refused a connection over the per-source limit");
            metrics::count_refused_connection(ConnectionRefusal::SourceFull);
            return finished(write_refusal(out, 429, &[CLOSE]));
        }
        let root = match route {
            Route::Root(root) => root,
            Route::Icon(icon) => return icon::answer(icon, request.method(), out),
        };
        match request.upgrade() {
            Ok(Some(upgrade)) => {
                upgrade.write_response(out, &[])?;
                Ok(Answer::Upgraded {
                    head_len: request.head_len(),
                })
            }
            Ok(None) => match &self.management {
                Some(management) if request.method() == "POST" => {
                    match management.accept(request, source, unix_now()) {
                        Ok(call) => Ok(Answer::Called(call)),
                        Err(refusal) => {
                            metrics::count_management_call(refusal.into());
                            finished(call::write_refusal(out, refusal))
                        }
                    }
                }
                _ => finished(root.answer(request, &self.moderation, out)),
            },
            Err(error) => finished(write_refusal(out, error.status(), error.headers())),
        }
    }

    fn route_to(&self, path: &str) -> Option<Route<'_>> {
        match path {
            "/" => Some(Route::Root(&self.root)),
            ICON_PATH => self.icon.as_ref().map(Route::Icon),
            _ => None,
        }
    }
}
