//! A ZIP archive writer (APPNOTE 6.3): stored or Deflate entries with
//! CRC-32, UTF-8 names, a central directory; no ZIP64 (archives and
//! entries up to 4 GB), no encryption. Enough for Office Open XML
//! packages.

use std::io::Write;

/// The CRC-32 (IEEE 802.3, reflected, as ZIP and PNG use it) of `data`.
pub fn crc32(data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, v) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            *v = c;
        }
        t
    });
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c = t[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
    }
    c ^ 0xFFFF_FFFF
}

struct Written {
    name: Vec<u8>,
    method: u16,
    crc: u32,
    compressed: u32,
    size: u32,
    offset: u32,
}

/// Builds an archive in memory.
pub struct ZipWriter {
    out: Vec<u8>,
    entries: Vec<Written>,
    /// MS-DOS time and date of every entry.
    time: u16,
    date: u16,
}

impl Default for ZipWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl ZipWriter {
    pub fn new() -> Self {
        // 1 January 1980, 00:00 (the earliest MS-DOS date): archives of the
        // same content are the same bytes.
        Self { out: Vec::new(), entries: Vec::new(), time: 0, date: (1 << 5) | 1 }
    }

    /// Add `data` as `name` (forward slashes), compressed with Deflate
    /// unless `store` or compressing would not make it smaller.
    pub fn add(&mut self, name: &str, data: &[u8], store: bool) -> Result<(), String> {
        if data.len() > u32::MAX as usize || self.out.len() > u32::MAX as usize {
            return Err("larger than 4 GB".into());
        }
        let crc = crc32(data);
        let deflated = if store {
            None
        } else {
            let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::new(9));
            e.write_all(data).map_err(|e| e.to_string())?;
            Some(e.finish().map_err(|e| e.to_string())?).filter(|d| d.len() < data.len())
        };
        let (method, body): (u16, &[u8]) = match &deflated {
            Some(d) => (8, d),
            None => (0, data),
        };
        let offset = self.out.len() as u32;
        let name_b = name.as_bytes().to_vec();
        let o = &mut self.out;
        o.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        o.extend_from_slice(&20u16.to_le_bytes()); // version needed: 2.0
        o.extend_from_slice(&(1u16 << 11).to_le_bytes()); // UTF-8 names
        o.extend_from_slice(&method.to_le_bytes());
        o.extend_from_slice(&self.time.to_le_bytes());
        o.extend_from_slice(&self.date.to_le_bytes());
        o.extend_from_slice(&crc.to_le_bytes());
        o.extend_from_slice(&(body.len() as u32).to_le_bytes());
        o.extend_from_slice(&(data.len() as u32).to_le_bytes());
        o.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        o.extend_from_slice(&0u16.to_le_bytes());
        o.extend_from_slice(&name_b);
        o.extend_from_slice(body);
        self.entries.push(Written { name: name_b, method, crc, compressed: body.len() as u32, size: data.len() as u32, offset });
        Ok(())
    }

    /// The archive: the entries, the central directory and its end record.
    pub fn finish(mut self) -> Result<Vec<u8>, String> {
        let start = self.out.len();
        if self.entries.len() > 0xFFFF {
            return Err("too many entries".into());
        }
        for e in &self.entries {
            let o = &mut self.out;
            o.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
            o.extend_from_slice(&20u16.to_le_bytes()); // made by: MS-DOS, 2.0
            o.extend_from_slice(&20u16.to_le_bytes());
            o.extend_from_slice(&(1u16 << 11).to_le_bytes());
            o.extend_from_slice(&e.method.to_le_bytes());
            o.extend_from_slice(&self.time.to_le_bytes());
            o.extend_from_slice(&self.date.to_le_bytes());
            o.extend_from_slice(&e.crc.to_le_bytes());
            o.extend_from_slice(&e.compressed.to_le_bytes());
            o.extend_from_slice(&e.size.to_le_bytes());
            o.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
            o.extend_from_slice(&[0; 8]); // extra, comment, disk, internal attributes
            o.extend_from_slice(&0u32.to_le_bytes()); // external attributes
            o.extend_from_slice(&e.offset.to_le_bytes());
            o.extend_from_slice(&e.name);
        }
        let size = self.out.len() - start;
        if self.out.len() > u32::MAX as usize {
            return Err("larger than 4 GB".into());
        }
        let n = self.entries.len() as u16;
        let o = &mut self.out;
        o.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
        o.extend_from_slice(&[0; 4]); // this disk, the disk of the directory
        o.extend_from_slice(&n.to_le_bytes());
        o.extend_from_slice(&n.to_le_bytes());
        o.extend_from_slice(&(size as u32).to_le_bytes());
        o.extend_from_slice(&(start as u32).to_le_bytes());
        o.extend_from_slice(&0u16.to_le_bytes());
        Ok(self.out)
    }
}

