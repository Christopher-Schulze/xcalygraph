//! Index file container: 64-byte header with magic, format version, kind and XXH3-64 checksum,
//! a section table and 64-byte aligned sections (`docs/spec.md` section 9).

use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;

use memmap2::Mmap;
use xxhash_rust::xxh3::{Xxh3, xxh3_64};

pub const MAGIC: [u8; 8] = *b"XCALYGR\x00";
/// Bumped on every incompatible change of any index file layout.
pub const FORMAT_VERSION: u32 = 30;
const HEADER_LEN: usize = 64;
const ALIGN: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Kind {
    Meta = 1,
    Files = 2,
    Facts = 3,
    Git = 5,
    Image = 6,
}

#[derive(Debug)]
pub enum OpenError {
    Missing,
    /// Wrong magic, version, kind, length or checksum: the file must be rebuilt.
    Invalid(&'static str),
    Io(io::Error),
}

impl fmt::Display for OpenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => formatter.write_str("index file missing"),
            Self::Invalid(reason) => write!(formatter, "index file invalid: {reason}"),
            Self::Io(error) => write!(formatter, "index file unreadable: {error}"),
        }
    }
}

/// Serializes sections into one container image.
pub fn build(kind: Kind, sections: &[&[u8]]) -> Vec<u8> {
    let table_len = align(sections.len() * 16);
    let mut offset = HEADER_LEN + table_len;
    let mut table = Vec::with_capacity(table_len);
    for section in sections {
        table.extend_from_slice(&(offset as u64).to_le_bytes());
        table.extend_from_slice(&(section.len() as u64).to_le_bytes());
        offset = align(offset + section.len());
    }
    table.resize(table_len, 0);
    let mut image = Vec::with_capacity(offset);
    image.resize(HEADER_LEN, 0);
    image.extend_from_slice(&table);
    for section in sections {
        image.extend_from_slice(section);
        image.resize(align(image.len()), 0);
    }
    let checksum = xxh3_64(&image[HEADER_LEN..]);
    let payload_len = (image.len() - HEADER_LEN) as u64;
    image[0..8].copy_from_slice(&MAGIC);
    image[8..12].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    image[12..16].copy_from_slice(&(kind as u32).to_le_bytes());
    image[16..20].copy_from_slice(&(sections.len() as u32).to_le_bytes());
    image[24..32].copy_from_slice(&payload_len.to_le_bytes());
    image[32..40].copy_from_slice(&checksum.to_le_bytes());
    image
}

/// Writes the image atomically (new exclusive temp file in the same directory, then rename),
/// without fsync.
/// An existing byte-identical image is left untouched. Returns bytes written.
pub fn write(path: &Path, image: &[u8]) -> io::Result<u64> {
    if same_image(path, image) {
        return Ok(0);
    }
    crate::infra::file_access::replace_with(path, image, 0o644)?;
    Ok(image.len() as u64)
}

/// Streams a large image: the same bytes as [`build`] plus [`write`] without a second copy of the
/// sections in memory. An existing byte-identical image is left untouched.
pub fn write_sections(path: &Path, kind: Kind, sections: &[&[u8]]) -> io::Result<u64> {
    let table_len = align(sections.len() * 16);
    let mut offset = HEADER_LEN + table_len;
    let mut table = Vec::with_capacity(table_len);
    for section in sections {
        table.extend_from_slice(&(offset as u64).to_le_bytes());
        table.extend_from_slice(&(section.len() as u64).to_le_bytes());
        offset = align(offset + section.len());
    }
    table.resize(table_len, 0);
    let padding = [0u8; ALIGN];
    let mut parts: Vec<&[u8]> = Vec::with_capacity(sections.len() * 2 + 1);
    parts.push(&table);
    let mut end = HEADER_LEN + table_len;
    for section in sections {
        parts.push(section);
        end += section.len();
        parts.push(&padding[..align(end) - end]);
        end = align(end);
    }
    let mut checksum = Xxh3::new();
    for part in &parts {
        checksum.update(part);
    }
    let mut header = [0u8; HEADER_LEN];
    header[0..8].copy_from_slice(&MAGIC);
    header[8..12].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    header[12..16].copy_from_slice(&(kind as u32).to_le_bytes());
    header[16..20].copy_from_slice(&(sections.len() as u32).to_le_bytes());
    header[24..32].copy_from_slice(&((end - HEADER_LEN) as u64).to_le_bytes());
    header[32..40].copy_from_slice(&checksum.digest().to_le_bytes());
    parts.insert(0, &header);
    if same_parts(path, &parts, end as u64) {
        return Ok(0);
    }
    crate::infra::file_access::replace_with_parts(path, &parts, 0o644)?;
    Ok(end as u64)
}

