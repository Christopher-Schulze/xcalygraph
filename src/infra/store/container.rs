//! Index file container: 64-byte header with magic, format version, kind and XXH3-64 checksum,
//! a section table and 64-byte aligned sections (`docs/documentation.md`, Architecture, index files).

use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use memmap2::Mmap;
use xxhash_rust::xxh3::xxh3_64;

pub const MAGIC: [u8; 8] = *b"SILPHSC\x00";
/// Bumped on every incompatible change of any index file layout.
pub const FORMAT_VERSION: u32 = 38;
/// Block size of the per-section checksum table (the last directory entry).
const BLOCK: usize = 64 * 1024;
const HEADER_LEN: usize = 64;
const ALIGN: usize = 64;
/// Unit in which a patch looks for changes and writes them.
const DISK_BLOCK: usize = 4096;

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
/// Per-section block checksums: for each section a `u32` block count followed by
/// one `xxh3` per [`BLOCK`] chunk (the last chunk may be short).
fn block_table(sections: &[&[u8]]) -> Vec<u8> {
    let mut table = Vec::new();
    for section in sections {
        let count = section.len().div_ceil(BLOCK);
        table.extend_from_slice(&(count as u32).to_le_bytes());
        for chunk in section.chunks(BLOCK) {
            table.extend_from_slice(&xxh3_64(chunk).to_le_bytes());
        }
    }
    table
}

/// Free bytes behind a section of a file that edits patch: an edit that adds a few names then changes the blocks
/// it touches, instead of moving the section to the end of the file.
const fn slack(kind: Kind, len: usize) -> usize {
    match kind {
        Kind::Image | Kind::Files if len > 0 => len / 64 + ALIGN,
        _ => 0,
    }
}

/// Directory (padded to alignment) and block table for `sections`, with the
/// directory entry ranges in order, the block table last.
fn layout(kind: Kind, sections: &[&[u8]]) -> (Vec<u8>, Vec<u8>, Vec<(u64, u64)>) {
    let entries = sections.len() + 1;
    let table_len = align(entries * 16);
    let mut offset = (HEADER_LEN + table_len) as u64;
    let mut ranges = Vec::with_capacity(entries);
    for section in sections {
        ranges.push((offset, section.len() as u64));
        offset = align(offset as usize + section.len() + slack(kind, section.len())) as u64;
    }
    let blocks = block_table(sections);
    ranges.push((offset, blocks.len() as u64));
    let mut directory = vec![0u8; table_len];
    for (index, &(start, len)) in ranges.iter().enumerate() {
        directory[index * 16..index * 16 + 8].copy_from_slice(&start.to_le_bytes());
        directory[index * 16 + 8..index * 16 + 16].copy_from_slice(&len.to_le_bytes());
    }
    (directory, blocks, ranges)
}

