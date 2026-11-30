//! Writing changes as an incremental update: the changed and new objects,
//! a cross-reference section in the style of the file's last one (a table
//! or a cross-reference stream) and a trailer whose `/Prev` points at the
//! file's last section, appended to the unchanged original bytes. So the
//! original content (and the byte ranges digital signatures cover) stays
//! exactly as it was.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use hayro_syntax::object::{Dict as HDict, ObjectIdentifier};
use hayro_syntax::reader::{Reader, ReaderExt};

use crate::obj::{from_dict, write_indirect, Dict, Id, Obj};

/// What the update needs from the file's trailers: the last section's
/// position and style, and what the whole chain of sections (`/Prev`,
/// `/XRefStm`) says.
#[derive(Debug, Clone, PartialEq)]
pub struct Trailer {
    /// Offset of the last cross-reference section (`startxref`).
    pub xref_offset: usize,
    /// The last section is a cross-reference stream.
    pub stream: bool,
    /// The largest `/Size` of all sections.
    pub size: u32,
    /// The first object number above every object any section lists (and
    /// at least `size`): where new objects can start.
    pub next_free: u32,
    pub root: Id,
    /// `/Info` of the newest section that has one.
    pub info: Option<Id>,
    /// `/ID` of the newest section that has one.
    pub id: Option<(Vec<u8>, Vec<u8>)>,
    pub encrypted: bool,
    /// `/Encrypt` as the file has it (a reference, or the dictionary with
    /// its strings as written): repeated in the update's trailer.
    pub encrypt: Option<Obj>,
}

fn rfind(data: &[u8], needle: &[u8]) -> Option<usize> {
    let from = data.len().saturating_sub(64 * 1024);
    data[from..].windows(needle.len()).rposition(|w| w == needle).map(|p| p + from)
}

fn find(data: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    data.get(from..)?.windows(needle.len()).position(|w| w == needle).map(|p| p + from)
}

/// One cross-reference section.
struct Section {
    dict: Dict,
    stream: bool,
    /// Highest object number listed + 1.
    end: u32,
}

fn read_int(r: &mut Reader<'_>) -> Option<i64> {
    r.skip_white_spaces_and_comments();
    r.read_without_context::<i64>()
}

fn read_section(data: &[u8], off: usize) -> Option<Section> {
    let mut r = Reader::new(data);
    r.jump(off);
    r.skip_white_spaces_and_comments();
    if r.forward_tag(b"xref").is_some() {
        // Subsections: "first count", then `count` entries "offset gen n|f".
        let mut end = 0u32;
        let mut trailer_at = None;
        for _ in 0..1_000_000 {
            r.skip_white_spaces_and_comments();
            if r.peek_tag(b"trailer").is_some() {
                trailer_at = Some(r.offset());
                break;
            }
            let (Some(first), Some(count)) = (read_int(&mut r), read_int(&mut r)) else { break };
            let Some(last) = first.checked_add(count).filter(|&l| first >= 0 && count >= 0 && l <= u32::MAX as i64) else {
                break;
            };
            if count > 0 {
                end = end.max(last as u32);
            }
            let mut ok = true;
            for _ in 0..count {
                if read_int(&mut r).is_none() || read_int(&mut r).is_none() {
                    ok = false;
                    break;
                }
                r.skip_white_spaces();
                if !matches!(r.read_byte(), Some(b'n' | b'f')) {
                    ok = false;
                    break;
                }
            }
            if !ok {
                break;
            }
        }
        let t = trailer_at.or_else(|| find(data, off, b"trailer"))?;
        let mut r = Reader::new(data);
        r.jump(t + 7);
        r.skip_white_spaces_and_comments();
        let d = r.read_without_context::<HDict<'_>>()?;
        return Some(Section { dict: from_dict(&d, 0), stream: false, end });
    }
    r.read_without_context::<ObjectIdentifier>()?;
    r.skip_white_spaces_and_comments();
    let d = r.read_without_context::<HDict<'_>>()?;
    let dict = from_dict(&d, 0);
    if dict.name("Type") != Some(b"XRef") {
        return None;
    }
    let size = dict.get("Size").and_then(Obj::as_f64).unwrap_or(0.0).max(0.0) as u64;
    let mut end = 0u64;
    match dict.get("Index") {
        Some(Obj::Array(a)) => {
            let v: Vec<u64> = a.iter().filter_map(Obj::as_f64).map(|x| x.max(0.0) as u64).collect();
            for p in v.chunks_exact(2) {
                if p[1] > 0 {
                    end = end.max(p[0] + p[1]);
                }
            }
        }
        _ => end = size,
    }
    Some(Section { dict, stream: true, end: end.min(u32::MAX as u64) as u32 })
}

