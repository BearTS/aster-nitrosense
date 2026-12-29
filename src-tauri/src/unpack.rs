//! A downloaded archive into a new folder: zip, 7z and RAR.
//!
//! An archive comes from the network, so everything in it is checked before the first file is written, and one
//! bad name refuses the whole archive. Whatever goes wrong, the output folder is removed whole.
use std::{fs, io::{self, Read, Seek, SeekFrom}, path::{Path, PathBuf}, sync::atomic::{AtomicBool, AtomicU64, Ordering}, time::Duration};

use crate::failure::{Code, Failure};

const DAMAGED: &str = "The downloaded file is incomplete or damaged";
const PASSWORD: &str = "This archive is protected by a password, and Aster can't open it";
const UNSAFE: &str = "This archive has files that could end up outside the game's folder";
const NOT_AN_ARCHIVE: &str = "The downloaded file isn't an archive Aster can open";
const TOO_LARGE: &str = "This archive is larger than Aster can unpack";
const NO_SPACE: &str = "Not enough free space for this game";
const DISK: &str = "Could not write to the game folder";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind { Zip, SevenZ, Rar }

/// The most an archive may become on disk.
#[derive(Clone, Copy)]
pub(crate) struct Limits { pub bytes: u64, pub entries: usize }

fn failed(message: &'static str) -> Failure { Failure::fixed(Code::StoreInstallFailed, message) }
fn no_space() -> Failure { Failure::fixed(Code::TransferNoSpace, NO_SPACE) }
fn disk<E>(_: E) -> Failure { Failure::fixed(Code::TransferWriteFailed, DISK) }

/// By the first bytes, never by the name.
pub(crate) fn kind(path: &Path) -> io::Result<Option<Kind>> {
    let mut head = Vec::new();
    fs::File::open(path)?.take(8).read_to_end(&mut head)?;
    Ok(if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") { Some(Kind::Zip) }
        else if head.starts_with(b"7z\xbc\xaf\x27\x1c") { Some(Kind::SevenZ) }
        else if head.starts_with(b"Rar!\x1a\x07") { Some(Kind::Rar) }
        else { None })
}

/// The path a member may have inside the output folder. `None` for absolute paths, `..`, drive letters, device
/// names, alternate data streams and names Windows would quietly change.
pub(crate) fn inside(name: &str) -> Option<PathBuf> {
    let mut result = PathBuf::new();
    for part in name.trim_end_matches(['/', '\\']).split(['/', '\\']) {
        if part.is_empty() || part.ends_with(['.', ' ']) || part.encode_utf16().count() > 255
            || part.chars().any(|c| c.is_control() || r#":<>"|?*"#.contains(c)) { return None; }
        let stem = part.split('.').next()?.trim_end().to_ascii_uppercase();
        if matches!(stem.as_str(), "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$")
            || stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT"))
                .is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n)) { return None; }
        result.push(part);
    }
    (!result.as_os_str().is_empty()).then_some(result)
}

/// Archives often list their own root as `./`: that is only the output folder.
fn member(name: &str) -> Result<Option<PathBuf>, Failure> {
    if matches!(name, "." | "./" | ".\\") { return Ok(None); }
    inside(name).map(Some).ok_or_else(|| failed(UNSAFE))
}

struct Tally { limits: Limits, bytes: u64, entries: usize }

impl Tally {
    fn new(limits: Limits) -> Self { Self { limits, bytes: 0, entries: 0 } }
    fn add(&mut self, size: u64) -> Result<(), Failure> {
        self.entries += 1;
        self.bytes = self.bytes.checked_add(size).ok_or_else(|| failed(TOO_LARGE))?;
        if self.entries > self.limits.entries { return Err(failed(TOO_LARGE)); }
        if self.bytes > self.limits.bytes { return Err(no_space()); }
        Ok(())
    }
}

