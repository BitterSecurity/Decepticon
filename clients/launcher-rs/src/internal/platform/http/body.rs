//! Reads an answer's body, unpacked as Go's transport does.

use std::io::{self, Write};

use flate2::write::MultiGzDecoder;
use reqwest::header::{ACCEPT_ENCODING, CONTENT_ENCODING, HeaderMap};

use super::Request;
use super::error::transport_error;
use crate::internal::platform::go::{Context, Error, errno_text};

/// Whether to unpack the body: only if the caller did not ask for an encoding.
pub fn is_gzip(request: &Request, answer: &HeaderMap) -> bool {
    let chosen = |(name, _): &(String, String)| name.eq_ignore_ascii_case(ACCEPT_ENCODING.as_str());
    let coding = answer.get(CONTENT_ENCODING);
    !request.headers.iter().any(chosen)
        && coding.is_some_and(|coding| coding.as_bytes().eq_ignore_ascii_case(b"gzip"))
}

/// Where the content goes, and how much of it there was.
struct Target<'a> {
    out: Option<&'a mut dyn Write>,
    kept: Vec<u8>,
    limit: usize,
    written: u64,
}

impl Write for Target<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if let Some(out) = &mut self.out {
            out.write_all(data)?;
        } else {
            let room = self.limit - self.kept.len();
            self.kept.extend_from_slice(&data[..data.len().min(room)]);
        }
        self.written += data.len() as u64;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

enum Coding<'a> {
    Plain(Target<'a>),
    Gzip(Box<MultiGzDecoder<Target<'a>>>),
}

pub struct Sink<'a>(Coding<'a>);

impl<'a> Sink<'a> {
    /// Keeps the first `limit` bytes.
    pub fn memory(limit: usize, gzip: bool) -> Self {
        Self::new(None, limit, gzip)
    }

    pub fn writer(out: &'a mut dyn Write, gzip: bool) -> Self {
        Self::new(Some(out), usize::MAX, gzip)
    }

    fn new(out: Option<&'a mut dyn Write>, limit: usize, gzip: bool) -> Self {
        let target = Target {
            out,
            kept: Vec::new(),
            limit,
            written: 0,
        };
        Self(if gzip {
            Coding::Gzip(Box::new(MultiGzDecoder::new(target)))
        } else {
            Coding::Plain(target)
        })
    }

    fn target(&self) -> &Target<'a> {
        match &self.0 {
            Coding::Plain(target) => target,
            Coding::Gzip(decoder) => decoder.get_ref(),
        }
    }

    pub fn written(&self) -> u64 {
        self.target().written
    }

    fn is_full(&self) -> bool {
        self.target().kept.len() >= self.target().limit
    }

    fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        match &mut self.0 {
            Coding::Plain(target) => target.write_all(chunk),
            Coding::Gzip(decoder) => decoder.write_all(chunk),
        }
    }

    /// The decoder reports a cut trailer and a wrong checksum alike; Go would name
    /// the wrong checksum.
    fn finish(&mut self) -> Option<Error> {
        let finished = match &mut self.0 {
            Coding::Plain(_) => Ok(()),
            Coding::Gzip(decoder) => decoder.try_finish(),
        };
        finished.err().map(|_| Error::new("unexpected EOF"))
    }

    pub fn into_bytes(self) -> Vec<u8> {
        match self.0 {
            Coding::Plain(target) => target.kept,
            Coding::Gzip(mut decoder) => std::mem::take(&mut decoder.get_mut().kept),
        }
    }
}

/// Reads until the end, the limit or an error, which is returned.
pub async fn read_body(
    ctx: &Context,
    answer: &mut reqwest::Response,
    sink: &mut Sink<'_>,
) -> Option<Error> {
    while !sink.is_full() {
        let chunk = tokio::select! {
            biased;
            error = ctx.done() => return Some(error),
            chunk = answer.chunk() => chunk,
        };
        let written = match chunk {
            Err(error) => return Some(transport_error(&error, true)),
            Ok(None) => return sink.finish(),
            Ok(Some(chunk)) => sink.write(&chunk),
        };
        if let Err(error) = written {
            return Some(content_error(&error));
        }
    }
    None
}

fn content_error(error: &io::Error) -> Error {
    let text = errno_text(error);
    if text.contains("gzip") {
        return Error::new("gzip: invalid header");
    }
    Error::new(text)
}