fn offset_of(d: &Dict, key: &str, len: usize) -> Option<usize> {
    let v = d.get(key)?.as_f64()?;
    (v > 0.0 && (v as usize) < len).then_some(v as usize)
}

/// Read the trailer of `data` (the file as it is on disk): the last section
/// and the chain of sections before it.
pub fn read_trailer(data: &[u8]) -> Result<Trailer, String> {
    let damaged = || "the cross-reference data of this file is damaged".to_string();
    let sx = rfind(data, b"startxref").ok_or_else(damaged)?;
    let mut r = Reader::new(data);
    r.jump(sx + 9);
    r.skip_white_spaces_and_comments();
    let off = r.read_without_context::<i64>().filter(|&o| o > 0 && (o as usize) < data.len()).ok_or_else(damaged)? as usize;
    let last = read_section(data, off).ok_or_else(damaged)?;
    let mut t = Trailer {
        xref_offset: off,
        stream: last.stream,
        size: 0,
        next_free: 0,
        root: (0, 0),
        info: None,
        id: None,
        encrypted: false,
        encrypt: None,
    };
    let mut root = None;
    let mut visited = HashSet::new();
    let mut next = Some((off, last));
    let mut sections = 0;
    while let Some((at, s)) = next.take() {
        visited.insert(at);
        sections += 1;
        let d = &s.dict;
        let size = d.get("Size").and_then(Obj::as_f64).filter(|&v| v > 0.0 && v < u32::MAX as f64).map(|v| v as u32);
        if sections == 1 && size.is_none() {
            return Err(damaged());
        }
        t.size = t.size.max(size.unwrap_or(0));
        t.next_free = t.next_free.max(s.end);
        if root.is_none() {
            root = d.get("Root").and_then(Obj::as_ref_id);
        }
        if t.info.is_none() {
            t.info = d.get("Info").and_then(Obj::as_ref_id);
        }
        if t.id.is_none() {
            if let Some(Obj::Array(a)) = d.get("ID") {
                if let (Some(Obj::Str(a0)), Some(Obj::Str(a1))) = (a.first(), a.get(1)) {
                    t.id = Some((a0.clone(), a1.clone()));
                }
            }
        }
        if t.encrypt.is_none() {
            t.encrypt = d.get("Encrypt").filter(|e| !matches!(e, Obj::Null)).cloned();
        }
        // A hybrid file's table names a cross-reference stream as well.
        if let Some(x) = offset_of(d, "XRefStm", data.len()) {
            if visited.insert(x) {
                if let Some(xs) = read_section(data, x) {
                    t.next_free = t.next_free.max(xs.end);
                    t.size = t.size.max(xs.dict.get("Size").and_then(Obj::as_f64).unwrap_or(0.0).max(0.0) as u32);
                }
            }
        }
        if sections < 4096 {
            if let Some(p) = offset_of(d, "Prev", data.len()).filter(|p| !visited.contains(p)) {
                // A broken /Prev ends the chain; the newer sections still count.
                next = read_section(data, p).map(|s| (p, s));
            }
        }
    }
    t.root = root.ok_or_else(damaged)?;
    t.encrypted = t.encrypt.is_some();
    t.next_free = t.next_free.max(t.size).max(1);
    Ok(t)
}

