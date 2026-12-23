use crate::history::{History, hash};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    os::windows::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};
use windows::{
    Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            DELETE, FILE_DISPOSITION_INFO, FILE_GENERIC_READ, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FileDispositionInfo, MoveFileW, REPLACE_FILE_FLAGS, ReplaceFileW,
            SetFileInformationByHandle,
        },
    },
    core::HSTRING,
};

/// One lock for everything that touches the notes folder: saving, sync, the file tree and the
/// image cleanup.
pub(crate) fn lock() -> MutexGuard<'static, ()> {
    static FILES: Mutex<()> = Mutex::new(());
    FILES.lock().unwrap_or_else(|e| e.into_inner())
}

/// A path for calls to Windows itself, which take more than 260 characters in this form only.
pub(crate) fn wide(path: &Path) -> io::Result<HSTRING> {
    let full = std::path::absolute(path)?;
    let text = full.to_string_lossy();
    if full.as_os_str().encode_wide().count() < 240 || text.starts_with(r"\\?\") {
        return Ok(HSTRING::from(path));
    }
    let (prefix, rest) = match text.strip_prefix(r"\\") {
        Some(_) => (r"\\?\UNC\", 2),
        None => (r"\\?\", 0),
    };
    let mut out: Vec<u16> = prefix.encode_utf16().collect();
    out.extend(full.as_os_str().encode_wide().skip(rest));
    Ok(HSTRING::from_wide(&out))
}

fn track(h: &History, path: &Path) -> io::Result<()> {
    if h.root.as_os_str().is_empty() || !h.relative(path)?.starts_with("_external/") {
        return Ok(());
    }
    let registry = h.log.with_file_name("external-image-documents.json");
    let mut paths: Vec<String> = match fs::read(&registry) {
        Ok(bytes) => serde_json::from_slice::<Option<Vec<String>>>(&bytes)?.unwrap_or_default(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    let full = std::path::absolute(path)?.to_string_lossy().into_owned();
    let key = full.to_lowercase();
    if !paths.iter().any(|p| p.to_lowercase() == key) {
        paths.push(full);
        write_atomic(&registry, &serde_json::to_vec(&paths)?)?;
    }
    Ok(())
}

fn strip_bom(data: &[u8]) -> &[u8] {
    data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data)
}

/// Registers external notes beside the sync log for image cleanup.
pub fn read(h: &History, path: &Path) -> io::Result<String> {
    let _guard = lock();
    let data = fs::read(path)?;
    track(h, path)?;
    String::from_utf8(strip_bom(&data).to_vec())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn locked_read(path: &Path) -> io::Result<(File, Vec<u8>)> {
    let mut f = OpenOptions::new()
        .read(true)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_DELETE).0)
        .open(path)?;
    let mut data = Vec::new();
    f.read_to_end(&mut data)?;
    Ok((f, data))
}

pub(crate) fn split_name(path: &Path) -> io::Result<(&str, &str)> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(io::ErrorKind::InvalidInput)?;
    Ok(name.split_at(name.rfind('.').unwrap_or(name.len())))
}

pub(crate) fn is_temporary(name: &str) -> bool {
    let Some((id, ext)) = name
        .strip_prefix(".mdnote-")
        .and_then(|s| s.rsplit_once('.'))
    else {
        return false;
    };
    matches!(ext, "tmp" | "backup" | "replaced")
        && id.split_once('-').is_some_and(|(pid, stamp)| {
            pid.parse::<u32>().is_ok() && u128::from_str_radix(stamp, 16).is_ok()
        })
}

fn temporary(path: &Path, data: &[u8]) -> io::Result<PathBuf> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let tmp = path.with_file_name(format!(".mdnote-{}-{stamp:x}.tmp", std::process::id()));
    let mut f = File::create_new(&tmp)?;
    let result = (|| {
        #[cfg(test)]
        {
            use crate::sync::tests::FAIL_WRITE;
            if FAIL_WRITE.get() > 0 {
                FAIL_WRITE.set(FAIL_WRITE.get() - 1);
                if FAIL_WRITE.get() == 0 {
                    f.write_all(&data[..data.len() / 2])?;
                    return Err(io::Error::from_raw_os_error(112));
                }
            }
        }
        f.write_all(data)?;
        f.sync_all()
    })();
    drop(f);
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    #[cfg(test)]
    crate::sync::tests::checkpoint();
    Ok(tmp)
}