pub fn build(kind: Kind, sections: &[&[u8]]) -> Vec<u8> {
    let (directory, blocks, ranges) = layout(kind, sections);
    let total = align(
        ranges
            .last()
            .map_or(0, |&(start, len)| (start + len) as usize),
    );
    let mut image = Vec::with_capacity(total);
    image.resize(HEADER_LEN, 0);
    image.extend_from_slice(&directory);
    for section in sections {
        image.extend_from_slice(section);
        image.resize(align(image.len() + slack(kind, section.len())), 0);
    }
    image.extend_from_slice(&blocks);
    image.resize(total, 0);
    let payload_len = (image.len() - HEADER_LEN) as u64;
    image[0..8].copy_from_slice(&MAGIC);
    image[8..12].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    image[12..16].copy_from_slice(&(kind as u32).to_le_bytes());
    image[16..20].copy_from_slice(&(sections.len() as u32).to_le_bytes());
    image[24..32].copy_from_slice(&payload_len.to_le_bytes());
    image[32..40].copy_from_slice(&xxh3_64(&blocks).to_le_bytes());
    image[40..48].copy_from_slice(&xxh3_64(&directory).to_le_bytes());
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
    let (directory, blocks, ranges) = layout(kind, sections);
    let padding = [0u8; 4096];
    let mut parts: Vec<&[u8]> = Vec::with_capacity(sections.len() * 2 + 3);
    parts.push(&directory);
    let mut end = HEADER_LEN + directory.len();
    for section in sections {
        parts.push(section);
        end += section.len();
        let next = align(end + slack(kind, section.len()));
        while end < next {
            let free = (next - end).min(padding.len());
            parts.push(&padding[..free]);
            end += free;
        }
    }
    parts.push(&blocks);
    end += blocks.len();
    parts.push(&padding[..align(end) - end]);
    end = align(end);
    debug_assert_eq!(
        ranges
            .last()
            .map_or(0, |&(start, len)| align((start + len) as usize)),
        end
    );
    let mut header = [0u8; HEADER_LEN];
    header[0..8].copy_from_slice(&MAGIC);
    header[8..12].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    header[12..16].copy_from_slice(&(kind as u32).to_le_bytes());
    header[16..20].copy_from_slice(&(sections.len() as u32).to_le_bytes());
    header[24..32].copy_from_slice(&((end - HEADER_LEN) as u64).to_le_bytes());
    header[32..40].copy_from_slice(&xxh3_64(&blocks).to_le_bytes());
    header[40..48].copy_from_slice(&xxh3_64(&directory).to_le_bytes());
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
        Err(error)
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

/// Writes `sections` over the image at `path` by cloning it and patching only the changed blocks
/// (a section that outgrows its place is appended with the table updated), then renaming the
/// clone over `path`. Returns logical bytes written.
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
    let changed: Vec<usize> = (0..sections.len())
        .filter(|&index| existing.section(index) != sections[index])
        .collect();
    if changed.is_empty() {
        return Ok(0);
    }
    // Rewrite whole once more than half of the file is free space (abandoned
    // extents of appended or shrunk sections), so patching cannot grow it
    // without bound.
    let live = live_bytes(&existing, sections.len());
    let file_len = existing.map.len();
    if file_len > live.saturating_mul(2) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "image mostly free space",
        ));
    }
    // One write of the whole is faster than many into a clone once most of it changes.
    let differing: usize = changed
        .iter()
        .map(|&index| {
            let old = existing.section(index).chunks(DISK_BLOCK);
            let new = sections[index].chunks(DISK_BLOCK);
            let same = new.clone().zip(old).filter(|(new, old)| new == old);
            sections[index].len() - same.map(|(new, _)| new.len()).sum::<usize>()
        })
        .sum();
    if differing > live / 2 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "image mostly changed",
        ));
    }
    let temp = unused_temp_name(path)?;
    let result = clone_file(path, &temp).and_then(|()| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o644));
        }
        patch_clone(&existing, &temp, kind, sections, &changed)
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

/// Bytes a fresh layout of the existing sections plus block table would occupy.
fn live_bytes(existing: &Container, count: usize) -> usize {
    let mut live = HEADER_LEN + align((count + 1) * 16);
    let mut blocks = 0usize;
    for index in 0..count {
        let len = existing.section(index).len();
        live += align(len);
        blocks += len.div_ceil(BLOCK);
    }
    live + align(count * 4 + blocks * 8)
}

/// Writes the parts of `new` that differ from what lies at `offset`, whole disk blocks at a time.
/// Returns the bytes written.
fn write_changed(file: &File, offset: usize, old: &[u8], new: &[u8]) -> io::Result<u64> {
    use std::os::unix::fs::FileExt;
    let mut written = 0;
    let mut write = |from: usize, to: usize| {
        written += (to - from) as u64;
        file.write_all_at(&new[from..to], (offset + from) as u64)
    };
    let (mut at, mut pending) = (0, None);
    while at < new.len() {
        let boundary = ((offset + at) / DISK_BLOCK + 1) * DISK_BLOCK - offset;
        let end = boundary.min(new.len());
        if old.get(at..end) != Some(&new[at..end]) {
            pending.get_or_insert(at);
        } else if let Some(from) = pending.take() {
            write(from, at)?;
        }
        at = end;
    }
    if let Some(from) = pending {
        write(from, new.len())?;
    }
    Ok(written)
}

