//! One connection: asks for its segment, retries, and writes each piece at its place in the file.
use std::{fs::File, io, sync::{Arc, Mutex}, time::{Duration, Instant}};

use futures::StreamExt;
use reqwest::{header::{HeaderMap, HeaderValue, ACCEPT_ENCODING, CONTENT_RANGE, IF_RANGE, RANGE, RETRY_AFTER}, StatusCode, Url};

use super::plan::Segment;

/// Pieces are gathered up to this size, so the disk is not asked for every packet.
const WRITE: usize = 512 * 1024;
const WAITS: [u64; 4] = [1, 3, 8, 15];
const LONGEST_WAIT: Duration = Duration::from_secs(120);

/// What every connection of one download shares.
pub(super) struct Job {
    pub client: reqwest::Client,
    /// The address after redirects, and the headers its host may see.
    pub url: Url,
    pub headers: HeaderMap,
    /// Strong ETag or date of the file. `None`: the server cannot send a part of it.
    pub validator: Option<String>,
    pub file: Arc<File>,
    pub plan: Mutex<Vec<Segment>>,
}

#[derive(Debug, PartialEq)]
pub(super) enum End {
    Done,
    /// 429 or 503: this host wants fewer connections, and no request before the wait is over.
    Throttled(Duration),
    /// The server has another file now.
    Changed,
    /// The address stopped working, as signed links do after some minutes. The original one is asked again.
    Expired,
    Network(Option<u16>),
    Disk,
}

pub(super) fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    let wait = match value.parse::<u64>() {
        Ok(seconds) => Duration::from_secs(seconds),
        Err(_) => httpdate::parse_http_date(value).ok()?.duration_since(std::time::SystemTime::now()).unwrap_or_default(),
    };
    Some(wait.min(LONGEST_WAIT))
}

/// First byte, last byte and full size of `bytes 0-9/100`.
pub(super) fn content_range(headers: &HeaderMap) -> Option<(u64, u64, u64)> {
    let (range, total) = headers.get(CONTENT_RANGE)?.to_str().ok()?.strip_prefix("bytes ")?.split_once('/')?;
    let (first, last) = range.split_once('-')?;
    Some((first.trim().parse().ok()?, last.trim().parse().ok()?, total.trim().parse().ok()?))
}