/// Bytes the archive says it will take, after every entry was found harmless.
fn check_zip(archive: &Path, limits: Limits, stop: &AtomicBool) -> Result<u64, Failure> {
    let mut zip = zip::ZipArchive::new(fs::File::open(archive).map_err(disk)?).map_err(|_| failed(DAMAGED))?;
    if zip.has_duplicate_names() { return Err(failed(UNSAFE)); }
    let mut tally = Tally::new(limits);
    for index in 0..zip.len() {
        if stop.load(Ordering::Acquire) { return Err(Failure::canceled()); }
        let entry = zip.by_index_raw(index).map_err(|_| failed(DAMAGED))?;
        if entry.encrypted() { return Err(failed(PASSWORD)); }
        let special = entry.unix_mode().is_some_and(|mode| !matches!(mode & 0o170000, 0 | 0o100000 | 0o040000));
        if entry.is_symlink() || special { return Err(failed(UNSAFE)); }
        member(&entry.name().map_err(|_| failed(UNSAFE))?)?;
        tally.add(entry.size())?;
    }
    Ok(tally.bytes)
}

fn check_7z(archive: &Path, limits: Limits, stop: &AtomicBool) -> Result<u64, Failure> {
    use sevenz_rust2::{Archive, EncoderMethod, Error, Password};
    let mut file = fs::File::open(archive).map_err(disk)?;
    let listed = Archive::read(&mut file, &Password::empty()).map_err(|error| match error {
        // An archive whose names are hidden too fails already here.
        Error::PasswordRequired | Error::MaybeBadPassword(_) => failed(PASSWORD),
        Error::UnsupportedCompressionMethod(method) if method.contains("AES") => failed(PASSWORD),
        _ => failed(DAMAGED),
    })?;
    if listed.blocks.iter().flat_map(|block| &block.coders).any(|coder| coder.encoder_method_id() == EncoderMethod::ID_AES256_SHA256) {
        return Err(failed(PASSWORD));
    }
    let mut tally = Tally::new(limits);
    for entry in &listed.files {
        if stop.load(Ordering::Acquire) { return Err(Failure::canceled()); }
        let (attributes, mode) = (entry.windows_attributes, (entry.windows_attributes >> 16) & 0o170000);
        // 0x400 is a Windows link; with 0x8000 the upper half holds the Unix kind of file.
        let link = entry.has_windows_attributes
            && (attributes & 0x400 != 0 || attributes & 0x8000 != 0 && !matches!(mode, 0 | 0o100000 | 0o040000));
        if link || entry.is_anti_item { return Err(failed(UNSAFE)); }
        member(&entry.name)?;
        tally.add(entry.size)?;
    }
    Ok(tally.bytes)
}