pub(crate) fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = temporary(path, data)?;
    let result = fs::rename(&tmp, path);
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    #[cfg(test)]
    crate::sync::tests::checkpoint();
    result
}

pub(crate) fn create_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = temporary(path, data)?;
    // MoveFileW fails if another writer won creation.
    let result = unsafe { MoveFileW(&wide(&tmp)?, &wide(path)?) };
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    #[cfg(test)]
    crate::sync::tests::checkpoint();
    result.map_err(io::Error::other)
}

pub(crate) fn conflict_path(path: &Path, data: &[u8]) -> io::Result<PathBuf> {
    let (stem, ext) = split_name(path)?;
    Ok(path.with_file_name(format!("{stem}.conflict-{}{ext}", &hash(data)[..16])))
}

pub(crate) fn conflict_copy(path: &Path, data: &[u8]) -> io::Result<PathBuf> {
    let copy = conflict_path(path, data)?;
    if let Err(e) = create_atomic(&copy, data)
        && !fs::read(&copy).is_ok_and(|d| d == data)
    {
        return Err(e);
    }
    Ok(copy)
}

fn replace(path: &Path, source: &Path, backup: &Path) -> io::Result<()> {
    unsafe {
        ReplaceFileW(
            &wide(path)?,
            &wide(source)?,
            &wide(backup)?,
            REPLACE_FILE_FLAGS(0),
            None,
            None,
        )
    }
    .map_err(|e| io::Error::other(format!("{e} ({}, {})", source.display(), backup.display())))?;
    #[cfg(test)]
    crate::sync::tests::checkpoint();
    Ok(())
}

/// Writes into the file itself; false if it was not touched.
fn overwrite(path: &Path, data: &[u8], expected: &[u8]) -> io::Result<bool> {
    let opened = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(path);
    let Ok(mut f) = opened else { return Ok(false) };
    let mut current = Vec::new();
    if f.read_to_end(&mut current).is_err() || current != expected {
        return Ok(false);
    }
    // The space first: a full disk is found out before anything is overwritten.
    f.set_len(data.len().max(expected.len()) as u64)?;
    let mut put = |data: &[u8]| {
        f.rewind()?;
        f.write_all(data)?;
        f.set_len(data.len() as u64)?;
        f.sync_all()
    };
    put(data).map_err(|e| match put(expected) {
        Ok(()) => e,
        Err(back) => io::Error::other(format!("{e}; {back}")),
    })?;
    Ok(true)
}

/// `held` keeps others from writing to the file since it was found to be `expected`.
fn replace_checked(path: &Path, data: &[u8], expected: &[u8], held: File) -> io::Result<PathBuf> {
    let tmp = temporary(path, data)?;
    let backup = tmp.with_extension("backup");
    if let Err(e) = replace(path, &tmp, &backup) {
        // It can fail after the original was moved away.
        if !path.try_exists()? && backup.try_exists()? {
            fs::rename(&backup, path)?;
        }
        // Another program may have the file open in a way that allows writing, but not replacing.
        drop(held);
        let written = overwrite(path, data, expected)
            .map_err(|e| io::Error::other(format!("{e} ({})", tmp.display())))?;
        if path.try_exists()? {
            let _ = fs::remove_file(&tmp);
        }
        return if written { Ok(path.into()) } else { Err(e) };
    }
    let (handle, old) = locked_read(&backup)
        .map_err(|e| io::Error::other(format!("{e} ({})", backup.display())))?;
    if old == expected {
        // The note is saved; what is left of the old one is no reason to say otherwise.
        let _ = fs::remove_file(backup);
        return Ok(path.into());
    }
    // Renaming can bypass the write lock. Restore the actual displaced version.
    drop(handle);
    let copy = conflict_copy(path, data)?;
    let raced = tmp.with_extension("replaced");
    replace(path, &backup, &raced)?;
    let (_handle, displaced) = locked_read(&raced)?;
    if displaced != data {
        return Err(io::Error::other(format!(
            "{} ({})",
            raced.display(),
            copy.display()
        )));
    }
    let _ = fs::remove_file(raced);
    Ok(copy)
}