/// Clones `src` to the nonexistent `dst` sharing unchanged blocks where the
/// filesystem supports it (macOS `clonefile`, Linux `FICLONE`).
fn clone_file(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        unsafe extern "C" {
            fn clonefile(
                src: *const std::os::raw::c_char,
                dst: *const std::os::raw::c_char,
                flags: u32,
            ) -> i32;
        }
        let src = CString::new(src.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path"))?;
        let dst = CString::new(dst.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path"))?;
        if unsafe { clonefile(src.as_ptr(), dst.as_ptr(), 0) } == 0 {
            return Ok(());
        }
        Err(io::Error::last_os_error())
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        unsafe extern "C" {
            fn ioctl(fd: i32, request: u64, ...) -> i32;
        }
        const FICLONE: u64 = 0x4004_9409;
        let source = File::open(src)?;
        let target = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dst)?;
        if unsafe { ioctl(target.as_raw_fd(), FICLONE, source.as_raw_fd()) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        drop(target);
        let _ = std::fs::remove_file(dst);
        return Err(error);
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (src, dst);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "file cloning unsupported",
        ))
    }
}

/// Unused temporary name beside `path`, mirroring `file_access::create_beside`.
fn unused_temp_name(path: &Path) -> io::Result<std::path::PathBuf> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::other("target path without name"))?;
    let pid = std::process::id();
    for attempt in 0..64 {
        let temp = path.with_file_name(format!(".{name}.tmp.{pid}.{attempt}"));
        if std::fs::symlink_metadata(&temp).is_err() {
            return Ok(temp);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no unused temporary name",
    ))
}

/// Writes `sections` over the image at `path` by cloning it and patching only the
/// changed sections (same-length ones in place, others appended with the table
/// updated), then renaming the clone over `path`. Returns logical bytes written.
/// An existing byte-identical image is left untouched. Fails whenever no valid
/// image of this kind is present or cloning is unavailable; the caller then
/// rewrites the whole image with [`write_sections`].
pub fn patch_sections(path: &Path, kind: Kind, sections: &[&[u8]]) -> io::Result<u64> {
    let existing = Container::open(path, kind)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    if existing.section_count() != sections.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "section count changed",
        ));
    }
    if sections
        .iter()
        .enumerate()
        .all(|(index, section)| existing.section(index) == *section)
    {
        return Ok(0);
    }
    let temp = unused_temp_name(path)?;
    let result = clone_file(path, &temp).and_then(|()| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o644));
        }
        patch_clone(&existing, &temp, sections)
    });
    match result {
        Ok(bytes) => {
            std::fs::rename(&temp, path)?;
            Ok(bytes)
        }
        Err(error) => {
            let _ = std::fs::remove_file(&temp);
            Err(error)
        }
    }
}

