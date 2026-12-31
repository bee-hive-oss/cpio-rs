//! Faithful Rust port of GNU cpio 2.15.
//!
//! This stub handles `--help` and `--version` only. Later commits fill in
//! option parsing and the rest of the tool.

fn program_name() -> String {
    std::env::args_os().next().map_or_else(
        || "cpio".to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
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

fn extract_mode(make_directories: bool) -> i32 {
    let mut stdin = std::io::stdin();
    let mut data = Vec::new();
    if std::io::Read::read_to_end(&mut stdin, &mut data).is_err() {
        eprintln!("cpio: premature end of archive");
        return 2;
    }
    let mut cursor = std::io::Cursor::new(data.as_slice());
    match probe_extract(&mut cursor) {
        Ok(()) => {}
        Err(_) => {
            eprintln!("cpio: premature end of archive");
            return 2;
        }
    }
    let root = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(_) => {
            eprintln!("cpio: Cannot open: No such file or directory");
            return 2;
        }
    };
    match extract_archive(&data, &root, make_directories) {
        Ok(()) => 0,
        Err(_) => {
            eprintln!("cpio: premature end of archive");
            2
        }
    }
}

const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;
const S_IFLNK: u32 = 0o120000;

#[derive(Debug, Clone)]
struct Member {
    name: Vec<u8>,
    mode: u32,
    data: Vec<u8>,
}

#[derive(Debug)]
enum ExtractError {
    BadArchive,
}

fn align4(n: usize) -> usize {
    (4 - (n % 4)) % 4
}

/// End a name at its first NUL, like GNU cpio. Some writers pad the name with
/// several of them to align the file data.
///
/// A name without a NUL at its end is damaged. GNU cpio warns and leaves the
/// member out; here the name becomes empty and `parse_members` drops it.
fn end_at_nul(name: &mut Vec<u8>) {
    if name.last() != Some(&0) {
        eprintln!("cpio: malformed header: file name is not nul-terminated");
        name.clear();
    }
    let end = name.iter().position(|b| *b == 0).unwrap_or(name.len());
    name.truncate(end);
}

/// Read a number with `bits` bits per digit, like GNU cpio: one with a damaged
/// digit ends there with a warning, and reading goes on.
fn parse_number(field: &[u8], bits: u32) -> usize {
    let mut value = 0;
    for &byte in field
        .iter()
        .skip_while(|b| **b == b' ')
        .take_while(|b| **b != 0)
    {
        value <<= bits;
        let Some(digit) = char::from(byte).to_digit(1 << bits) else {
            eprintln!("cpio: Malformed number {}", String::from_utf8_lossy(field));
            break;
        };
        value += digit as usize;
    }
    value
}

/// Position of the next header after damaged data, as in GNU cpio.
fn skip_junk(data: &[u8], pos: usize, magics: &[&[u8]]) -> Result<usize, ExtractError> {
    let junk = (0..data.len() - pos)
        .find(|junk| {
            magics
                .iter()
                .any(|magic| data[pos + junk..].starts_with(magic))
        })
        .ok_or(ExtractError::BadArchive)?;
    eprintln!("cpio: warning: skipped {junk} bytes of junk");
    Ok(pos + junk)
}

/// Warn about a header without a name and return its size. How much of the data
/// after it belongs to the member is unknown, `skip_junk` finds the next header.
fn no_name(header_size: usize) -> usize {
    eprintln!("cpio: malformed header: file name of zero length");
    header_size
}

fn read_newc_members(data: &[u8], members: &mut Vec<Member>) -> Result<(), ExtractError> {
    let mut pos = 0usize;
    loop {
        if pos + 110 > data.len() {
            return Err(ExtractError::BadArchive);
        }
        let header = &data[pos..pos + 110];
        if !(header.starts_with(b"070701") || header.starts_with(b"070702")) {
            pos = skip_junk(data, pos, &[b"070701", b"070702"])?;
            continue;
        }
        let mode = parse_number(&header[14..22], 4) as u32;
        let filesize = parse_number(&header[54..62], 4);
        let namesize = parse_number(&header[94..102], 4);
        if namesize == 0 {
            pos += no_name(110);
            continue;
        }
        let name_start = pos + 110;
        let name_end = name_start.checked_add(namesize).ok_or(ExtractError::BadArchive)?;
        if name_end > data.len() {
            return Err(ExtractError::BadArchive);
        }
        let mut name = data[name_start..name_end].to_vec();
        end_at_nul(&mut name);
        let after_name = name_end + align4(110 + namesize);
        let data_end = after_name.checked_add(filesize).ok_or(ExtractError::BadArchive)?;
        if data_end > data.len() {
            return Err(ExtractError::BadArchive);
        }
        let body = data[after_name..data_end].to_vec();
        pos = data_end + align4(filesize);
        if name == b"TRAILER!!!" {
            break;
        }
        members.push(Member { name, mode, data: body });
        if pos > data.len() {
            return Err(ExtractError::BadArchive);
        }
    }
    Ok(())
}

fn read_odc_members(data: &[u8], members: &mut Vec<Member>) -> Result<(), ExtractError> {
    let mut pos = 0usize;
    loop {
        if pos + 76 > data.len() {
            return Err(ExtractError::BadArchive);
        }
        let header = &data[pos..pos + 76];
        if !header.starts_with(b"070707") {
            pos = skip_junk(data, pos, &[b"070707"])?;
            continue;
        }
        let mode = parse_number(&header[18..24], 3) as u32;
        let namesize = parse_number(&header[59..65], 3);
        let filesize = parse_number(&header[65..76], 3);
        if namesize == 0 {
            pos += no_name(76);
            continue;
        }
        let name_start = pos + 76;
        let name_end = name_start.checked_add(namesize).ok_or(ExtractError::BadArchive)?;
        if name_end > data.len() {
            return Err(ExtractError::BadArchive);
        }
        let mut name = data[name_start..name_end].to_vec();
        end_at_nul(&mut name);
        let data_end = name_end.checked_add(filesize).ok_or(ExtractError::BadArchive)?;
        if data_end > data.len() {
            return Err(ExtractError::BadArchive);
        }
        let body = data[name_end..data_end].to_vec();
        pos = data_end;
        if name == b"TRAILER!!!" {
            break;
        }
        members.push(Member { name, mode, data: body });
    }
    Ok(())
}

fn read_bin_members(
    data: &[u8],
    swap: bool,
    members: &mut Vec<Member>,
) -> Result<(), ExtractError> {
    fn u16_at(bytes: &[u8], swap: bool) -> u16 {
        if swap {
            u16::from_be_bytes([bytes[0], bytes[1]])
        } else {
            u16::from_le_bytes([bytes[0], bytes[1]])
        }
    }
    let mut pos = 0usize;
    loop {
        if pos + 26 > data.len() {
            return Err(ExtractError::BadArchive);
        }
        let header = &data[pos..pos + 26];
        let magic = u16_at(&header[0..2], swap);
        if magic != 0o070707 {
            let magic: &[u8] = if swap { &[0x71, 0xc7] } else { &[0xc7, 0x71] };
            pos = skip_junk(data, pos, &[magic])?;
            continue;
        }
        let mode = u16_at(&header[6..8], swap) as u32;
        let namesize = u16_at(&header[20..22], swap) as usize;
        let filesize = ((u16_at(&header[22..24], swap) as usize) << 16)
            | (u16_at(&header[24..26], swap) as usize);
        if namesize == 0 {
            pos += no_name(26);
            continue;
        }
        let name_start = pos + 26;
        let name_end = name_start.checked_add(namesize).ok_or(ExtractError::BadArchive)?;
        if name_end > data.len() {
            return Err(ExtractError::BadArchive);
        }
        let mut name = data[name_start..name_end].to_vec();
        end_at_nul(&mut name);
        // Binary headers pad the name and the file data to an even length.
        let name_padded = name_end + (namesize % 2);
        let data_end = name_padded.checked_add(filesize).ok_or(ExtractError::BadArchive)?;
        if data_end > data.len() {
            return Err(ExtractError::BadArchive);
        }
        let body = data[name_padded..data_end].to_vec();
        pos = data_end + (filesize % 2);
        if name == b"TRAILER!!!" {
            break;
        }
        members.push(Member { name, mode, data: body });
    }
    Ok(())
}

/// Append all members to `members`. After an error it holds those before the damage.
fn parse_members(data: &[u8], members: &mut Vec<Member>) -> Result<(), ExtractError> {
    let parsed = if data.starts_with(b"070701") || data.starts_with(b"070702") {
        read_newc_members(data, members)
    } else if data.starts_with(b"070707") {
        read_odc_members(data, members)
    } else if data.starts_with(&[0xc7, 0x71]) {
        read_bin_members(data, false, members)
    } else if data.starts_with(&[0x71, 0xc7]) {
        read_bin_members(data, true, members)
    } else {
        Err(ExtractError::BadArchive)
    };
    members.retain(|member| !member.name.is_empty());
    parsed
}

fn safe_relative(name: &[u8]) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Component, Path};
    let path = Path::new(std::ffi::OsStr::from_bytes(name));
    let mut out = std::path::PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir | Component::CurDir => continue,
            Component::ParentDir => return None,
            Component::Normal(part) => out.push(part),
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn is_symlink(path: &std::path::Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
}