/// Whether a RAR archive needs a password, read from its headers up to the first file. 7-Zip would only say
/// that it failed.
fn rar_locked(file: &mut (impl Read + Seek)) -> io::Result<bool> {
    fn number(input: &mut impl Read) -> io::Result<u64> {
        let mut value = 0u64;
        for shift in (0..63).step_by(7) {
            let mut byte = [0];
            input.read_exact(&mut byte)?;
            value |= u64::from(byte[0] & 0x7f) << shift;
            if byte[0] & 0x80 == 0 { return Ok(value); }
        }
        Err(io::ErrorKind::InvalidData.into())
    }
    let mut magic = [0; 7];
    file.read_exact(&mut magic)?;
    if magic[6] == 0 {
        // RAR 4: CRC, type, flags, size; a volume of data follows when flag 0x8000 is set.
        for _ in 0..64 {
            let mut head = [0; 7];
            if file.read_exact(&mut head).is_err() { return Ok(false); }
            let flags = u16::from_le_bytes([head[3], head[4]]);
            let size = u64::from(u16::from_le_bytes([head[5], head[6]]));
            match head[2] {
                0x73 if flags & 0x80 != 0 => return Ok(true),
                0x74 => return Ok(flags & 0x04 != 0),
                0x7b => return Ok(false),
                _ => {}
            }
            let mut data = 0;
            let mut read = 7;
            if flags & 0x8000 != 0 {
                let mut length = [0; 4];
                file.read_exact(&mut length)?;
                data = u64::from(u32::from_le_bytes(length));
                read = 11;
            }
            let skip = size.checked_sub(read).ok_or(io::ErrorKind::InvalidData)? + data;
            file.seek(SeekFrom::Current(skip as i64))?;
        }
        return Ok(false);
    }
    // RAR 5: CRC, then a header whose first fields are its size, type and flags.
    file.seek(SeekFrom::Current(1))?;
    for _ in 0..64 {
        let mut crc = [0; 4];
        if file.read_exact(&mut crc).is_err() { return Ok(false); }
        let size = number(file)?;
        if size == 0 || size > 2 * 1024 * 1024 { return Err(io::ErrorKind::InvalidData.into()); }
        let mut header = vec![0; size as usize];
        file.read_exact(&mut header)?;
        let mut rest = header.as_slice();
        let (kind, flags) = (number(&mut rest)?, number(&mut rest)?);
        let extra = if flags & 1 != 0 { number(&mut rest)? } else { 0 };
        let data = if flags & 2 != 0 { number(&mut rest)? } else { 0 };
        match kind {
            4 => return Ok(true),
            5 => return Ok(false),
            2 => {
                // The extra area is a list of records at the end of the header; type 1 is encryption.
                let start = header.len().checked_sub(usize::try_from(extra).unwrap_or(usize::MAX)).ok_or(io::ErrorKind::InvalidData)?;
                let mut records = &header[start..];
                while !records.is_empty() {
                    let length = usize::try_from(number(&mut records)?).unwrap_or(usize::MAX);
                    let mut record = records.get(..length).ok_or(io::ErrorKind::InvalidData)?;
                    if number(&mut record)? == 1 { return Ok(true); }
                    records = &records[length..];
                }
                return Ok(false);
            }
            _ => { file.seek(SeekFrom::Current(i64::try_from(data).map_err(|_| io::ErrorKind::InvalidData)?))?; }
        }
    }
    Ok(false)
}

/// Bytes and entries under `folder` now.
fn measure(folder: &Path) -> (u64, usize) {
    let (mut bytes, mut entries, mut pending) = (0u64, 0, vec![folder.to_path_buf()]);
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(next).into_iter().flatten().flatten() {
            let Ok(meta) = fs::symlink_metadata(entry.path()) else { continue };
            entries += 1;
            if meta.is_dir() { pending.push(entry.path()); } else { bytes = bytes.saturating_add(meta.len()); }
        }
    }
    (bytes, entries)
}

/// RAR is unpacked by Windows or 7-Zip, which take no limits: the folder is measured while they work.
fn unpack_rar(archive: &Path, output: &Path, limits: Limits, stop: &AtomicBool, progress: &(dyn Fn(u64, u64) + Sync)) -> Result<(), Failure> {
    let mut file = fs::File::open(archive).map_err(disk)?;
    if rar_locked(&mut file).map_err(|_| failed(DAMAGED))? { return Err(failed(PASSWORD)); }
    drop(file);
    let (halt, finished, excess) = (AtomicBool::new(false), AtomicBool::new(false), AtomicBool::new(false));
    let result = std::thread::scope(|scope| {
        scope.spawn(|| {
            while !finished.load(Ordering::Acquire) {
                std::thread::park_timeout(Duration::from_millis(500));
                let (bytes, entries) = measure(output);
                if bytes > limits.bytes || entries > limits.entries { excess.store(true, Ordering::Release); }
                if excess.load(Ordering::Acquire) || stop.load(Ordering::Acquire) { halt.store(true, Ordering::Release); }
                progress(bytes, 0);
            }
        });
        let result = crate::emulators::emulation_textures::unpack_rar(archive, output, &halt);
        finished.store(true, Ordering::Release);
        result
    });
    if stop.load(Ordering::Acquire) { return Err(Failure::canceled()); }
    let (bytes, entries) = measure(output);
    if entries > limits.entries { return Err(failed(TOO_LARGE)); }
    if excess.load(Ordering::Acquire) || bytes > limits.bytes { return Err(no_space()); }
    result.map_err(|reason| { crate::log::warn(&format!("unpack: {reason}")); failed(DAMAGED) })
}

