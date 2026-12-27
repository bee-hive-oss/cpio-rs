//! Faithful Rust port of GNU cpio 2.15.
//!
//! This stub handles `--help` and `--version` only. Later commits fill in
//! option parsing and the rest of the tool.

fn program_name() -> String {
    std::env::args()
        .next()
        .unwrap_or_else(|| "cpio".to_string())
}

fn version_text() -> &'static str {
    include_str!("version.txt")
}

fn help_text() -> &'static str {
    include_str!("help.txt")
}

const INPUT_BUFFER_SIZE: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
enum ProbeError {
    NotAnArchive,
    ReadFailed,
}

/// Bounds-checked peek buffer used while probing an unknown archive format.
///
/// A read never asks for more bytes than the unused capacity after the append
/// pointer. The buffer is compacted when the append pointer is at the end and
/// earlier bytes have already been consumed.
struct PeekBuffer {
    buf: Vec<u8>,
    start: usize,
    end: usize,
}

impl PeekBuffer {
    fn new() -> Self {
        Self {
            buf: vec![0; INPUT_BUFFER_SIZE],
            start: 0,
            end: 0,
        }
    }

    fn available(&self) -> usize {
        self.end - self.start
    }

    fn compact(&mut self) {
        if self.start == 0 {
            return;
        }
        self.buf.copy_within(self.start..self.end, 0);
        self.end -= self.start;
        self.start = 0;
    }

    fn fill<R: std::io::Read>(&mut self, reader: &mut R, want: usize) -> Result<(), ProbeError> {
        if self.end == self.buf.len() && self.start > 0 {
            self.compact();
        }
        if self.available() >= want {
            return Ok(());
        }
        let remaining = self.buf.len().saturating_sub(self.end);
        if remaining == 0 {
            return Ok(());
        }
        // Never request more than the remaining capacity, even if `want` or
        // the I/O block size is larger than the space left in the buffer.
        loop {
            if self.available() >= want {
                return Ok(());
            }
            let remaining = self.buf.len().saturating_sub(self.end);
            if remaining == 0 {
                return Ok(());
            }
            let n = reader
                .read(&mut self.buf[self.end..self.end + remaining])
                .map_err(|_| ProbeError::ReadFailed)?;
            if n == 0 {
                return Ok(());
            }
            self.end += n;
        }
    }

    fn peeked(&self) -> &[u8] {
        &self.buf[self.start..self.end]
    }
}

fn looks_like_cpio(bytes: &[u8]) -> bool {
    bytes.starts_with(b"070701")
        || bytes.starts_with(b"070702")
        || bytes.starts_with(b"070707")
        || bytes.starts_with(&[0xc7, 0x71])
        || bytes.starts_with(&[0x71, 0xc7])
}

fn probe_extract<R: std::io::Read>(reader: &mut R) -> Result<(), ProbeError> {
    let mut peek = PeekBuffer::new();
    // Ask for more than the buffer holds, which is the hostile case: the read
    // must still be capped by the remaining capacity.
    peek.fill(reader, INPUT_BUFFER_SIZE * 4)?;
    if looks_like_cpio(peek.peeked()) {
        Ok(())
    } else {
        Err(ProbeError::NotAnArchive)
    }
}

fn extract_mode() -> i32 {
    let mut stdin = std::io::stdin();
    match probe_extract(&mut stdin) {
        Ok(()) => 0,
        Err(_) => {
            eprintln!("cpio: premature end of archive");
            2
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let prog = program_name();
    if args.iter().any(|a| a == "--help") {
        print!("{}", help_text());
        return;
    }
    if args.iter().any(|a| a == "--version") {
        print!("{}", version_text());
        return;
    }
    if args.iter().skip(1).any(|a| a == "-i" || a == "--extract") {
        std::process::exit(extract_mode());
    }

    // Not yet a full implementation. Exit 2 so the official suite records a
    // failure rather than a false pass.
    let name = std::path::Path::new(&prog)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("cpio");
    if args.len() > 1 {
        eprintln!("{name}: Try '{name} --help' for more information.");
        std::process::exit(2);
    }
    std::process::exit(2);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_matches_cpio_2_15() {
        let text = version_text();
        assert!(text.contains("cpio (GNU cpio) 2.15"));
        assert!(text.contains("Phil Nelson"));
    }

    #[test]
    fn help_lists_expected_flags_and_bug_address() {
        let body = help_text();
        assert!(body.contains("--create"));
        assert!(body.contains("bug-cpio@gnu.org"));
    }

    struct ShortPipe {
        data: Vec<u8>,
        pos: usize,
        chunk: usize,
    }

    impl std::io::Read for ShortPipe {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.pos >= self.data.len() || buf.is_empty() {
                return Ok(0);
            }
            let n = self.chunk.min(buf.len()).min(self.data.len() - self.pos);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    #[test]
    fn short_non_archive_pipe_errors_without_overflow() {
        let mut pipe = ShortPipe {
            data: b"not-an-archive".to_vec(),
            pos: 0,
            chunk: 3,
        };
        let err = probe_extract(&mut pipe).expect_err("short non-archive input");
        assert_eq!(err, ProbeError::NotAnArchive);
    }

    #[test]
    fn peek_never_reads_past_remaining_capacity() {
        let mut peek = PeekBuffer::new();
        let mut pipe = ShortPipe {
            data: vec![b'x'; INPUT_BUFFER_SIZE + 64],
            pos: 0,
            chunk: INPUT_BUFFER_SIZE + 64,
        };
        peek.fill(&mut pipe, INPUT_BUFFER_SIZE * 8).unwrap();
        assert!(peek.end <= peek.buf.len());
        assert_eq!(peek.buf.len(), INPUT_BUFFER_SIZE);
        assert_eq!(peek.peeked().len(), INPUT_BUFFER_SIZE);
    }

    #[test]
    fn empty_extract_input_is_an_archive_error() {
        let mut pipe = ShortPipe {
            data: Vec::new(),
            pos: 0,
            chunk: 1,
        };
        assert_eq!(probe_extract(&mut pipe), Err(ProbeError::NotAnArchive));
    }
}