fn patch_clone(
    existing: &Container,
    temp: &Path,
    kind: Kind,
    sections: &[&[u8]],
    changed: &[usize],
) -> io::Result<u64> {
    use std::os::unix::fs::FileExt;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(temp)?;
    let mut written: u64 = 0;
    let old_table = existing.table_range();
    // The block table is the last part of the file; what moves takes its place.
    let mut end = old_table.start;
    let mut places: Vec<usize> = (0..sections.len())
        .map(|index| existing.section_range(index).start)
        .chain([old_table.start])
        .collect();
    places.sort_unstable();
    for &index in changed {
        let section = sections[index];
        let range = existing.section_range(index);
        let next = places[places.partition_point(|&place| place <= range.start)..].first();
        // An empty section has no place of its own.
        let room = next.map_or(0, |next| next - range.start);
        let offset = if !range.is_empty() && section.len() <= room {
            let old = existing.section(index);
            written += write_changed(&file, range.start, old, section)?;
            range.start
        } else {
            let offset = end;
            file.write_all_at(section, offset as u64)?;
            written += section.len() as u64;
            end = align(offset + section.len() + slack(kind, section.len()));
            offset
        };
        if offset != range.start || section.len() != range.len() {
            let mut entry = [0u8; 16];
            entry[..8].copy_from_slice(&(offset as u64).to_le_bytes());
            entry[8..].copy_from_slice(&(section.len() as u64).to_le_bytes());
            file.write_all_at(&entry, (HEADER_LEN + index * 16) as u64)?;
            written += 16;
        }
    }
    let blocks = block_table(sections);
    let table_offset = end;
    if table_offset == old_table.start {
        let old = existing.map.get(old_table).unwrap_or_default();
        written += write_changed(&file, table_offset, old, &blocks)?;
    } else {
        file.write_all_at(&blocks, table_offset as u64)?;
        written += blocks.len() as u64;
    }
    let count = sections.len();
    let mut entry = [0u8; 16];
    entry[..8].copy_from_slice(&(table_offset as u64).to_le_bytes());
    entry[8..].copy_from_slice(&(blocks.len() as u64).to_le_bytes());
    file.write_all_at(&entry, (HEADER_LEN + count * 16) as u64)?;
    written += 16;
    // Nothing but zeros may follow the table.
    let new_len = align(table_offset + blocks.len());
    file.set_len((table_offset + blocks.len()) as u64)?;
    file.set_len(new_len as u64)?;
    let directory_len = align((count + 1) * 16);
    let mut directory = vec![0u8; directory_len];
    file.seek(SeekFrom::Start(HEADER_LEN as u64))?;
    file.read_exact(&mut directory)?;
    let mut header = [0u8; 24];
    header[0..8].copy_from_slice(&((new_len - HEADER_LEN) as u64).to_le_bytes());
    header[8..16].copy_from_slice(&xxh3_64(&blocks).to_le_bytes());
    header[16..24].copy_from_slice(&xxh3_64(&directory).to_le_bytes());
    file.write_all_at(&header, 24)?;
    written += 24;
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
    /// First flat block-checksum index of each section.
    block_starts: Vec<usize>,
    checksums: Vec<u64>,
    /// One bit per block whose checksum was compared.
    verified: Vec<AtomicU64>,
}

impl Container {
    pub fn open(path: &Path, kind: Kind) -> Result<Self, OpenError> {
        Self::open_version(path, kind, FORMAT_VERSION)
    }