fn save(h: &History, path: &Path, content: &str, expected: Option<&str>) -> io::Result<PathBuf> {
    let _guard = lock();
    track(h, path)?;
    let data = content.as_bytes();
    let saved = match locked_read(path) {
        Ok((held, current)) => {
            let marked;
            let text = if expected.is_some() {
                strip_bom(&current)
            } else {
                &current
            };
            if text == data {
                return Ok(path.into());
            }
            if expected.is_some_and(|s| s.as_bytes() != text) {
                conflict_copy(path, data)?
            } else {
                h.save(&h.relative(path)?, &current, "before-save")?;
                // `read` took the byte order mark off; the file keeps it.
                let data = if expected.is_some() && text.len() < current.len() {
                    marked = [b"\xef\xbb\xbf", data].concat();
                    &marked
                } else {
                    data
                };
                replace_checked(path, data, &current, held)?
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if expected.is_some() {
                conflict_copy(path, data)?
            } else {
                create_atomic(path, data)?;
                path.to_owned()
            }
        }
        Err(e) => return Err(e),
    };
    if saved != path {
        track(h, &saved)?;
    }
    Ok(saved)
}

/// Keeps what a note that is about to be deleted holds in the program and not on disk.
pub fn keep(h: &History, path: &Path, content: &str) -> io::Result<()> {
    let _guard = lock();
    h.save(&h.relative(path)?, content.as_bytes(), "before-delete")
}

pub fn write(h: &History, path: &Path, content: &str) -> io::Result<()> {
    let saved = save(h, path, content, None)?;
    if saved != path {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            saved.display().to_string(),
        ));
    }
    Ok(())
}

/// Returns the conflict copy's path if the original changed or disappeared.
pub fn write_checked(
    h: &History,
    path: &Path,
    content: &str,
    expected: &str,
) -> io::Result<PathBuf> {
    save(h, path, content, Some(expected))
}