fn patch_clone(existing: &Container, temp: &Path, sections: &[&[u8]]) -> io::Result<u64> {
    use std::os::unix::fs::FileExt;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(temp)?;
    let mut written: u64 = 0;
    let mut end = file.metadata()?.len() as usize;
    let padding = [0u8; ALIGN];
    for (index, section) in sections.iter().enumerate() {
        let range = existing.section_range(index);
        if existing.section(index) == *section {
            continue;
        }
        if section.len() == range.end - range.start {
            file.write_all_at(section, range.start as u64)?;
            written += section.len() as u64;
        } else {
            let offset = align(end);
            if offset > end {
                file.write_all_at(&padding[..offset - end], end as u64)?;
                written += (offset - end) as u64;
            }
            file.write_all_at(section, offset as u64)?;
            written += section.len() as u64;
            end = offset + section.len();
            let mut entry = [0u8; 16];
            entry[..8].copy_from_slice(&(offset as u64).to_le_bytes());
            entry[8..].copy_from_slice(&(section.len() as u64).to_le_bytes());
            file.write_all_at(&entry, (HEADER_LEN + index * 16) as u64)?;
            written += 16;
        }
    }
    file.set_len(align(end) as u64)?;
    let mut checksum = Xxh3::new();
    file.seek(SeekFrom::Start(HEADER_LEN as u64))?;
    let mut buffer = [0u8; 64 * 1024];
    let mut remaining = align(end) - HEADER_LEN;
    while remaining > 0 {
        let take = remaining.min(buffer.len());
        let read = file.read(&mut buffer[..take])?;
        if read == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "clone"));
        }
        checksum.update(&buffer[..read]);
        remaining -= read;
    }
    let mut header = [0u8; 16];
    header[..8].copy_from_slice(&((align(end) - HEADER_LEN) as u64).to_le_bytes());
    header[8..].copy_from_slice(&checksum.digest().to_le_bytes());
    file.write_all_at(&header, 24)?;
    written += 16;
    Ok(written)
}

fn same_parts(path: &Path, parts: &[&[u8]], length: u64) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    if file.metadata().map(|meta| meta.len()).ok() != Some(length) {
        return false;
    }
    const CHUNK: usize = 64 * 1024;
    let mut buffer = [0u8; CHUNK];
    for expected in parts.iter().flat_map(|part| part.chunks(CHUNK)) {
        let actual = &mut buffer[..expected.len()];
        if file.read_exact(actual).is_err() || actual != expected {
            return false;
        }
    }
    true
}

fn same_image(path: &Path, image: &[u8]) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut header = [0u8; HEADER_LEN];
    if file.read_exact(&mut header).is_err() {
        return false;
    }
    if image.get(..HEADER_LEN) != Some(header.as_slice())
        || file.metadata().map(|meta| meta.len()).ok() != Some(image.len() as u64)
    {
        return false;
    }
    let mut buffer = [0u8; 64 * 1024];
    for expected in image[HEADER_LEN..].chunks(buffer.len()) {
        let actual = &mut buffer[..expected.len()];
        if file.read_exact(actual).is_err() || actual != expected {
            return false;
        }
    }
    true
}

/// True when the file starts with a header of this format version and kind whose recorded
/// length matches the file size.
pub fn header_matches(path: &Path, kind: Kind) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut header = [0u8; HEADER_LEN];
    if file.read_exact(&mut header).is_err() {
        return false;
    }
    let mut length = [0u8; 8];
    length.copy_from_slice(&header[24..32]);
    header[0..8] == MAGIC
        && header[8..12] == FORMAT_VERSION.to_le_bytes()
        && header[12..16] == (kind as u32).to_le_bytes()
        && file.metadata().is_ok_and(|meta| {
            u64::from_le_bytes(length).checked_add(HEADER_LEN as u64) == Some(meta.len())
        })
}

/// A validated, memory-mapped container.
pub struct Container {
    map: Mmap,
    sections: Vec<Range<usize>>,
    kind: Kind,
}

impl Container {
    pub fn open(path: &Path, kind: Kind) -> Result<Self, OpenError> {
        Self::open_version(path, kind, FORMAT_VERSION)
    }

