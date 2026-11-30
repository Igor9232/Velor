use crate::reader::Reader;
use alloc::vec;
use alloc::vec::Vec;

pub(crate) fn decode(data: &[u8]) -> Option<Vec<u8>> {
    let mut reader = Reader::new(data);
    let mut decoded = vec![];

    loop {
        // pdfrust: 2 input bytes give up to 128 output bytes; after a Flate
        // filter that bounds the output only by `MAX_DECODED_LEN` times 64.
        if decoded.len() > crate::filter::MAX_DECODED_LEN {
            return None;
        }

        let length = reader.read_byte()?;

        match length {
            128 => break,
            0..=127 => {
                // PDFBOX-3990, just abort early if stream is invalid.
                let Some(bytes) = reader.read_bytes(length as usize + 1) else {
                    break;
                };

                decoded.extend(bytes);
            }
            _ => {
                let length = 257 - length as usize;
                // pdfrust: without the temporary `Vec` of `repeat`.
                let byte = reader.read_byte()?;
                decoded.resize(decoded.len() + length, byte);
            }
        }
    }

    Some(decoded)
}

#[cfg(test)]
mod tests {
    use crate::filter::run_length::decode;

    #[test]
    fn run_length() {
        let input = vec![4, 10, 11, 12, 13, 14, 253, 3, 128];
        assert_eq!(
            decode(&input).unwrap(),
            vec![10, 11, 12, 13, 14, 3, 3, 3, 3]
        );
    }

    /// pdfrust: a run at the very end and a literal run cut short.
    #[test]
    fn run_length_edges() {
        assert_eq!(decode(&[129, 7, 128]).unwrap(), vec![7; 128]);
        assert_eq!(decode(&[2, 1, 2]).unwrap(), Vec::<u8>::new());
        assert!(decode(&[255]).is_none());
    }
}
