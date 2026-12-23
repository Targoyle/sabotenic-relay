use sabotenic_ws::{ResponseError, write_response_head};

use super::Answer;
use super::response::{CLOSE, READ_ONLY, answer_without_body, with_cors};
use crate::icon::Icon;

pub(super) fn answer<'i>(
    icon: &'i Icon,
    method: &str,
    out: &mut Vec<u8>,
) -> Result<Answer<'i>, ResponseError> {
    if !matches!(method, "GET" | "HEAD") {
        answer_without_body(method, READ_ONLY, out)?;
        return Ok(Answer::Finished);
    }
    let mut headers = with_cors(&Icon::HEADERS);
    headers.push(CLOSE);
    write_response_head(out, 200, &headers, icon.png().len())?;
    Ok(match method {
        "GET" => Answer::FinishedWithSharedBody(icon.png()),
        _ => Answer::Finished,
    })
}