    /// Opens a known container envelope at a specified version, for safe legacy-index cleanup.
    pub fn open_version(path: &Path, kind: Kind, version: u32) -> Result<Self, OpenError> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(OpenError::Missing);
            }
            Err(error) => return Err(OpenError::Io(error)),
        };
        // SAFETY: index files are never modified in place; writers replace them by rename, so the
        // mapped inode stays immutable for the lifetime of this mapping.
        let map = unsafe { Mmap::map(&file) }.map_err(OpenError::Io)?;
        let sections = validate(&map, kind, version)?;
        Ok(Self {
            map,
            sections,
            kind,
        })
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn section_count(&self) -> usize {
        self.sections.len()
    }

    pub fn section_range(&self, index: usize) -> Range<usize> {
        self.sections.get(index).cloned().unwrap_or_default()
    }

    /// Bytes of section `index`; empty when absent.
    pub fn section(&self, index: usize) -> &[u8] {
        self.sections
            .get(index)
            .and_then(|range| self.map.get(range.clone()))
            .unwrap_or_default()
    }
}

fn validate(bytes: &[u8], kind: Kind, version: u32) -> Result<Vec<Range<usize>>, OpenError> {
    let read_u32 =
        |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    let read_u64 = |at: usize| {
        let mut buffer = [0u8; 8];
        buffer.copy_from_slice(&bytes[at..at + 8]);
        u64::from_le_bytes(buffer)
    };
    if bytes.len() < HEADER_LEN {
        return Err(OpenError::Invalid("truncated header"));
    }
    if bytes[0..8] != MAGIC {
        return Err(OpenError::Invalid("magic"));
    }
    if read_u32(8) != version {
        return Err(OpenError::Invalid("format version"));
    }
    if read_u32(12) != kind as u32 {
        return Err(OpenError::Invalid("kind"));
    }
    let count = read_u32(16) as usize;
    if read_u64(24) != (bytes.len() - HEADER_LEN) as u64 {
        return Err(OpenError::Invalid("length"));
    }
    if read_u64(32) != xxh3_64(&bytes[HEADER_LEN..]) {
        return Err(OpenError::Invalid("checksum"));
    }
    if HEADER_LEN + count * 16 > bytes.len() {
        return Err(OpenError::Invalid("section table"));
    }
    (0..count)
        .map(|index| {
            let entry = HEADER_LEN + index * 16;
            let start =
                usize::try_from(read_u64(entry)).map_err(|_| OpenError::Invalid("offset"))?;
            let len =
                usize::try_from(read_u64(entry + 8)).map_err(|_| OpenError::Invalid("length"))?;
            let end = start
                .checked_add(len)
                .ok_or(OpenError::Invalid("section bounds"))?;
            if end > bytes.len() || start % ALIGN != 0 {
                return Err(OpenError::Invalid("section bounds"));
            }
            Ok(start..end)
        })
        .collect()
}

