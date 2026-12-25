//! One exchange with the server. The request runs on a thread of its own, so that a
//! cancellation or a time limit ends the wait at once.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::time::{Duration, Instant};

use ubume_core::CancelToken;
use ubume_core::http::{HttpClient, HttpError, Request};

/// How often a waiting exchange looks for a cancellation.
const POLL: Duration = Duration::from_millis(20);

pub(super) enum Arrived {
    Head(u16),
    Bytes(Vec<u8>),
    End,
}

pub(super) enum Broken {
    Cancelled,
    /// The deadline passed.
    TimedOut,
    Http(HttpError),
}

pub(super) struct Exchange {
    received: Receiver<Result<Arrived, HttpError>>,
    /// Stops the request thread; the caller's token is only read.
    stop: CancelToken,
    cancel: CancelToken,
    pub deadline: Instant,
}

impl Exchange {
    pub fn send(
        http: Arc<dyn HttpClient>,
        request: Request,
        cancel: &CancelToken,
        limit: Duration,
    ) -> Result<Exchange, HttpError> {
        let (sender, received) = sync_channel(8);
        let stop = CancelToken::new();
        let token = stop.clone();
        std::thread::Builder::new()
            .name("ubume-model".into())
            .spawn(move || {
                let mut response = match http.send(request, &token) {
                    Ok(response) => response,
                    Err(error) => {
                        let _ = sender.send(Err(error));
                        return;
                    }
                };
                if sender.send(Ok(Arrived::Head(response.status))).is_err() {
                    return;
                }
                loop {
                    let next = match response.chunk() {
                        Ok(Some(bytes)) => Ok(Arrived::Bytes(bytes)),
                        Ok(None) => Ok(Arrived::End),
                        Err(error) => Err(error),
                    };
                    let last = !matches!(next, Ok(Arrived::Bytes(_)));
                    if sender.send(next).is_err() || last {
                        return;
                    }
                }
            })
            .map_err(|error| HttpError::other(format!("The request could not start: {error}")))?;
        Ok(Exchange {
            received,
            stop,
            cancel: cancel.clone(),
            deadline: Instant::now() + limit,
        })
    }

    pub fn next(&self) -> Result<Arrived, Broken> {
        loop {
            if self.cancel.is_cancelled() {
                return Err(Broken::Cancelled);
            }
            let left = self.deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Broken::TimedOut);
            }
            match self.received.recv_timeout(left.min(POLL)) {
                Ok(Ok(arrived)) => return Ok(arrived),
                Ok(Err(error)) => return Err(Broken::Http(error)),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(Broken::Http(HttpError::connection_closed()));
                }
            }
        }
    }

    /// The rest of the body.
    pub fn body(&self) -> Result<Vec<u8>, Broken> {
        let mut all = Vec::new();
        loop {
            match self.next()? {
                Arrived::Bytes(bytes) => all.extend(bytes),
                Arrived::Head(_) => {}
                Arrived::End => return Ok(all),
            }
        }
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// A body as `response.text()` reads it.
pub(super) fn text(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}