/// The dictionary of indirect object `id` as written in the file (its
/// strings not decrypted), found by its `N G obj` header (the last one in
/// the file). For the encryption dictionary, which is never in an object
/// stream.
pub fn read_raw_dict(data: &[u8], id: Id) -> Option<Dict> {
    let head = format!("{} {} obj", id.0, id.1);
    let h = head.as_bytes();
    let mut end = data.len();
    loop {
        let p = data[..end].windows(h.len()).rposition(|w| w == h)?;
        let starts = p == 0 || !data[p - 1].is_ascii_digit();
        if starts {
            let mut r = Reader::new(data);
            r.jump(p + h.len());
            r.skip_white_spaces_and_comments();
            if let Some(d) = r.read_without_context::<HDict<'_>>() {
                return Some(from_dict(&d, 0));
            }
        }
        end = p;
    }
}

/// 16 bytes that differ from save to save (the second part of `/ID`).
fn fresh_id(seed: &[u8]) -> Vec<u8> {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    let mix = |h: u64, b: u8| (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ t;
    for &b in seed.iter().take(4096) {
        h = mix(h, b);
    }
    let mut out = Vec::with_capacity(16);
    for i in 0..16u8 {
        h = mix(h, i);
        out.push((h >> 29) as u8 ^ (h >> 7) as u8);
    }
    out
}

/// Runs of consecutive object numbers: (first, count).
fn subsections(nums: &[u32]) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for &n in nums {
        match out.last_mut() {
            Some((s, c)) if *s + *c == n => *c += 1,
            _ => out.push((n, 1)),
        }
    }
    out
}

/// The bytes to append to `base` (the whole file as it is) for `objects`
/// (changed and new, any order). `size` is the next free object number at
/// least (the update's `/Size` covers every object written).
pub fn build_update(base: &[u8], trailer: &Trailer, objects: &[(Id, &Obj)], size: u32) -> Vec<u8> {
    build_update_at(base.len(), matches!(base.last(), Some(b'\n' | b'\r')), trailer, objects, size)
}

