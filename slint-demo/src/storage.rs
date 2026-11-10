use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use windows::{
    Win32::Storage::FileSystem::{
        FILE_SHARE_DELETE, FILE_SHARE_READ, REPLACE_FILE_FLAGS, ReplaceFileW,
    },
    core::PCWSTR,
};

pub fn read(path: &Path) -> io::Result<String> {
    fs::read_to_string(path)
}

fn locked_read(path: &Path) -> io::Result<(File, String)> {
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_DELETE).0)
        .open(path)?;
    let mut content = String::new();
    file.read_to_string(&mut content)?;
    Ok((file, content))
}

fn write_new(path: &Path, content: &str) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(content.as_bytes())?;
    file.sync_all()
}

fn replace(path: &Path, replacement: &Path, backup: &Path) -> io::Result<()> {
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<u16>>()
    };
    let target = wide(path);
    let source = wide(replacement);
    let backup = wide(backup);
    unsafe {
        ReplaceFileW(
            PCWSTR(target.as_ptr()),
            PCWSTR(source.as_ptr()),
            PCWSTR(backup.as_ptr()),
            REPLACE_FILE_FLAGS(0),
            None,
            None,
        )
    }
    .map_err(io::Error::other)
}

pub fn save(path: &Path, content: &str, expected: &str) -> io::Result<PathBuf> {
    let original = match locked_read(path) {
        Ok(locked) => Some(locked),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if original.as_ref().is_some_and(|(_, text)| text == content) {
        return Ok(path.into());
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let extension = path.extension().unwrap_or_default().to_string_lossy();
    let conflict = path.with_file_name(format!("{stem}.conflict-{stamp:x}.{extension}"));
    if original.as_ref().is_none_or(|(_, text)| text != expected) {
        write_new(&conflict, content)?;
        return Ok(conflict);
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temporary = path.with_file_name(format!(".{name}.{stamp:x}.tmp"));
    let backup = path.with_file_name(format!(".{name}.{stamp:x}.backup"));
    write_new(&temporary, content)?;
    replace(path, &temporary, &backup).map_err(|error| {
        io::Error::other(format!(
            "{error}；恢复文件保留在 {} 和 {}",
            temporary.display(),
            backup.display()
        ))
    })?;
    let (_backup_lock, replaced) = locked_read(&backup).map_err(|error| {
        io::Error::other(format!(
            "保存后校验失败：{error}；原版本仍保留在 {}",
            backup.display()
        ))
    })?;
    if replaced == expected {
        fs::remove_file(&backup)?;
        return Ok(path.into());
    }
    // A rename can bypass the writer lock; the atomic replacement's backup preserves that version too.
    write_new(&conflict, content)?;
    let raced = path.with_file_name(format!(".{name}.{stamp:x}.replaced"));
    drop(_backup_lock);
    drop(original);
    replace(path, &backup, &raced).map_err(|error| {
        io::Error::other(format!(
            "{error}；外部版本仍保留在 {}，你的修改在 {}",
            backup.display(),
            conflict.display()
        ))
    })?;
    let (_raced_lock, displaced) = locked_read(&raced)?;
    if displaced == content {
        fs::remove_file(&raced)?;
    } else {
        return Err(io::Error::other(format!(
            "保存期间文件再次变化，已保留 {}；你的修改在 {}",
            raced.display(),
            conflict.display()
        )));
    }
    Ok(conflict)
}