    /// Opens a container of another format version with the same envelope, for safe cleanup.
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
        let (sections, block_starts, checksums) = validate(&map, kind, version)?;
        let words = checksums.len().div_ceil(64);
        Ok(Self {
            map,
            sections,
            kind,
            block_starts,
            checksums,
            verified: (0..words).map(|_| AtomicU64::new(0)).collect(),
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

    /// Where the block table lies, the last part of the file.
    fn table_range(&self) -> Range<usize> {
        let entry = HEADER_LEN + self.sections.len() * 16;
        let number = |at: usize| {
            let bytes = self.map.get(at..at + 8).and_then(|raw| raw.try_into().ok());
            bytes.map_or(0, |raw| u64::from_le_bytes(raw) as usize)
        };
        let start = number(entry);
        start..start + number(entry + 8)
    }

    /// Bytes of section `index`; empty when absent.
    pub fn section(&self, index: usize) -> &[u8] {
        self.sections
            .get(index)
            .and_then(|range| self.map.get(range.clone()))
            .unwrap_or_default()
    }

    /// Verifies the blocks overlapping `range` of section `index` against the block
    /// table, once per block per process. Out-of-range requests over empty
    /// sections pass trivially.
    pub fn verify_range(&self, index: usize, range: Range<usize>) -> bool {
        if self.block_starts.is_empty() || range.is_empty() {
            return true;
        }
        let (Some(range_of), Some(&start)) =
            (self.sections.get(index), self.block_starts.get(index))
        else {
            return true;
        };
        let section = self.section(index);
        let first = range.start / BLOCK;
        let last = (range.end.saturating_sub(1)) / BLOCK;
        let blocks = (range_of.end - range_of.start).div_ceil(BLOCK);
        for block in first..=last.min(blocks.saturating_sub(1)) {
            let global = start + block;
            let Some(word) = self.verified.get(global / 64) else {
                return false;
            };
            let bit = 1u64 << (global % 64);
            // The bytes are mapped before any thread reads them, so the bit alone is shared:
            // two threads can at most check the same block twice.
            if word.load(Ordering::Relaxed) & bit != 0 {
                continue;
            }
            let chunk_start = block * BLOCK;
            let chunk_end = (chunk_start + BLOCK).min(section.len());
            let Some(chunk) = section.get(chunk_start..chunk_end) else {
                return false;
            };
            if xxh3_64(chunk) != self.checksums[global] {
                return false;
            }
            word.fetch_or(bit, Ordering::Relaxed);
        }
        true
    }
}

/// `(section ranges, per-section first block index, flat block checksums)`.
type Validated = (Vec<Range<usize>>, Vec<usize>, Vec<u64>);

fn validate(bytes: &[u8], kind: Kind, version: u32) -> Result<Validated, OpenError> {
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
    let entries = count + 1;
    let directory_len = align(entries * 16);
    if HEADER_LEN + directory_len > bytes.len() {
        return Err(OpenError::Invalid("section table"));
    }
    if read_u64(40) != xxh3_64(&bytes[HEADER_LEN..HEADER_LEN + directory_len]) {
        return Err(OpenError::Invalid("directory checksum"));
    }
    let mut ranges = Vec::with_capacity(entries);
    for index in 0..entries {
        let entry = HEADER_LEN + index * 16;
        let start = usize::try_from(read_u64(entry)).map_err(|_| OpenError::Invalid("offset"))?;
        let len = usize::try_from(read_u64(entry + 8)).map_err(|_| OpenError::Invalid("length"))?;
        let end = start
            .checked_add(len)
            .ok_or(OpenError::Invalid("section bounds"))?;
        if end > bytes.len() || start % ALIGN != 0 {
            return Err(OpenError::Invalid("section bounds"));
        }
        ranges.push(start..end);
    }
    let table = &bytes[ranges[count].clone()];
    if read_u64(32) != xxh3_64(table) {
        return Err(OpenError::Invalid("checksum"));
    }
    // Alignment padding past the block table is covered by no checksum; the
    // writers zero it, so anything else is corruption the rebuild must heal.
    if bytes[ranges[count].end..].iter().any(|byte| *byte != 0) {
        return Err(OpenError::Invalid("trailing padding"));
    }
    let (mut starts, mut checksums) = (Vec::with_capacity(count), Vec::new());
    let mut position = 0usize;
    for range in &ranges[..count] {
        let expected = (range.end - range.start).div_ceil(BLOCK);
        let Some(raw_count) = table.get(position..position + 4) else {
            return Err(OpenError::Invalid("block table"));
        };
        position += 4;
        if u32::from_le_bytes([raw_count[0], raw_count[1], raw_count[2], raw_count[3]]) as usize
            != expected
        {
            return Err(OpenError::Invalid("block table"));
        }
        starts.push(checksums.len());
        for _ in 0..expected {
            let Some(raw) = table.get(position..position + 8) else {
                return Err(OpenError::Invalid("block table"));
            };
            let mut buffer = [0u8; 8];
            buffer.copy_from_slice(raw);
            checksums.push(u64::from_le_bytes(buffer));
            position += 8;
        }
    }
    if position != table.len() {
        return Err(OpenError::Invalid("block table"));
    }
    Ok((ranges[..count].to_vec(), starts, checksums))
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
    fn trailing_padding_corruption_is_invalid() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::FileExt;

        let dir = TestDir::new("container-trailing")?;
        let path = dir.path().join("files");
        write(&path, &build(Kind::Files, &[b"abc"]))?;
        // The image ends in zero alignment padding past the block table; a
        // flipped padding byte must invalidate the container so the rebuild
        // heals it instead of preserving it.
        let len = fs::metadata(&path)?.len();
        let file = fs::OpenOptions::new().write(true).open(&path)?;
        file.write_all_at(&[1], len - 1)?;
        drop(file);
        assert!(matches!(
            Container::open(&path, Kind::Files),
            Err(OpenError::Invalid("trailing padding"))
        ));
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
    fn a_small_change_writes_the_blocks_it_touches() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("container-blocks")?;
        let path = dir.path().join("derived");
        let mut names = vec![b'n'; 512 * 1024];
        let lists = vec![b'l'; 256 * 1024];
        write_sections(&path, Kind::Image, &[&names, &lists])?;
        let length = fs::metadata(&path)?.len();
        // More names than before, and one byte in the middle.
        names.extend_from_slice(b"timingCheck");
        names[300 * 1024] = b'x';
        let bytes = match patch_sections(&path, Kind::Image, &[&names, &lists]) {
            Ok(bytes) => bytes,
            // No cloning on this file system.
            Err(_) => return Ok(()),
        };
        assert!(bytes < 16 * 1024, "{bytes} bytes written");
        assert_eq!(
            fs::metadata(&path)?.len(),
            length,
            "the file keeps its size"
        );
        let fresh = Container::open(&path, Kind::Image).map_err(|e| e.to_string())?;
        assert_eq!(fresh.section(0), names);
        assert!(fresh.verify_range(0, 0..names.len()) && fresh.verify_range(1, 0..lists.len()));
        Ok(())
    }

    /// Sections that grow, shrink, empty and change in any order read as written after every
    /// patch, and a reader opened before keeps what it saw.
    #[test]
    fn any_sequence_of_patches_reads_as_written() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("container-sequence")?;
        let path = dir.path().join("derived");
        let mut state = 7_u64;
        let mut random = |limit: usize| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695);
            (state >> 33) as usize % limit
        };
        let mut sections: Vec<Vec<u8>> = (0..6)
            .map(|index| vec![index as u8; index * 7_000])
            .collect();
        let store = |sections: &[Vec<u8>]| -> io::Result<()> {
            let slices: Vec<&[u8]> = sections.iter().map(Vec::as_slice).collect();
            patch_sections(&path, Kind::Image, &slices)
                .or_else(|_| write_sections(&path, Kind::Image, &slices))
                .map(|_| ())
        };
        store(&sections)?;
        for step in 0..300 {
            let before = sections.clone();
            let reader = Container::open(&path, Kind::Image).map_err(|e| e.to_string())?;
            for _ in 0..=random(3) {
                let section = &mut sections[random(6)];
                match random(5) {
                    0 => section.extend(vec![b'g'; random(300)]),
                    1 => section.extend(vec![b'G'; random(20_000)]),
                    2 => section.truncate(random(section.len() + 1)),
                    3 => section.clear(),
                    _ if !section.is_empty() => {
                        let at = random(section.len());
                        section[at] = section[at].wrapping_add(1);
                    }
                    _ => {}
                }
            }
            store(&sections)?;
            let fresh = Container::open(&path, Kind::Image).map_err(|e| e.to_string())?;
            for (index, expected) in sections.iter().enumerate() {
                assert_eq!(
                    fresh.section(index),
                    expected,
                    "step {step}, section {index}"
                );
                assert!(fresh.verify_range(index, 0..expected.len()), "step {step}");
                assert_eq!(reader.section(index), before[index], "step {step}, reader");
            }
        }
        Ok(())
    }

    #[test]
    fn fragmented_image_falls_back_to_a_whole_rewrite() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("container-fragmented")?;
        let path = dir.path().join("derived");
        let big = vec![b'x'; 256 * 1024];
        write(&path, &build(Kind::Image, &[&big]))?;
        let bloated = fs::metadata(&path)?.len();
        // Shrink the only section: patching appends the small replacement and
        // abandons the big extent, leaving the file mostly free space.
        let small: [&[u8]; 1] = [b"tiny"];
        let patched = patch_sections(&path, Kind::Image, &small);
        if cfg!(target_os = "macos") {
            assert!(patched.is_ok());
        }
        if patched.is_err() {
            // No cloning on this file system: the same patch on a plain copy.
            let copy = dir.path().join("copy");
            fs::copy(&path, &copy)?;
            let existing = Container::open(&path, Kind::Image).map_err(|e| e.to_string())?;
            patch_clone(&existing, &copy, Kind::Image, &small, &[0])?;
            fs::rename(&copy, &path)?;
        }
        let fragmented = fs::metadata(&path)?.len();
        assert!(
            fragmented >= bloated,
            "patch appended instead of compacting"
        );
        // The next change past the half-free mark refuses to patch; the caller
        // rewrites whole and the file shrinks back.
        let changed: [&[u8]; 1] = [b"tiny!"];
        let refused = patch_sections(&path, Kind::Image, &changed).map_err(|e| e.to_string());
        assert_eq!(refused, Err("image mostly free space".to_owned()));
        write_sections(&path, Kind::Image, &changed)?;
        let compact = fs::metadata(&path)?.len();
        assert!(
            compact < fragmented / 2,
            "rewrite kept {compact} of {fragmented}"
        );
        let fresh = Container::open(&path, Kind::Image).map_err(|e| e.to_string())?;
        assert_eq!(fresh.section(0), b"tiny!");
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
        // A flipped payload byte opens (header and directory are intact) but
        // fails block verification on touch.
        let mut payload_flipped = image.clone();
        let entry = HEADER_LEN;
        let section_start = u64::from_le_bytes(
            payload_flipped[entry..entry + 8]
                .try_into()
                .unwrap_or_default(),
        ) as usize;
        payload_flipped[section_start] ^= 1;
        fs::write(&path, &payload_flipped)?;
        let opened = Container::open(&path, Kind::Image).map_err(|e| e.to_string())?;
        assert!(!opened.verify_range(0, 0..7));
        assert!(opened.verify_range(0, 0..0));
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
        let previous = FORMAT_VERSION - 1;
        let mut image = build(Kind::Meta, &[b"payload"]);
        image[8..12].copy_from_slice(&previous.to_le_bytes());
        fs::write(&path, image)?;

        assert!(matches!(
            Container::open(&path, Kind::Meta),
            Err(OpenError::Invalid("format version"))
        ));
        assert!(Container::open_version(&path, Kind::Meta, previous).is_ok());
        Ok(())
    }
}