/// Unpacks `archive` into `output`, which must not exist yet. `progress` gets the bytes written and the total,
/// 0 when the format does not say.
pub(crate) fn unpack(archive: &Path, output: &Path, limits: Limits, stop: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Sync)) -> Result<(), Failure> {
    let kind = kind(archive).map_err(disk)?.ok_or_else(|| failed(NOT_AN_ARCHIVE))?;
    let total = match kind {
        Kind::Zip => check_zip(archive, limits, stop)?,
        Kind::SevenZ => check_7z(archive, limits, stop)?,
        Kind::Rar => 0,
    };
    fs::create_dir(output).map_err(disk)?;
    let written = AtomicU64::new(0);
    let watch = |count: u64| {
        if stop.load(Ordering::Acquire) { return Err(io::ErrorKind::ConnectionAborted.into()); }
        progress(written.fetch_add(count, Ordering::Relaxed) + count, total);
        Ok(())
    };
    let mut budget = limits.bytes;
    let result = match kind {
        Kind::Zip => crate::bios_folder::unpack_zip_watched(archive, output, &mut budget, &watch).map_err(explain),
        Kind::SevenZ => crate::bios_folder::unpack_7z_watched(archive, output, &mut budget, &watch).map_err(explain),
        Kind::Rar => unpack_rar(archive, output, limits, stop, progress),
    };
    let result = if stop.load(Ordering::Acquire) { Err(Failure::canceled()) } else { result };
    if result.is_err() { let _ = fs::remove_dir_all(output); }
    result
}

