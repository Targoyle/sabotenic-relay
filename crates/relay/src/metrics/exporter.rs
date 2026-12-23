use std::future::pending;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use bytes::BufMut;
use sabotenic_ws::{Request, ResponseError, parse_request, write_response_head};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Semaphore, oneshot};
use tokio::time::{Instant, sleep, timeout};

use super::readings::Readings;
use super::summary::log_summary;
use super::text::{CONTENT_TYPE, prometheus_text};
use crate::connection::finish_writing;
use crate::listen::{BoundListener, Listener};
use crate::repeated::RepeatedReports;
use crate::stream::Stream;

const PATH: &str = "/metrics";
const MAX_HEAD_BYTES: usize = 4096;
const HEAD_READ_BYTES: usize = 512;
const MAX_CONNECTIONS: usize = 4;
const TIME_PER_CONNECTION: Duration = Duration::from_secs(5);
const TIME_TO_READ_REQUEST: Duration = Duration::from_secs(1);
const PAUSE_AFTER_ACCEPT_ERROR: Duration = Duration::from_millis(100);
#[cfg(target_os = "linux")]
pub const OPEN_FILES: usize = 1 + MAX_CONNECTIONS;

const CLOSE: (&str, &str) = ("Connection", "close");
const NO_STORE: (&str, &str) = ("Cache-Control", "no-store");
const ALLOW: (&str, &str) = ("Allow", "GET, HEAD");

#[derive(Debug)]
pub struct Exporter {
    pub readings: Readings,
    pub listener: Option<BoundListener>,
    pub log_interval: Option<Duration>,
}

impl Exporter {
    pub async fn run(self, stopped: oneshot::Receiver<()>) {
        let readings = Arc::new(self.readings);
        tokio::select! {
            _ = stopped => {}
            () = serve(self.listener, &readings) => {}
            () = log_regularly(self.log_interval, &readings) => {}
        }
    }
}

async fn log_regularly(interval: Option<Duration>, readings: &Readings) {
    let Some(interval) = interval else {
        return pending().await;
    };
    let mut earlier = readings.read();
    let mut read_at = Instant::now();
    loop {
        sleep(interval).await;
        let now = readings.read();
        log_summary(&earlier, &now, read_at.elapsed());
        read_at = Instant::now();
        earlier = now;
    }
}

async fn serve(listener: Option<BoundListener>, readings: &Arc<Readings>) {
    let Some(listener) = listener else {
        return pending().await;
    };
    let listener = match Listener::try_from(listener) {
        Ok(listener) => listener,
        Err(error) => {
            tracing::error!(%error, "cannot serve the metrics");
            return pending().await;
        }
    };
    let room = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut failures = RepeatedReports::default();
    loop {
        let Ok(place) = Arc::clone(&room).acquire_owned().await else {
            return pending().await;
        };
        match listener.accept().await {
            Ok((stream, _)) => {
                let readings = Arc::clone(readings);
                tokio::spawn(async move {
                    let _ = timeout(TIME_PER_CONNECTION, answer(stream, &readings)).await;
                    drop(place);
                });
            }
            Err(error) => {
                if let Some(unreported) = failures.due(error.raw_os_error(), Instant::now()) {
                    tracing::error!(%error, unreported, "cannot accept connections for the metrics");
                }
                sleep(PAUSE_AFTER_ACCEPT_ERROR).await;
            }
        }
    }
}

async fn answer(mut stream: Stream, readings: &Readings) -> io::Result<()> {
    let head = timeout(TIME_TO_READ_REQUEST, read_head(&mut stream)).await??;
    let mut out = Vec::new();
    let written = match parse_request(&head, MAX_HEAD_BYTES) {
        Ok(Some(request)) => respond(&request, readings, &mut out),
        Ok(None) => return Err(io::ErrorKind::UnexpectedEof.into()),
        Err(error) => write_response_head(&mut out, error.status(), error.headers(), 0),
    };
    written.map_err(io::Error::other)?;
    stream.write_all(&out).await?;
    finish_writing(stream).await;
    Ok(())
}

async fn read_head(stream: &mut Stream) -> io::Result<Vec<u8>> {
    let mut head = Vec::with_capacity(HEAD_READ_BYTES);
    while matches!(parse_request(&head, MAX_HEAD_BYTES), Ok(None)) {
        let room = MAX_HEAD_BYTES.saturating_sub(head.len());
        if stream.read_buf(&mut (&mut head).limit(room)).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
    Ok(head)
}

fn respond(
    request: &Request<'_>,
    readings: &Readings,
    out: &mut Vec<u8>,
) -> Result<(), ResponseError> {
    let method = request.method();
    if request.path() != PATH {
        return write_response_head(out, 404, &[CLOSE], 0);
    }
    if !matches!(method, "GET" | "HEAD") {
        return write_response_head(out, 405, &[ALLOW, CLOSE], 0);
    }
    let body = prometheus_text(&readings.read());
    let headers = [("Content-Type", CONTENT_TYPE), NO_STORE, CLOSE];
    write_response_head(out, 200, &headers, body.len())?;
    if method == "GET" {
        out.extend_from_slice(body.as_bytes());
    }
    Ok(())
}