// Called with the editor lock held, after the network operations.
pub(crate) fn apply(
    path: &Path,
    expected: Option<&[u8]>,
    data: Option<&[u8]>,
    snapshot: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let changed = || io::Error::new(io::ErrorKind::AlreadyExists, path.display().to_string());
    let Some(old) = expected else {
        fs::create_dir_all(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        return create_atomic(path, data.ok_or(io::ErrorKind::InvalidInput)?);
    };
    if let Some(data) = data {
        let (held, actual) = locked_read(path)?;
        if actual != old {
            return Err(changed());
        }
        snapshot()?;
        if replace_checked(path, data, old, held)? != path {
            return Err(changed());
        }
    } else {
        // Keep the name stable and delete by handle, not by a second path lookup.
        let mut f = OpenOptions::new()
            .access_mode((FILE_GENERIC_READ | DELETE).0)
            .share_mode(FILE_SHARE_READ.0)
            .open(path)?;
        let mut actual = Vec::new();
        f.read_to_end(&mut actual)?;
        if actual != old {
            return Err(changed());
        }
        snapshot()?;
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        unsafe {
            SetFileInformationByHandle(
                HANDLE(f.as_raw_handle()),
                FileDispositionInfo,
                (&raw const disposition).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        }
        .map_err(io::Error::other)?;
        #[cfg(test)]
        crate::sync::tests::checkpoint();
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::tests::Site;

    #[test]
    fn checked_bom_and_conflict_copy() {
        let s = Site::new();
        let p = s.h.root.join("a.md");
        write(&s.h, &p, "\u{feff}original").unwrap();
        assert_eq!(read(&s.h, &p).unwrap(), "original");
        assert_eq!(write_checked(&s.h, &p, "original", "stale").unwrap(), p);
        assert_eq!(write_checked(&s.h, &p, "disk", "original").unwrap(), p);
        assert_eq!(s.history("a.md"), ["\u{feff}original"]);
        let copy = p.with_file_name("a.conflict-ba7816bf8f01cfea.md");
        for _ in 0..2 {
            assert_eq!(write_checked(&s.h, &p, "abc", "stale").unwrap(), copy);
        }
        assert_eq!(s.local_text("a.md"), "\u{feff}disk");
        assert_eq!(fs::read(&copy).unwrap(), b"abc");
        fs::remove_file(&p).unwrap();
        assert_eq!(write_checked(&s.h, &p, "abc", "").unwrap(), copy);
        assert!(!p.exists());
        fs::write(&copy, "changed").unwrap();
        assert!(write_checked(&s.h, &p, "abc", "").is_err());
        assert_eq!(fs::read(copy).unwrap(), b"changed");
    }

    #[test]
    fn external_note_registry_and_history() {
        let s = Site::new();
        let p = s.h.log.with_file_name("outside.md");
        write(&s.h, &p, "old").unwrap();
        write(&s.h, &p, "new").unwrap();
        let registry = s.h.log.with_file_name("external-image-documents.json");
        assert_eq!(
            serde_json::from_slice::<Vec<PathBuf>>(&fs::read(registry).unwrap()).unwrap(),
            [p]
        );
        assert!(s.h.dir.join("_external").is_dir());
    }

    #[test]
    fn long_paths_can_be_saved() {
        let s = Site::new();
        let p = s.h.root.join(format!("{}.md", "n".repeat(165)));
        write(&s.h, &p, "one").unwrap();
        assert_eq!(write_checked(&s.h, &p, "two", "one").unwrap(), p);
        assert_eq!(fs::read_to_string(&p).unwrap(), "two");
        assert_eq!(s.history(p.file_name().unwrap().to_str().unwrap()), ["one"]);
    }

    #[test]
    fn saves_while_open_elsewhere() {
        let s = Site::new();
        s.local("a.md", "one");
        let p = s.h.root.join("a.md");
        let names = || fs::read_dir(&s.h.root).unwrap().count();
        // How the C runtime opens a file: others may read and write, but not delete.
        let held = OpenOptions::new().read(true).share_mode(3).open(&p).unwrap();
        assert_eq!(write_checked(&s.h, &p, "second", "one").unwrap(), p);
        assert_eq!(write_checked(&s.h, &p, "3", "second").unwrap(), p);
        assert_eq!((fs::read_to_string(&p).unwrap().as_str(), names()), ("3", 1));
        drop(held);
        // Nobody may write: an error, and nothing is left behind.
        let held = OpenOptions::new().read(true).share_mode(1).open(&p).unwrap();
        assert!(write_checked(&s.h, &p, "4", "3").is_err());
        assert_eq!((fs::read_to_string(&p).unwrap().as_str(), names()), ("3", 1));
        drop(held);
    }

    #[test]
    fn rename_bypassing_writer_lock_restores_external_edit() {
        let s = Site::new();
        let p = s.h.root.join("a.md");
        s.local("a.md", "first");
        let (held, old) = locked_read(&p).unwrap();
        s.local("race", "external");
        fs::rename(p.with_file_name("race"), &p).unwrap();
        let copy = replace_checked(&p, b"mine", &old, held).unwrap();
        assert_ne!(p, copy);
        assert_eq!(fs::read(&p).unwrap(), b"external");
        assert_eq!(fs::read(copy).unwrap(), b"mine");
    }
}