#[cfg(windows)]
fn write_at(file: &File, bytes: &[u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    let mut rest = bytes;
    while !rest.is_empty() {
        let count = file.seek_write(rest, offset)?;
        if count == 0 { return Err(io::ErrorKind::WriteZero.into()); }
        rest = &rest[count..];
        offset += count as u64;
    }
    Ok(())
}
#[cfg(not(windows))]
fn write_at(file: &File, bytes: &[u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, bytes, offset)
}

/// The player's speed limit, shared by every transfer.
pub(super) mod pace {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static LIMIT: AtomicU64 = AtomicU64::new(0);
    static NEXT: Mutex<Option<Instant>> = Mutex::new(None);

    pub(crate) fn set(bytes_per_second: Option<u64>) { LIMIT.store(bytes_per_second.unwrap_or(0), Ordering::Relaxed); }

    pub(super) async fn take(bytes: usize) {
        let limit = LIMIT.load(Ordering::Relaxed);
        if limit == 0 { return; }
        let until = {
            let mut next = NEXT.lock().unwrap_or_else(|error| error.into_inner());
            let from = next.unwrap_or_else(Instant::now).max(Instant::now());
            let until = from + Duration::from_secs_f64(bytes as f64 / limit as f64);
            *next = Some(until);
            until
        };
        tokio::time::sleep_until(until.into()).await;
    }
}

impl Job {
    fn segment(&self, index: usize) -> Segment { self.plan.lock().unwrap()[index].clone() }

    /// Writes `bytes` at the segment's next byte. What lies past its end belongs to another connection by now.
    async fn write(&self, index: usize, bytes: Vec<u8>) -> Result<bool, End> {
        let segment = self.segment(index);
        let count = bytes.len().min(usize::try_from(segment.left()).unwrap_or(usize::MAX));
        let (file, offset) = (self.file.clone(), segment.next());
        tauri::async_runtime::spawn_blocking(move || write_at(&file, &bytes[..count], offset)).await
            .map_err(|_| End::Disk)?.map_err(|_| End::Disk)?;
        let mut plan = self.plan.lock().unwrap();
        let segment = &mut plan[index];
        segment.written = (segment.written + count as u64).min(segment.end - segment.start);
        Ok(segment.left() == 0)
    }

    /// One request. `Err(None)`: the line dropped, worth another try.
    async fn attempt(&self, index: usize) -> Result<(), Option<End>> {
        let segment = self.segment(index);
        let mut request = self.client.get(self.url.clone()).headers(self.headers.clone())
            .header(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        if let Some(validator) = &self.validator {
            request = request.header(RANGE, format!("bytes={}-{}", segment.next(), segment.end - 1)).header(IF_RANGE, validator.as_str());
        }
        let response = request.send().await.map_err(|_| None)?;
        let status = response.status();
        match status {
            StatusCode::PARTIAL_CONTENT if self.validator.is_some() => {
                if content_range(response.headers()).is_none_or(|(first, ..)| first != segment.next()) { return Err(Some(End::Changed)); }
            }
            StatusCode::OK if self.validator.is_none() => {}
            // The whole file instead of a part: `If-Range` did not match. 416 says the same of a shorter one.
            StatusCode::OK | StatusCode::RANGE_NOT_SATISFIABLE => return Err(Some(End::Changed)),
            StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE =>
                return Err(Some(End::Throttled(retry_after(response.headers()).unwrap_or(Duration::from_secs(5))))),
            StatusCode::REQUEST_TIMEOUT => return Err(None),
            _ if status.is_server_error() => return Err(None),
            _ if status.is_redirection() || matches!(status.as_u16(), 401 | 403 | 404 | 410) => return Err(Some(End::Expired)),
            _ => return Err(Some(End::Network(Some(status.as_u16())))),
        }
        let mut stream = response.bytes_stream();
        let mut waiting = Vec::with_capacity(WRITE);
        loop {
            let piece = stream.next().await;
            let ended = piece.is_none();
            let mut broken = false;
            match piece {
                Some(Ok(bytes)) => { pace::take(bytes.len()).await; waiting.extend_from_slice(&bytes); }
                Some(Err(_)) => broken = true,
                None => {}
            }
            if !waiting.is_empty() && (ended || broken || waiting.len() >= WRITE) {
                if self.write(index, std::mem::replace(&mut waiting, Vec::with_capacity(WRITE))).await.map_err(Some)? { return Ok(()); }
            }
            if broken { return Err(None); }
            if ended {
                // Without a size there is no other sign of the end than the end.
                let mut plan = self.plan.lock().unwrap();
                let segment = &mut plan[index];
                if segment.end == u64::MAX { segment.end = segment.next(); }
                return if segment.left() == 0 { Ok(()) } else { Err(None) };
            }
        }
    }

    /// Downloads segment `index` to its end. Dropping the future stops it; what was written stays counted.
    pub(super) async fn run(&self, index: usize) -> End {
        let mut waits = WAITS.iter();
        let mut before = self.segment(index).written;
        loop {
            match self.attempt(index).await {
                Ok(()) => return End::Done,
                Err(Some(end)) => return end,
                Err(None) => {}
            }
            {
                let mut plan = self.plan.lock().unwrap();
                let segment = &mut plan[index];
                if self.validator.is_none() { segment.written = 0; }
                // A line that drops now and then but moves on is not a dead one.
                else if segment.written > before { waits = WAITS.iter(); }
                before = segment.written;
                if segment.left() == 0 { return End::Done; }
            }
            let Some(wait) = waits.next() else { return End::Network(None) };
            tokio::time::sleep(Duration::from_secs(*wait)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(name: reqwest::header::HeaderName, value: &str) -> HeaderMap {
        HeaderMap::from_iter([(name, HeaderValue::from_str(value).unwrap())])
    }

    #[test]
    fn a_wait_is_read_in_seconds_or_as_a_date_and_has_a_ceiling() {
        assert_eq!(retry_after(&headers(RETRY_AFTER, "7")), Some(Duration::from_secs(7)));
        assert_eq!(retry_after(&headers(RETRY_AFTER, "999999")), Some(LONGEST_WAIT));
        assert_eq!(retry_after(&headers(RETRY_AFTER, "Wed, 21 Oct 2015 07:28:00 GMT")), Some(Duration::ZERO));
        assert_eq!(retry_after(&headers(RETRY_AFTER, "soon")), None);
        assert_eq!(retry_after(&HeaderMap::new()), None);
    }

    #[test]
    fn a_range_answer_is_read_whole_or_not_at_all() {
        assert_eq!(content_range(&headers(CONTENT_RANGE, "bytes 0-0/1234")), Some((0, 0, 1234)));
        for text in ["bytes 0-0/*", "bytes */1234", "0-0/1234", "bytes 0/1234", ""] {
            assert_eq!(content_range(&headers(CONTENT_RANGE, text)), None, "{text}");
        }
    }
}
