//! How a request and its answer are written on a console's data channel: a header and a body, each
//! behind eight bytes that say what it is and how long.

use flate2::read::ZlibDecoder;
use std::io::Read;

/// The most an answer may be, as sent and when unpacked.
const MAX: usize = 16 * 1024 * 1024;
const FRONT: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    Header = 1,
    Body = 2,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Broken;

/// Requests have a header in JSON and a body in binary, and are not compressed.
pub(crate) fn write(out: &mut Vec<u8>, part: Part, bytes: &[u8]) -> Result<(), Broken> {
    let format = match part {
        Part::Header => 1,
        Part::Body => 3,
    };
    let length = u32::try_from(bytes.len()).map_err(|_| Broken)?;
    out.extend([part as u8, format, 0, 0]);
    out.extend(length.to_be_bytes());
    out.extend(bytes);
    Ok(())
}

/// Puts an answer together from pieces of any size.
#[derive(Default)]
pub(crate) struct Reader {
    arrived: Vec<u8>,
    /// How much has come out already.
    given: usize,
}

impl Reader {
    pub fn add(&mut self, bytes: &[u8]) {
        self.arrived.extend(bytes);
    }

    pub fn take(&mut self) -> Result<Option<(Part, Vec<u8>)>, Broken> {
        let Some((front, rest)) = self.arrived.split_first_chunk::<FRONT>() else {
            return Ok(None);
        };
        let [part, _, compression, _, length @ ..] = *front;
        let part = match part {
            1 => Part::Header,
            2 => Part::Body,
            _ => return Err(Broken),
        };
        let length = usize::try_from(u32::from_be_bytes(length)).map_err(|_| Broken)?;
        let left = MAX - self.given;
        if length > left {
            return Err(Broken);
        }
        let Some(bytes) = rest.get(..length) else {
            return Ok(None);
        };
        let bytes = match compression {
            0 => bytes.to_vec(),
            1 => {
                let mut out = Vec::new();
                let limit = u64::try_from(left + 1).map_err(|_| Broken)?;
                let read = ZlibDecoder::new(bytes).take(limit).read_to_end(&mut out);
                read.ok().filter(|size| *size <= left).ok_or(Broken)?;
                out
            }
            _ => return Err(Broken),
        };
        self.given += bytes.len();
        self.arrived.drain(..FRONT + length);
        Ok(Some((part, bytes)))
    }
}

pub(crate) fn fuzz(bytes: &[u8]) {
    let mut reader = Reader::default();
    for piece in bytes.chunks(7) {
        reader.add(piece);
        while let Ok(Some((_, bytes))) = reader.take() {
            assert!(bytes.len() <= MAX);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    fn packed(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(bytes).unwrap();
        let packed = encoder.finish().unwrap();
        let mut out = vec![2, 3, 1, 0];
        out.extend(u32::try_from(packed.len()).unwrap().to_be_bytes());
        out.extend(packed);
        out
    }

    #[test]
    fn an_answer_may_come_in_pieces_and_compressed() {
        let mut all = Vec::new();
        write(&mut all, Part::Header, b"{\"a\":\"\xC3\xA4\"}").unwrap();
        // The length counts bytes, not characters.
        assert_eq!(all[..8], [1, 1, 0, 0, 0, 0, 0, 10]);
        all.extend(packed(&[9; 5000]));
        for size in [1, 7, 8, 100_000] {
            let mut reader = Reader::default();
            let mut parts = Vec::new();
            for piece in all.chunks(size) {
                reader.add(piece);
                while let Some((part, bytes)) = reader.take().unwrap() {
                    parts.push((part, bytes.len()));
                }
            }
            assert_eq!(parts, [(Part::Header, 10), (Part::Body, 5000)]);
        }
    }

    #[test]
    fn an_answer_cannot_grow_without_a_bound() {
        let take = |bytes: &[u8]| {
            let mut reader = Reader::default();
            reader.add(bytes);
            reader.take()
        };
        assert_eq!(take(&packed(&vec![0; MAX + 1])), Err(Broken));
        assert!(take(&packed(&vec![0; MAX])).is_ok());
        assert_eq!(take(&[2, 3, 0, 0, 1, 0, 0, 1]), Err(Broken));
        assert_eq!(take(&[3, 3, 0, 0, 0, 0, 0, 0]), Err(Broken));
        assert_eq!(take(&[2, 3, 2, 0, 0, 0, 0, 0]), Err(Broken));
        assert_eq!(take(&[2, 3, 1, 0, 0, 0, 0, 1, 9]), Err(Broken));
        // Two that each stay below the limit, but not together.
        let mut reader = Reader::default();
        reader.add(&packed(&vec![0; MAX - 10]));
        reader.add(&packed(&[0; 11]));
        assert!(reader.take().is_ok());
        assert_eq!(reader.take(), Err(Broken));
    }
}
