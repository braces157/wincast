use std::io::{self, BufRead, Read};

pub(super) enum BoundedLine {
    Line { bytes: Vec<u8>, wire_len: usize },
    TooLong,
    Eof,
}

// Read one extra byte to distinguish a full line followed by LF from overflow.
// The caller decides whether to drain the remainder or abandon the stream.
pub(super) fn read_bounded_line(reader: &mut impl BufRead, max: usize) -> io::Result<BoundedLine> {
    let mut bytes = Vec::new();
    let wire_len = reader.take(max as u64 + 1).read_until(b'\n', &mut bytes)?;
    if wire_len == 0 {
        return Ok(BoundedLine::Eof);
    }
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    } else if bytes.len() > max {
        return Ok(BoundedLine::TooLong);
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    Ok(BoundedLine::Line { bytes, wire_len })
}