/// True when any parent component of `rel` is a symlink already on disk.
fn parent_chain_has_symlink(root: &std::path::Path, rel: &std::path::Path) -> bool {
    let components: Vec<_> = rel.components().collect();
    if components.len() <= 1 {
        return false;
    }
    let mut current = root.to_path_buf();
    for component in &components[..components.len() - 1] {
        current.push(component.as_os_str());
        if is_symlink(&current) {
            return true;
        }
    }
    false
}

fn create_parent_dirs(root: &std::path::Path, rel: &std::path::Path) -> std::io::Result<()> {
    let Some(parent) = rel.parent() else {
        return Ok(());
    };
    if parent.as_os_str().is_empty() {
        return Ok(());
    }
    let mut current = root.to_path_buf();
    for component in parent.components() {
        current.push(component.as_os_str());
        if is_symlink(&current) {
            return Err(std::io::Error::other("refusing to follow a symlink"));
        }
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return Err(std::io::Error::other("parent is not a directory"));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&current)?;
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn remove_if_symlink_or_file(path: &std::path::Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || meta.is_file() => std::fs::remove_file(path),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn extract_directory(
    root: &std::path::Path,
    rel: &std::path::Path,
    make_directories: bool,
) -> std::io::Result<()> {
    if parent_chain_has_symlink(root, rel) {
        return Err(std::io::Error::other("refusing to follow a symlink"));
    }
    if make_directories {
        create_parent_dirs(root, rel)?;
    }
    let dest = root.join(rel);
    if is_symlink(&dest) {
        std::fs::remove_file(&dest)?;
    }
    match std::fs::create_dir(&dest) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && dest.is_dir() => Ok(()),
        Err(err) => Err(err),
    }
}

fn extract_regular(
    root: &std::path::Path,
    rel: &std::path::Path,
    body: &[u8],
    make_directories: bool,
) -> std::io::Result<()> {
    if parent_chain_has_symlink(root, rel) {
        return Err(std::io::Error::other("refusing to follow a symlink"));
    }
    if make_directories {
        create_parent_dirs(root, rel)?;
    }
    let dest = root.join(rel);
    // Replace a symlink at the destination itself instead of writing through it.
    if is_symlink(&dest) {
        std::fs::remove_file(&dest)?;
    }
    std::fs::write(&dest, body)
}

fn install_deferred_symlink(
    root: &std::path::Path,
    rel: &std::path::Path,
    target: &[u8],
    make_directories: bool,
) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    if parent_chain_has_symlink(root, rel) {
        return Err(std::io::Error::other("refusing to follow a symlink"));
    }
    // Issue #2 records symlinks and creates them only after every regular file
    // and directory. With -d, create the missing parent chain before the link.
    if make_directories {
        create_parent_dirs(root, rel)?;
    }
    let dest = root.join(rel);
    if let Ok(meta) = std::fs::symlink_metadata(&dest) {
        if meta.is_dir() && !meta.file_type().is_symlink() {
            // A later entry created this path as a real directory. Leave it.
            return Ok(());
        }
        remove_if_symlink_or_file(&dest)?;
    }
    let target = std::ffi::OsStr::from_bytes(target);
    std::os::unix::fs::symlink(target, &dest)
}