/// [`build_update`] for a file of `start` bytes (`at_line_start`: it ends
/// with a line break).
fn build_update_at(start: usize, at_line_start: bool, trailer: &Trailer, objects: &[(Id, &Obj)], size: u32) -> Vec<u8> {
    let mut objs: Vec<&(Id, &Obj)> = objects.iter().collect();
    objs.sort_by_key(|(id, _)| id.0);
    let mut out = Vec::new();
    // The update starts on a line of its own.
    if !at_line_start {
        out.push(b'\n');
    }
    let mut offsets: Vec<(Id, usize)> = Vec::with_capacity(objs.len() + 1);
    for (id, o) in objs {
        offsets.push((*id, start + out.len()));
        write_indirect(&mut out, *id, o);
    }
    let max_num = offsets.iter().map(|(id, _)| id.0).max().unwrap_or(0);
    let mut size = size.max(trailer.size).max(max_num + 1);
    let id_arr = trailer.id.as_ref().map(|(first, _)| {
        Obj::Array(vec![Obj::Str(first.clone()), Obj::Str(fresh_id(&out))])
    });
    // The entries the trailer repeats from the file's (`/Encrypt` must be in
    // every trailer of an encrypted file, `/ID` too).
    let common = |mut d: Dict, size: u32| {
        d.set("Size", Obj::Int(size as i64));
        d.set("Root", Obj::reference(trailer.root));
        if let Some(i) = trailer.info {
            d.set("Info", Obj::reference(i));
        }
        if let Some(e) = &trailer.encrypt {
            d.set("Encrypt", e.clone());
        }
        if let Some(a) = &id_arr {
            d.set("ID", a.clone());
        }
        d.set("Prev", Obj::Int(trailer.xref_offset as i64));
        d
    };
    // A table entry has ten digits for the offset: past 10 GB only a
    // cross-reference stream can say where the objects are.
    let too_far = offsets.iter().any(|(_, o)| *o as u64 >= 10_000_000_000) || start as u64 + out.len() as u64 >= 10_000_000_000;
    if trailer.stream || too_far {
        // The cross-reference stream is an object of the update itself.
        let xref_id = (size, 0);
        size += 1;
        let xref_pos = start + out.len();
        offsets.push((xref_id, xref_pos));
        let max_off = offsets.iter().map(|(_, o)| *o as u64).max().unwrap_or(0);
        let width = ((64 - max_off.leading_zeros()).div_ceil(8)).max(1) as usize;
        let nums: Vec<u32> = offsets.iter().map(|(id, _)| id.0).collect();
        let mut data = Vec::with_capacity(offsets.len() * (3 + width));
        for (id, off) in &offsets {
            data.push(1u8);
            data.extend_from_slice(&(*off as u64).to_be_bytes()[8 - width..]);
            data.extend_from_slice(&(id.1.clamp(0, 65535) as u16).to_be_bytes());
        }
        let index: Vec<Obj> =
            subsections(&nums).into_iter().flat_map(|(s, c)| [Obj::Int(s as i64), Obj::Int(c as i64)]).collect();
        let tdict = common(
            Dict::new()
                .with("Type", Obj::name("XRef"))
                .with("Index", Obj::Array(index))
                .with("W", Obj::nums(&[1.0, width as f64, 2.0])),
            size,
        );
        write_indirect(&mut out, xref_id, &Obj::Stream(tdict, data));
        let _ = write!(Text(&mut out), "startxref\n{xref_pos}\n%%EOF\n");
    } else {
        let xref_pos = start + out.len();
        // Only the objects of the update: entry 0 (the head of the free
        // list) is the file's, unchanged.
        let mut table = String::from("xref\n");
        let mut i = 0;
        let nums: Vec<u32> = offsets.iter().map(|(id, _)| id.0).collect();
        for (s, c) in subsections(&nums) {
            let _ = writeln!(table, "{s} {c}");
            for (id, off) in &offsets[i..i + c as usize] {
                let _ = write!(table, "{:010} {:05} n\r\n", off, id.1.clamp(0, 65535));
            }
            i += c as usize;
        }
        out.extend_from_slice(table.as_bytes());
        let tdict = common(Dict::new(), size);
        out.extend_from_slice(b"trailer\n");
        crate::obj::write_obj(&mut out, &Obj::Dict(tdict));
        let _ = write!(Text(&mut out), "\nstartxref\n{xref_pos}\n%%EOF\n");
    }
    out
}

struct Text<'a>(&'a mut Vec<u8>);

impl std::fmt::Write for Text<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

/// A temporary file name for a save of `target`: next to it (on the same
/// volume, so it can replace `target` by a rename), and different for every
/// call, process and instance (two windows saving the same file never write
/// into one temporary file).
pub fn temp_path(target: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let name = target.file_name().map_or_else(|| "document.pdf".into(), |n| n.to_string_lossy().into_owned());
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    target.with_file_name(format!(".{name}.{}-{t:x}-{n}.pdfrust-saving", std::process::id()))
}

/// Write `base` followed by `update` to a new temporary file for `target`
/// and flush it to disk (`sync_all`, before it can be renamed over the
/// target). Returns the temporary file's path; `target` is not touched.
pub fn write_temp(target: &Path, base: &[u8], update: &[u8]) -> std::io::Result<PathBuf> {
    let mut last = None;
    for _ in 0..8 {
        let tmp = temp_path(target);
        // `create_new`: never into a file someone else is writing.
        let mut f = match std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                last = Some(e);
                continue;
            }
            Err(e) => return Err(e),
        };
        let result = (|| {
            f.write_all(base)?;
            f.write_all(update)?;
            f.sync_all()
        })();
        drop(f);
        if let Err(e) = result {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        return Ok(tmp);
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no temporary file name")))
}