const fn align(value: usize) -> usize {
    value.div_ceil(ALIGN) * ALIGN
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::testdir::TestDir;
    use std::fs;

    #[test]
    fn sections_round_trip_aligned() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("container")?;
        let path = dir.path().join("files");
        let image = build(Kind::Files, &[b"abc", b"", &[7u8; 100]]);
        assert_eq!(write(&path, &image)?, image.len() as u64);
        let container = Container::open(&path, Kind::Files).map_err(|e| e.to_string())?;
        assert_eq!(container.section_count(), 3);
        assert_eq!(container.section(0), b"abc");
        assert_eq!(container.section(1), b"");
        assert_eq!(container.section(2), &[7u8; 100]);
        assert_eq!(container.section(3), b"");
        Ok(())
    }

    #[test]
    fn patch_sections_replaces_changed_sections_in_a_clone()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("container-patch")?;
        let path = dir.path().join("derived");
        let original: [&[u8]; 3] = [b"same-length!", b"grow", b"shrink-me-please"];
        write(&path, &build(Kind::Image, &original))?;
        let reader = Container::open(&path, Kind::Image).map_err(|e| e.to_string())?;
        let patched: [&[u8]; 3] = [b"SAME-LENGTH!", b"grow-grow-grow", b"tiny"];
        match patch_sections(&path, Kind::Image, &patched) {
            Ok(bytes) => {
                assert!(bytes > 0 && bytes < 4096, "patched bytes: {bytes}");
                assert_eq!(reader.section(1), b"grow", "old reader keeps its snapshot");
                let fresh = Container::open(&path, Kind::Image).map_err(|e| e.to_string())?;
                assert_eq!(fresh.section(0), patched[0]);
                assert_eq!(fresh.section(1), patched[1]);
                assert_eq!(fresh.section(2), patched[2]);
                assert_eq!(patch_sections(&path, Kind::Image, &patched)?, 0);
            }
            Err(_) => {
                // Cloning unsupported on this filesystem: the full-write fallback
                // path must still land the same contents.
                write_sections(&path, Kind::Image, &patched)?;
                let fresh = Container::open(&path, Kind::Image).map_err(|e| e.to_string())?;
                assert_eq!(fresh.section(1), patched[1]);
            }
        }
        Ok(())
    }

    #[test]
    fn identical_image_is_not_rewritten() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("container-same")?;
        let path = dir.path().join("meta");
        let image = build(Kind::Meta, &[b"v1"]);
        write(&path, &image)?;
        let before = fs::metadata(&path)?.modified()?;
        assert_eq!(write(&path, &image)?, 0);
        assert_eq!(fs::metadata(&path)?.modified()?, before);
        assert!(write(&path, &build(Kind::Meta, &[b"v2"]))? > 0);
        Ok(())
    }

    #[test]
    fn open_reader_keeps_its_snapshot_while_a_writer_replaces_the_file()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("container-snapshot")?;
        let path = dir.path().join("derived");
        write(&path, &build(Kind::Image, &[b"old snapshot"]))?;
        let reader = Container::open(&path, Kind::Image).map_err(|e| e.to_string())?;
        write(&path, &build(Kind::Image, &[b"new snapshot, longer"]))?;
        assert_eq!(reader.section(0), b"old snapshot");
        let fresh = Container::open(&path, Kind::Image).map_err(|e| e.to_string())?;
        assert_eq!(fresh.section(0), b"new snapshot, longer");
        Ok(())
    }

    #[test]
    fn corruption_truncation_and_wrong_kind_are_rejected() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = TestDir::new("container-bad")?;
        let path = dir.path().join("derived");
        let image = build(Kind::Image, &[b"payload"]);
        let invalid = |bytes: &[u8], kind| -> io::Result<bool> {
            fs::write(&path, bytes)?;
            Ok(matches!(
                Container::open(&path, kind),
                Err(OpenError::Invalid(_))
            ))
        };
        let mut flipped = image.clone();
        let last = flipped.len() - 60;
        flipped[last] ^= 1;
        assert!(invalid(&flipped, Kind::Image)?);
        assert!(invalid(&image[..image.len() - 1], Kind::Image)?);
        assert!(invalid(&image[..10], Kind::Image)?);
        assert!(invalid(&image, Kind::Facts)?);
        assert!(matches!(
            Container::open(&dir.path().join("none"), Kind::Meta),
            Err(OpenError::Missing)
        ));
        Ok(())
    }

    #[test]
    fn old_format_is_rejected_for_reads_but_remains_openable_for_cleanup()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("container-old-format")?;
        let path = dir.path().join("meta");
        let mut image = build(Kind::Meta, &[b"payload"]);
        image[8..12].copy_from_slice(&9_u32.to_le_bytes());
        fs::write(&path, image)?;

        assert!(matches!(
            Container::open(&path, Kind::Meta),
            Err(OpenError::Invalid("format version"))
        ));
        assert!(Container::open_version(&path, Kind::Meta, 9).is_ok());
        Ok(())
    }
}