fn explain(reason: String) -> Failure {
    crate::log::warn(&format!("unpack: {reason}"));
    failed(DAMAGED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    const ROOMY: Limits = Limits { bytes: 1 << 30, entries: 1000 };

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("aster-unpack-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn zip_of(path: &Path, members: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
        for (name, bytes) in members {
            if name.ends_with('/') { zip.add_directory(*name, SimpleFileOptions::default()).unwrap(); continue; }
            zip.start_file(*name, SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    fn run(archive: &Path, output: &Path, limits: Limits) -> Result<(), Failure> {
        unpack(archive, output, limits, &AtomicBool::new(false), &|_, _| {})
    }

    /// `Game/run.exe` and `Game/data.pak`, made with bsdtar.
    const SEVEN_Z: &str = "377abcaf271c0003af535b7ea400000000000000220000000000000013fbfaa900381c8a21f921ba2e2f48abf3541d2ffffe1db0000000813307ae0fcf4b6f8c07c8438083815bffac76cf783f0e6a1c01b110eb590d9e26088bff403230f66a6d7a4c717492f90a58162f1538d1c0dfe65908e43ff4a12a51d506db4bb29ea8760f04e2ec4a4b4564032060bceb41896527443c61347d513fb691827deb94cc9eeb0ed78669fd6b8296f7cb5fa8a6d0a8bc1a89d3bebe2ecc0ca13ecb14b3fffea8e4001706150109808f00070b01000123030101055d000080000c80d90a0100bcfc890000";
    /// The same with `Game/link` pointing at a file outside the folder.
    const SEVEN_Z_LINK: &str = "377abcaf271c000361a39418c9000000000000002200000000000000df0747d400381c8a21f921ba2d3d106c71a90b6f65575e2197ed65c430b40ffff06f40000000813307ae0fd00eb03c9f3f47416737d676e65eeeea04e9e0dd6a4e0f69d32ed94877aec34c46f8c6fffb78559960ed42b96ad773f761214d90b8754782d6a8afdf704f898b629712f7b2b2db260eab7db4ea3056201bc6971a49157b9be1b51243c1e781f14cbbca61e890a907fdc8b63eee312e0d67e34f8fc82e0be30058f520fabc82e86a7198cd74dd629937c21d7895fd2dc63957e07d23934b1f1ca559db91fffa655800170620010980a900070b01000123030101055d000080000c810e0a01a5f0e1890000";

    fn seven_z(path: &Path, hex: &str) {
        let bytes: Vec<u8> = (0..hex.len()).step_by(2).map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap()).collect();
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn a_7z_is_unpacked_and_one_with_a_link_is_not() {
        let dir = folder("7z");
        let (good, link) = (dir.join("a.7z"), dir.join("link.7z"));
        seven_z(&good, SEVEN_Z);
        seven_z(&link, SEVEN_Z_LINK);
        run(&good, &dir.join("out"), ROOMY).unwrap();
        assert_eq!(fs::read(dir.join("out/Game/run.exe")).unwrap(), b"program");
        assert!(run(&good, &dir.join("small"), Limits { bytes: 5, entries: 1000 }).is_err());
        assert!(run(&link, &dir.join("linked"), ROOMY).is_err());
        assert!(!dir.join("linked/Game/link").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unicode_members_stay_inside_and_devices_and_streams_are_refused() {
        assert!(inside("SLUS-20743/replacements/image — копия.dds").is_some());
        for path in ["", "/", "../mal", "safe/../mal", "safe\\..\\mal", r"C:\evil", r"\\server\share",
            "x:alt", "foo/NUL.png", "LPT¹.txt", "a./data", "dir /x", "COM1", "C:relative", "x//file"] {
            assert!(inside(path).is_none(), "{path}");
        }
    }

    #[test]
    fn a_kind_is_read_from_the_bytes_and_not_the_name() {
        let dir = folder("kind");
        for (bytes, expected) in [(&b"PK\x03\x04rest"[..], Some(Kind::Zip)), (b"7z\xbc\xaf\x27\x1c\0\x04", Some(Kind::SevenZ)),
            (b"Rar!\x1a\x07\x01\0", Some(Kind::Rar)), (b"Rar!\x1a\x07\0", Some(Kind::Rar)), (b"MZ", None), (b"", None)] {
            let file = dir.join("game.zip");
            fs::write(&file, bytes).unwrap();
            assert_eq!(kind(&file).unwrap(), expected, "{bytes:?}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_zip_is_unpacked_whole_and_tells_its_progress() {
        let dir = folder("zip");
        let archive = dir.join("a.bin");
        zip_of(&archive, &[("Game/", b""), ("Game/run.exe", b"program"), ("Game/data/é.pak", &[7; 5000])]);
        let last = std::sync::Mutex::new((0, 0));
        unpack(&archive, &dir.join("out"), ROOMY, &AtomicBool::new(false), &|done, total| *last.lock().unwrap() = (done, total)).unwrap();
        assert_eq!(*last.lock().unwrap(), (5007, 5007));
        assert_eq!(fs::read(dir.join("out/Game/data/é.pak")).unwrap(), [7; 5000]);
        assert!(run(&archive, &dir.join("out"), ROOMY).is_err(), "an existing folder is never written into");
        assert!(dir.join("out/Game/run.exe").is_file());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn one_unsafe_name_refuses_the_whole_zip() {
        let dir = folder("unsafe");
        for name in ["../evil.exe", "/etc/evil", "C:/evil.exe", "a/../../evil", "NUL", "aux.txt", "file.txt:stream", "dir./x"] {
            let archive = dir.join("a.zip");
            zip_of(&archive, &[("good.txt", b"good"), (name, b"bad")]);
            assert_eq!(run(&archive, &dir.join("out"), ROOMY).unwrap_err().message(), UNSAFE, "{name}");
            assert!(!dir.join("out").exists() && !dir.join("evil.exe").exists());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_link_in_a_zip_is_refused() {
        let dir = folder("link");
        let archive = dir.join("a.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        zip.add_symlink("saves", "../../elsewhere", SimpleFileOptions::default()).unwrap();
        zip.finish().unwrap();
        assert_eq!(run(&archive, &dir.join("out"), ROOMY).unwrap_err().message(), UNSAFE);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn too_many_bytes_or_files_are_refused_before_the_first_is_written() {
        let dir = folder("limits");
        let archive = dir.join("a.zip");
        zip_of(&archive, &[("a", &[0; 600]), ("b", &[0; 600])]);
        assert!(run(&archive, &dir.join("out"), Limits { bytes: 1000, entries: 10 }).unwrap_err().is(Code::TransferNoSpace));
        assert_eq!(run(&archive, &dir.join("out"), Limits { bytes: 9999, entries: 1 }).unwrap_err().message(), TOO_LARGE);
        assert!(!dir.join("out").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_damaged_archive_leaves_nothing_behind() {
        let dir = folder("damaged");
        let archive = dir.join("a.zip");
        zip_of(&archive, &[("first.txt", b"first"), ("second.txt", b"second file of the archive")]);
        let mut bytes = fs::read(&archive).unwrap();
        fs::write(&archive, &bytes[..bytes.len() / 2]).unwrap();
        assert_eq!(run(&archive, &dir.join("out"), ROOMY).unwrap_err().message(), DAMAGED);
        // One wrong byte in the second file: its checksum catches it after the first was written.
        let at = bytes.windows(10).position(|part| part == b"second.txt").unwrap() + 12;
        bytes[at] ^= 0xff;
        fs::write(&archive, &bytes).unwrap();
        assert!(run(&archive, &dir.join("out"), ROOMY).is_err());
        assert!(!dir.join("out").exists());
        fs::write(&archive, b"<!doctype html>").unwrap();
        assert_eq!(run(&archive, &dir.join("out"), ROOMY).unwrap_err().message(), NOT_AN_ARCHIVE);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_stop_removes_what_was_written() {
        let dir = folder("stop");
        let archive = dir.join("a.zip");
        zip_of(&archive, &[("a", &[1; 400_000]), ("b", &[2; 400_000])]);
        let stop = AtomicBool::new(false);
        let failure = unpack(&archive, &dir.join("out"), ROOMY, &stop, &|_, _| stop.store(true, Ordering::Release)).unwrap_err();
        assert!(failure.is(Code::StoreCanceled) && !dir.join("out").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    /// The zip password bit, in the local header and in the central one.
    #[test]
    fn a_zip_with_a_password_says_so() {
        let dir = folder("password");
        let archive = dir.join("a.zip");
        zip_of(&archive, &[("a.txt", b"secret")]);
        let mut bytes = fs::read(&archive).unwrap();
        for (mark, flags) in [(b"PK\x03\x04", 6), (b"PK\x01\x02", 8)] {
            let at = bytes.windows(4).position(|part| part == mark).unwrap();
            bytes[at + flags] |= 1;
        }
        fs::write(&archive, bytes).unwrap();
        assert_eq!(run(&archive, &dir.join("out"), ROOMY).unwrap_err().message(), PASSWORD);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rar_passwords_are_found_in_the_headers() {
        let rar5 = |headers: &[&[u8]]| {
            let mut bytes = b"Rar!\x1a\x07\x01\0".to_vec();
            for header in headers {
                bytes.extend([0; 4]);
                bytes.push(header.len() as u8);
                bytes.extend(*header);
            }
            io::Cursor::new(bytes)
        };
        let main: &[u8] = &[1, 0, 0];
        assert!(rar_locked(&mut rar5(&[&[4, 0, 0, 0, 0]])).unwrap(), "names hidden");
        assert!(rar_locked(&mut rar5(&[main, &[2, 1, 3, 9, 9, 2, 1, 0]])).unwrap(), "an encrypted file");
        assert!(!rar_locked(&mut rar5(&[main, &[2, 1, 3, 9, 9, 2, 3, 0]])).unwrap(), "another extra record");
        assert!(!rar_locked(&mut rar5(&[main, &[2, 0, 9]])).unwrap());
        assert!(rar_locked(&mut rar5(&[main, &[2, 1, 3, 9, 9, 200, 1, 1]])).is_err(), "a record longer than its header");

        let rar4 = |main: u16, file: u16| {
            let mut bytes = b"Rar!\x1a\x07\0".to_vec();
            for (kind, flags, size) in [(0x73u8, main, 13u16), (0x74, file, 40)] {
                bytes.extend([0, 0, kind]);
                bytes.extend(flags.to_le_bytes());
                bytes.extend(size.to_le_bytes());
                bytes.extend(vec![0; usize::from(size) - 7]);
            }
            io::Cursor::new(bytes)
        };
        assert!(rar_locked(&mut rar4(0x80, 0)).unwrap());
        assert!(rar_locked(&mut rar4(0, 0x04)).unwrap());
        assert!(!rar_locked(&mut rar4(0, 0)).unwrap());
    }
}