#[cfg(test)]
pub(crate) mod read {
    //! A minimal ZIP reader for the tests: from the end record through the
    //! central directory to each local header; data checked by its CRC.
    use std::io::Read;

    fn u16le(d: &[u8], o: usize) -> usize {
        usize::from(u16::from_le_bytes([d[o], d[o + 1]]))
    }
    fn u32le(d: &[u8], o: usize) -> u32 {
        u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]])
    }

    pub(crate) fn entries(d: &[u8]) -> Vec<(String, Vec<u8>)> {
        let eocd = (0..=d.len() - 22).rev().find(|&i| u32le(d, i) == 0x0605_4B50).expect("end record");
        let n = u16le(d, eocd + 10);
        let mut at = u32le(d, eocd + 16) as usize;
        assert_eq!(at + u32le(d, eocd + 12) as usize, eocd, "the directory ends at the end record");
        let mut out = Vec::new();
        for _ in 0..n {
            assert_eq!(u32le(d, at), 0x0201_4B50);
            let method = u16le(d, at + 10);
            let crc = u32le(d, at + 16);
            let (csize, size) = (u32le(d, at + 20) as usize, u32le(d, at + 24) as usize);
            let nl = u16le(d, at + 28);
            let (el, cl) = (u16le(d, at + 30), u16le(d, at + 32));
            let local = u32le(d, at + 42) as usize;
            let name = String::from_utf8(d[at + 46..at + 46 + nl].to_vec()).unwrap();
            assert_eq!(u32le(d, local), 0x0403_4B50);
            assert_eq!(&d[local + 30..local + 30 + nl], name.as_bytes(), "the local header names the same entry");
            let body = local + 30 + nl + u16le(d, local + 28);
            let raw = &d[body..body + csize];
            let data = match method {
                0 => raw.to_vec(),
                8 => {
                    let mut v = Vec::new();
                    flate2::read::DeflateDecoder::new(raw).read_to_end(&mut v).unwrap();
                    v
                }
                m => panic!("method {m}"),
            };
            assert_eq!(data.len(), size);
            assert_eq!(super::crc32(&data), crc, "{name}");
            out.push((name, data));
            at += 46 + nl + el + cl;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_the_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn entries_read_back() {
        let mut z = ZipWriter::new();
        let big: Vec<u8> = "ŠČĆĐŽ čćđšž ".repeat(500).into_bytes();
        z.add("[Content_Types].xml", b"<Types/>", false).unwrap();
        z.add("word/document.xml", &big, false).unwrap();
        z.add("media/a.png", &[1, 2, 3], true).unwrap();
        z.add("đ/č.txt", b"", false).unwrap();
        let data = z.finish().unwrap();
        let e = read::entries(&data);
        assert_eq!(e.len(), 4);
        assert_eq!(e[0].0, "[Content_Types].xml");
        assert_eq!(e[1].1, big);
        assert_eq!(e[2].1, [1, 2, 3]);
        assert_eq!(e[3].0, "đ/č.txt");
        // The large entry was compressed.
        assert!(data.len() < big.len() / 4);
    }
}