fn extract_archive(
    data: &[u8],
    root: &std::path::Path,
    make_directories: bool,
) -> Result<(), ExtractError> {
    // A damaged archive still gives its intact members. The error comes at the end.
    let mut members = Vec::new();
    let parsed = parse_members(data, &mut members);
    let mut deferred = Vec::new();
    for member in &members {
        let Some(rel) = safe_relative(&member.name) else {
            continue;
        };
        let kind = member.mode & S_IFMT;
        if kind == S_IFLNK {
            deferred.push((rel, member.data.clone()));
            continue;
        }
        let result = if kind == S_IFDIR {
            extract_directory(root, &rel, make_directories)
        } else if kind == S_IFREG {
            extract_regular(root, &rel, &member.data, make_directories)
        } else {
            Ok(())
        };
        let _ = result;
    }
    for (rel, target) in deferred {
        let _ = install_deferred_symlink(root, &rel, &target, make_directories);
    }
    parsed
}

/// True for copy-in with nothing but options that keep it a plain extraction.
///
/// Everything else (`-t`, `-F FILE`, a pattern, ...) is not supported yet and
/// must end in exit status 2, not in an extraction nobody asked for.
fn wants_extract(args: &[String]) -> bool {
    let mut extract = false;
    let mut args = args.iter().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--extract" => extract = true,
            "--format" if args.next().is_some_and(|format| format == "newc") => {}
            // The format is detected, a leading "/" is always removed, no block
            // count is printed, and owners are never restored.
            "--make-directories" | "--preserve-modification-time" | "--unconditional"
            | "--verbose" | "--quiet" | "--no-absolute-filenames" | "--format=newc"
            | "--no-preserve-owner" => {}
            _ => {
                let Some(flags) = arg.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
                    return false;
                };
                let (flags, format) = match flags.split_once('H') {
                    Some((flags, "")) => (flags, args.next().map(String::as_str)),
                    Some((flags, format)) => (flags, Some(format)),
                    None => (flags, Some("newc")),
                };
                if format != Some("newc") || !flags.chars().all(|c| "Bdimuv".contains(c)) {
                    return false;
                }
                extract |= flags.contains('i');
            }
        }
    }
    extract
}