/// Replace `target` by `tmp` with a rename (atomic on the same volume: a
/// reader sees the old file or the new one, never a mixture). While the
/// target is still memory-mapped (by this process, until every holder has
/// let go of it, or by another program) the rename fails; it is retried
/// for up to `wait`. On failure `target` is unchanged and `tmp` is kept.
pub fn replace(tmp: &Path, target: &Path, wait: Duration) -> std::io::Result<()> {
    let t0 = Instant::now();
    loop {
        match std::fs::rename(tmp, target) {
            Ok(()) => {
                // The rename itself is durable once the directory is.
                #[cfg(unix)]
                if let Some(dir) = target.parent().and_then(|d| std::fs::File::open(d).ok()) {
                    let _ = dir.sync_all();
                }
                return Ok(());
            }
            Err(e) if t0.elapsed() < wait => {
                log::debug!("replacing {}: {e}; retrying", target.display());
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(e),
        }
    }
}

/// `D:YYYYMMDDHHmmSSZ` for now (UTC).
pub fn pdf_date_now() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    pdf_date(secs)
}

/// `D:YYYYMMDDHHmmSSZ` for a Unix time (UTC).
pub fn pdf_date(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("D:{y:04}{m:02}{d:02}{:02}{:02}{:02}Z", rem / 3600, rem / 60 % 60, rem % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A subsection header near i64::MAX (found by the annot_text fuzzer):
    /// no overflow, the section is just not read.
    #[test]
    fn huge_subsection_numbers_do_not_overflow() {
        for head in ["9223372036854775807 1", "1 9223372036854775807", "9223372036854775000 9223372036854775000"] {
            let data = format!("xref\n{head}\n0000000000 65535 f \ntrailer\n<< /Size 1 >>\n");
            let _ = read_section(data.as_bytes(), 0);
        }
    }

    #[test]
    fn dates() {
        assert_eq!(pdf_date(0), "D:19700101000000Z");
        assert_eq!(pdf_date(1_795_000_000), "D:20261118110640Z");
        assert_eq!(pdf_date(951_782_400), "D:20000229000000Z");
    }

    #[test]
    fn runs() {
        assert_eq!(subsections(&[3, 4, 5, 9, 11, 12]), vec![(3, 3), (9, 1), (11, 2)]);
        assert!(subsections(&[]).is_empty());
    }

    /// A file with an original section (with /Info and /ID) and an update
    /// whose trailer has neither and a /Size that is too small.
    fn chained() -> Vec<u8> {
        let mut f = b"%PDF-1.4\n".to_vec();
        let o1 = f.len();
        f.extend_from_slice(b"1 0 obj\n<< /Type /Catalog >>\nendobj\n");
        let o2 = f.len();
        f.extend_from_slice(b"2 0 obj\n<< /Title (x) >>\nendobj\n");
        let x1 = f.len();
        f.extend_from_slice(
            format!(
                "xref\n0 3\n0000000000 65535 f\r\n{o1:010} 00000 n\r\n{o2:010} 00000 n\r\ntrailer\n<< /Size 3 /Root 1 0 R /Info 2 0 R /ID [<aabb> <ccdd>] >>\nstartxref\n{x1}\n%%EOF\n"
            )
            .as_bytes(),
        );
        let o9 = f.len();
        f.extend_from_slice(b"9 0 obj\n(late)\nendobj\n");
        let x2 = f.len();
        f.extend_from_slice(
            format!("xref\n9 1\n{o9:010} 00000 n\r\ntrailer\n<< /Size 4 /Root 1 0 R /Prev {x1} >>\nstartxref\n{x2}\n%%EOF\n").as_bytes(),
        );
        f
    }

    #[test]
    fn the_prev_chain_is_followed() {
        let f = chained();
        let t = read_trailer(&f).unwrap();
        assert_eq!(t.info, Some((2, 0)), "/Info of the older trailer is kept");
        assert_eq!(t.id, Some((vec![0xaa, 0xbb], vec![0xcc, 0xdd])), "/ID of the older trailer is kept");
        assert_eq!(t.size, 4);
        assert_eq!(t.next_free, 10, "object 9 exists although /Size says 4");
        assert!(!t.encrypted);
        let o = Obj::Int(1);
        let update = String::from_utf8(build_update(&f, &t, &[((10, 0), &o)], t.next_free)).unwrap();
        assert!(update.contains("/Info 2 0 R") && update.contains("/ID [<AABB> "), "{update}");
        assert!(!update.contains("65535 f"), "the free list head is not overwritten: {update}");
        assert!(update.contains("xref\n10 1\n"), "{update}");
    }

    #[test]
    fn hybrid_files_count_the_xref_stream() {
        // A table whose /XRefStm lists objects up to 41.
        let mut f = b"%PDF-1.5\n".to_vec();
        let o1 = f.len();
        f.extend_from_slice(b"1 0 obj\n<< /Type /Catalog >>\nendobj\n");
        let xs = f.len();
        let data = [1u8, 0, 0, 0, 9, 0];
        f.extend_from_slice(format!("40 0 obj\n<< /Type /XRef /Size 42 /Index [41 1] /W [1 4 1] /Length {} >>\nstream\n", data.len()).as_bytes());
        f.extend_from_slice(&data);
        f.extend_from_slice(b"\nendstream\nendobj\n");
        let x = f.len();
        f.extend_from_slice(
            format!("xref\n0 2\n0000000000 65535 f\r\n{o1:010} 00000 n\r\ntrailer\n<< /Size 2 /Root 1 0 R /XRefStm {xs} >>\nstartxref\n{x}\n%%EOF\n").as_bytes(),
        );
        let t = read_trailer(&f).unwrap();
        assert!(!t.stream);
        assert_eq!(t.size, 42);
        assert_eq!(t.next_free, 42, "new objects go above those of the xref stream");
    }

    #[test]
    fn offsets_past_10_gb_get_an_xref_stream() {
        let t = Trailer {
            xref_offset: 100,
            stream: false,
            size: 5,
            next_free: 5,
            root: (1, 0),
            info: None,
            id: None,
            encrypted: false,
            encrypt: None,
        };
        let o = Obj::Int(7);
        let near = build_update_at(9_999_999_990, true, &t, &[((5, 0), &o)], 6);
        let s = String::from_utf8_lossy(&near);
        assert!(s.contains("/Type /XRef") && s.contains("/W [1 5 2]"), "{s}");
        assert!(!s.contains("\nxref\n"));
        let small = build_update_at(1000, true, &t, &[((5, 0), &o)], 6);
        assert!(String::from_utf8_lossy(&small).contains("xref\n5 1\n0000001000 00000 n\r\n"));
    }

    #[test]
    fn temporary_files_are_unique() {
        let target = std::env::temp_dir().join(format!("pdfrust-incr-{}", std::process::id())).join("a.pdf");
        let (a, b) = (temp_path(&target), temp_path(&target));
        assert_ne!(a, b);
        assert_eq!(a.parent(), target.parent(), "next to the target (the same volume)");
        let dir = target.parent().unwrap();
        std::fs::create_dir_all(dir).unwrap();
        let t1 = write_temp(&target, b"base", b"+1").unwrap();
        let t2 = write_temp(&target, b"base", b"+2").unwrap();
        assert_ne!(t1, t2);
        assert_eq!(std::fs::read(&t1).unwrap(), b"base+1");
        assert_eq!(std::fs::read(&t2).unwrap(), b"base+2");
        let _ = std::fs::remove_dir_all(dir);
    }
}
