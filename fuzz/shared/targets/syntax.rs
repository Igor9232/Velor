//! hayro-syntax (the vendored copy): open PDF bytes, walk the xref and the
//! page tree, decode every stream (within a total budget) and lex every
//! page's content stream.

#![allow(dead_code)]

use hayro_syntax::object::Object;
use hayro_syntax::Pdf;

/// Total decoded bytes per input before further streams are skipped (the
/// library's own per-stream limit is `MAX_DECODED_LEN`, 2 GiB).
const DECODE_BUDGET: usize = 192 << 20;
/// Objects and content-stream instructions looked at, per input.
const MAX_OBJECTS: usize = 20_000;
const MAX_OPS: usize = 200_000;

pub fn open_walk_decode(data: &[u8]) {
    let Ok(pdf) = Pdf::new(data.to_vec()) else {
        return;
    };
    let _ = pdf.version();
    let _ = pdf.len();
    let _ = pdf.metadata();
    let _ = pdf.xref().root_id();
    let _ = pdf.xref().info_id();
    let _ = pdf.xref().is_encrypted();
    let _ = pdf.xref().has_optional_content_groups();

    let mut decoded = 0usize;
    for (i, obj) in pdf.objects().into_iter().enumerate() {
        if i >= MAX_OBJECTS {
            break;
        }
        let Object::Stream(s) = obj else { continue };
        let _ = s.filters();
        let _ = s.obj_id();
        let _ = s.try_raw_data();
        if decoded >= DECODE_BUDGET {
            continue;
        }
        if let Ok(d) = s.decoded() {
            decoded += d.len();
        }
        let mut n = 0usize;
        let _ = s.decode_flate_chunks(|c| {
            n += c.len();
            n < 64 << 20
        });
        decoded += n;
    }

    for page in pdf.pages().iter().take(64) {
        let _ = page.media_box();
        let _ = page.crop_box();
        let _ = page.intersected_crop_box();
        let _ = page.rotation();
        let _ = page.user_unit();
        let _ = page.base_dimensions();
        let _ = page.render_dimensions();
        let _ = page.initial_transform(true);
        let _ = page.page_stream().map(<[u8]>::len);
        // Lending iterators (inherent `next`, not `Iterator`).
        let mut typed = page.typed_operations();
        let mut n = 0;
        while n < MAX_OPS && typed.next().is_some() {
            n += 1;
        }
        let mut untyped = page.operations();
        let mut n = 0;
        while n < MAX_OPS {
            let Some(op) = untyped.next() else { break };
            let _ = op.operands().count();
            n += 1;
        }
    }
}

/// The same bytes opened with a password (exercises the decryption setup
/// on files with an `/Encrypt` dictionary).
pub fn open_with_password(data: &[u8]) {
    let (pw, rest) = match data.split_first() {
        Some((&n, rest)) => {
            let n = (n as usize % 8).min(rest.len());
            (String::from_utf8_lossy(&rest[..n]).into_owned(), &rest[n..])
        }
        None => return,
    };
    if let Ok(pdf) = Pdf::new_with_password(rest.to_vec(), &pw) {
        for page in pdf.pages().iter().take(4) {
            let mut ops = page.typed_operations();
            let mut n = 0;
            while n < 10_000 && ops.next().is_some() {
                n += 1;
            }
        }
    }
}