fn wants_make_directories(args: &[String]) -> bool {
    args.iter().skip(1).any(|arg| {
        arg == "--make-directories"
            || (arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains('d'))
    })
}

/// True when `option` is given before a `--`. After it every argument is a file name.
fn given(args: &[String], option: &str) -> bool {
    args.iter().take_while(|a| *a != "--").any(|a| a == option)
}

/// Print a text and return the exit status. `print!` would panic on a full
/// device or a closed pipe.
fn print_text(mut out: impl std::io::Write, text: &str) -> i32 {
    if let Err(err) = out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        let reason = err.to_string();
        let reason = reason.split(" (os error").next().unwrap_or_default();
        eprintln!("cpio: stdout: write error: {reason}");
        return 2;
    }
    0
}

fn main() {
    // Arguments are only compared with option names, so replaced bytes are harmless.
    let args: Vec<String> = std::env::args_os()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let prog = program_name();
    if given(&args, "--help") {
        std::process::exit(print_text(std::io::stdout(), help_text()));
    }
    if given(&args, "--version") {
        std::process::exit(print_text(std::io::stdout(), version_text()));
    }
    if wants_extract(&args) {
        std::process::exit(extract_mode(wants_make_directories(&args)));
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

    #[test]
    fn options_end_at_two_dashes() {
        let help = |line: &str| {
            let args: Vec<String> = line.split(' ').map(str::to_string).collect();
            given(&args, "--help")
        };
        assert!(help("x -c --help"));
        assert!(!help("x -c -- --help"));
    }

    #[test]
    fn a_failed_write_is_an_exit_status() {
        assert_eq!(print_text(Vec::new(), "text"), 0);
        // A slice that is too short stands for a full device.
        assert_eq!(print_text([0u8; 2].as_mut_slice(), "text"), 2);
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

    fn newc_header(mode: u32, filesize: u32, namesize: u32) -> Vec<u8> {
        let mut header = Vec::new();
        header.extend_from_slice(b"070701");
        for value in [
            0, mode, 0, 0, 1, 0, filesize, 0, 0, 0, 0, namesize, 0,
        ] {
            header.extend_from_slice(format!("{value:08x}").as_bytes());
        }
        assert_eq!(header.len(), 110);
        header
    }

    fn push_newc(archive: &mut Vec<u8>, name: &str, mode: u32, body: &[u8]) {
        let mut name_bytes = name.as_bytes().to_vec();
        name_bytes.push(0);
        let namesize = name_bytes.len() as u32;
        archive.extend_from_slice(&newc_header(mode, body.len() as u32, namesize));
        archive.extend_from_slice(&name_bytes);
        let name_pad = align4(110 + name_bytes.len());
        archive.extend(std::iter::repeat_n(0, name_pad));
        archive.extend_from_slice(body);
        let data_pad = align4(body.len());
        archive.extend(std::iter::repeat_n(0, data_pad));
    }

    fn finish_newc(archive: &mut Vec<u8>) {
        push_newc(archive, "TRAILER!!!", 0, b"");
    }

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cpio-rs-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn only_a_plain_extraction_extracts() {
        let wants = |line: &str| {
            let args: Vec<String> = line.split(' ').map(str::to_string).collect();
            wants_extract(&args)
        };
        for line in [
            "cpio -i",
            "cpio -idmv",
            "cpio -d -i",
            "cpio --extract --unconditional",
            "cpio -idm --quiet",
            "cpio -id -H newc",
            "cpio -idHnewc",
            "cpio -idmB --no-preserve-owner --format newc",
            "cpio -i --format=newc --no-absolute-filenames",
        ] {
            assert!(wants(line), "{line}");
        }
        for line in [
            "cpio -it",
            "cpio -i --list",
            "cpio -i -t",
            "cpio -i *.txt",
            "cpio -iF a.cpio",
            "cpio -i --no-such-option",
            "cpio -o -Hbin",
            "cpio -i -H odc",
            "cpio -i -H",
            "cpio -i --format",
            "cpio -i --format odc",
            "cpio -d",
            "cpio -i -",
        ] {
            assert!(!wants(line), "{line}");
        }
    }

    #[test]
    fn planted_symlink_does_not_redirect_later_entry() {
        let base = temp_dir("defer-symlink");
        let dest = base.join("dest");
        let outside = base.join("outside");
        std::fs::create_dir(&dest).unwrap();
        std::fs::create_dir(&outside).unwrap();

        let mut archive = Vec::new();
        // Symlink points at the sibling directory outside the destination.
        push_newc(&mut archive, "link", S_IFLNK | 0o777, b"../outside");
        push_newc(
            &mut archive,
            "link/pwned",
            S_IFREG | 0o644,
            b"escaped",
        );
        finish_newc(&mut archive);

        extract_archive(&archive, &dest, true).unwrap();

        assert!(
            !outside.join("pwned").exists(),
            "later entry was written through the planted symlink"
        );
        let escaped = std::fs::read(outside.join("pwned")).unwrap_or_default();
        assert_ne!(escaped, b"escaped");
        // The planted link itself is installed only after other entries, and
        // must not have been used as a parent while those entries were written.
        let link = dest.join("link");
        if link.exists() || is_symlink(&link) {
            let meta = std::fs::symlink_metadata(&link).unwrap();
            assert!(
                meta.file_type().is_symlink() || meta.is_dir(),
                "link path should be the deferred symlink or a real directory"
            );
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn intact_members_of_a_damaged_archive_are_extracted() {
        let dest = temp_dir("damaged");
        let mut archive = Vec::new();
        push_newc(&mut archive, "a", S_IFREG | 0o644, b"1");
        archive.extend_from_slice(b"JUNK");
        push_newc(&mut archive, "b", S_IFREG | 0o644, b"2");
        let intact = archive.len();
        push_newc(&mut archive, "c", S_IFREG | 0o644, b"3");
        assert!(extract_archive(&archive[..intact + 50], &dest, false).is_err());
        assert_eq!(std::fs::read(dest.join("a")).unwrap(), b"1");
        assert_eq!(std::fs::read(dest.join("b")).unwrap(), b"2");
        assert!(!dest.join("c").exists());
        finish_newc(&mut archive);
        assert!(extract_archive(&archive, &dest, false).is_ok());
        assert_eq!(std::fs::read(dest.join("c")).unwrap(), b"3");
        let _ = std::fs::remove_dir_all(&dest);
    }

    /// Names of the members of an archive that is read to its end.
    fn names_in(archive: &[u8]) -> Vec<Vec<u8>> {
        let mut members = Vec::new();
        assert!(parse_members(archive, &mut members).is_ok());
        members.into_iter().map(|member| member.name).collect()
    }

    #[test]
    fn a_damaged_number_does_not_cost_the_other_members() {
        let mut archive = Vec::new();
        push_newc(&mut archive, "a", S_IFREG | 0o644, b"1");
        let second = archive.len();
        push_newc(&mut archive, "b", S_IFREG | 0o644, b"2");
        push_newc(&mut archive, "c", S_IFREG | 0o644, b"3");
        finish_newc(&mut archive);
        // The last digit of the mode.
        archive[second + 21] = 0xff;
        assert_eq!(names_in(&archive), [b"a", b"b", b"c"]);
        // The size of the name becomes zero.
        archive[second + 101] = b'0';
        assert_eq!(names_in(&archive), [b"a", b"c"]);

        assert_eq!(parse_number(b" 1f", 4), 0x1f);
        assert_eq!(parse_number(b"17\x007", 3), 0o17);
        assert_eq!(parse_number(b"1x7", 3), 0o10);
    }

    #[test]
    fn junk_in_a_binary_archive_is_skipped() {
        for swap in [false, true] {
            let mut archive = Vec::new();
            for (name, body) in [("a\0", "1\0"), ("b\0", "2\0"), ("TRAILER!!!\0\0", "")] {
                let name_size = name.trim_end_matches('\0').len() as u16 + 1;
                let mode = (S_IFREG | 0o644) as u16;
                let size = body.trim_end_matches('\0').len() as u16;
                for value in [0o070707, 0, 0, mode, 0, 0, 1, 0, 0, 0, name_size, 0, size] {
                    archive.extend(if swap {
                        value.to_be_bytes()
                    } else {
                        value.to_le_bytes()
                    });
                }
                archive.extend(name.as_bytes());
                archive.extend(body.as_bytes());
                if name == "a\0" {
                    archive.extend(b"JUNK!");
                }
            }
            assert_eq!(names_in(&archive), [b"a", b"b"]);
        }
    }

    #[test]
    fn a_member_with_a_damaged_name_is_left_out() {
        let dest = temp_dir("damaged-name");
        let mut archive = Vec::new();
        push_newc(&mut archive, "a", S_IFREG | 0o644, b"1");
        let name_end = archive.len() + 110 + 1;
        push_newc(&mut archive, "b", S_IFREG | 0o644, b"2");
        push_newc(&mut archive, "c", S_IFREG | 0o644, b"3");
        finish_newc(&mut archive);
        assert_eq!(archive[name_end], 0);
        archive[name_end] = b'@';
        assert!(extract_archive(&archive, &dest, false).is_ok());
        let mut names: Vec<_> =
            std::fs::read_dir(&dest).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, ["a", "c"]);
        let _ = std::fs::remove_dir_all(&dest);
    }

    #[test]
    fn deferred_symlink_is_created_after_regular_files() {
        let dest = temp_dir("defer-order");
        let mut archive = Vec::new();
        push_newc(&mut archive, "note.txt", S_IFREG | 0o644, b"hello");
        push_newc(&mut archive, "alias", S_IFLNK | 0o777, b"note.txt");
        finish_newc(&mut archive);

        extract_archive(&archive, &dest, false).unwrap();

        assert_eq!(std::fs::read(dest.join("note.txt")).unwrap(), b"hello");
        let meta = std::fs::symlink_metadata(dest.join("alias")).unwrap();
        assert!(meta.file_type().is_symlink());
        assert_eq!(
            std::fs::read_link(dest.join("alias")).unwrap(),
            std::path::Path::new("note.txt")
        );
        let _ = std::fs::remove_dir_all(&dest);
    }

    #[test]
    fn names_end_at_the_first_nul() {
        for (stored, name) in [
            (&b"a\0"[..], &b"a"[..]),
            (b"TRAILER!!!\0\0\0", b"TRAILER!!!"),
            (b"a\0b\0", b"a"),
            (b"a", b""),
        ] {
            let mut bytes = stored.to_vec();
            end_at_nul(&mut bytes);
            assert_eq!(bytes, name);
        }
    }

    #[test]
    fn make_directories_creates_parents_for_nested_symlink() {
        let dest = temp_dir("symlink-parents");
        let mut archive = Vec::new();
        push_newc(
            &mut archive,
            "usr/lib/libexpat.so.1",
            S_IFLNK | 0o777,
            b"libexpat.so.1.6.0",
        );
        finish_newc(&mut archive);

        extract_archive(&archive, &dest, true).unwrap();

        assert!(dest.join("usr").is_dir());
        assert!(dest.join("usr/lib").is_dir());
        let link = dest.join("usr/lib/libexpat.so.1");
        let meta = std::fs::symlink_metadata(&link).unwrap();
        assert!(meta.file_type().is_symlink());
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            std::path::Path::new("libexpat.so.1.6.0")
        );
        let _ = std::fs::remove_dir_all(&dest);
    }

    #[test]
    fn nested_symlink_without_make_directories_does_not_create_parents() {
        let dest = temp_dir("symlink-no-parents");
        let mut archive = Vec::new();
        push_newc(
            &mut archive,
            "usr/lib/libexpat.so.1",
            S_IFLNK | 0o777,
            b"libexpat.so.1.6.0",
        );
        finish_newc(&mut archive);

        extract_archive(&archive, &dest, false).unwrap();

        assert!(!dest.join("usr").exists());
        assert!(!dest.join("usr/lib/libexpat.so.1").exists());
        let _ = std::fs::remove_dir_all(&dest);
    }
}
