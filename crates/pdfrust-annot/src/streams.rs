//! Streams as they are now: the dictionary and the decoded data of a
//! stream object, whether this session made or changed it (the store) or
//! it is the file's (read through hayro-syntax, which also decrypts it).

use hayro_syntax::object::Stream;

use crate::obj::{from_dict, ident, Dict, Id, Obj};
use crate::session::EditSession;

/// Decoded stream data larger than this is not read.
const MAX_STREAM: usize = 64 << 20;

impl EditSession {
    /// The dictionary of stream `id`.
    pub(crate) fn fm_stream_dict(&self, id: Id) -> Option<Dict> {
        if let Some((g, o)) = self.store.get(&id.0) {
            return match o {
                Obj::Stream(d, _) if *g == id.1 => Some(d.clone()),
                _ => None,
            };
        }
        let s = self.base.pdf().xref().get::<Stream<'_>>(ident(id))?;
        Some(from_dict(s.dict(), 0))
    }

    /// The decoded data of stream `id`.
    pub(crate) fn fm_stream_data(&self, id: Id) -> Option<Vec<u8>> {
        if let Some((g, o)) = self.store.get(&id.0) {
            return match o {
                Obj::Stream(d, data) if *g == id.1 => {
                    if d.get("Filter").is_none() {
                        Some(data.clone())
                    } else {
                        inflate(d, data)
                    }
                }
                _ => None,
            };
        }
        let s = self.base.pdf().xref().get::<Stream<'_>>(ident(id))?;
        let d = s.decoded().ok()?;
        (d.len() <= MAX_STREAM).then(|| d.into_owned())
    }

    /// The text of a string or a stream (JavaScript, for instance): `o` or
    /// what it refers to.
    pub(crate) fn fm_text_or_stream(&self, o: &Obj) -> Option<String> {
        match o {
            Obj::Str(s) => Some(crate::obj::decode_text(s)),
            Obj::Ref(n, g) => match self.get((*n, *g)) {
                Some(Obj::Str(s)) => Some(crate::obj::decode_text(&s)),
                _ => self.fm_stream_data((*n, *g)).map(|d| crate::obj::decode_text(&d)),
            },
            _ => None,
        }
    }
}

/// Streams this session made are flate-compressed or plain.
fn inflate(d: &Dict, data: &[u8]) -> Option<Vec<u8>> {
    use std::io::Read as _;
    match d.get("Filter") {
        Some(Obj::Name(n)) if n == b"FlateDecode" => {
            let mut out = Vec::new();
            flate2::read::ZlibDecoder::new(data).take(MAX_STREAM as u64).read_to_end(&mut out).ok()?;
            Some(out)
        }
        _ => None,
    }
}
