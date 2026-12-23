use crate::i18n::Lang;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, Read, Write},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{self, Command, Stdio},
    thread,
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::*,
        Storage::FileSystem::{FILE_SHARE_READ, MoveFileW},
        System::Threading::*,
    },
    core::HSTRING,
};

const STAGED: &str = "MDNote.update.exe";

fn version_parts(v: &str) -> Option<Vec<u64>> {
    let mut parts: Vec<_> = v
        .strip_prefix(['v', 'V'])
        .unwrap_or(v)
        .trim()
        .split('.')
        .map(|p| {
            p[..p.bytes().take_while(u8::is_ascii_digit).count()]
                .parse()
                .ok()
        })
        .collect::<Option<_>>()?;
    while parts.last() == Some(&0) {
        parts.pop();
    }
    Some(parts)
}
pub fn newer_version(remote: &str, current: &str) -> bool {
    matches!((version_parts(remote),version_parts(current)),(Some(r),Some(c)) if r>c)
}

pub fn dirty_git_worktree(dir: &Path) -> bool {
    let Ok(mut child) = Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(dir)
        .args(["status", "--porcelain"])
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let Some(mut stdout) = child.stdout.take() else {
        return false;
    };
    let read = thread::spawn(move || io::copy(&mut stdout, &mut io::sink()));
    if unsafe { WaitForSingleObject(HANDLE(child.as_raw_handle()), 3000) } != WAIT_OBJECT_0 {
        let _ = child.kill();
        let _ = child.wait();
        return false;
    }
    child.wait().is_ok_and(|s| s.success()) && matches!(read.join(),Ok(Ok(n)) if n>0)
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Asset {
    name: String,
    browser_download_url: String,
    digest: String,
    size: u64,
}

#[derive(Debug)]
pub struct ReadyUpdate {
    pub version: String,
    staged: PathBuf,
    digest: String,
    size: u64,
}
impl ReadyUpdate {
    pub fn staged(&self) -> &Path {
        &self.staged
    }
}

fn get(url: &str, current: &str, metadata: bool) -> io::Result<ureq::Body> {
    let mut config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(if metadata { 30 } else { 1800 })));
    if url.starts_with("http://127.0.0.1:") {
        config = config.proxy(None);
    }
    let agent = ureq::Agent::new_with_config(config.build());
    let mut request = agent
        .get(url)
        .header("User-Agent", format!("MDNote/{current}"));
    if metadata {
        request = request.header("Accept", "application/vnd.github+json");
    }
    let response = request.call().map_err(io::Error::other)?;
    if response.status() != 200 {
        return Err(io::Error::other(format!("HTTP {}", response.status())));
    }
    Ok(response.into_body())
}

/// Persist last_check even on a download error. Only a decoded release advances it.
pub fn check_for_updates_daily(
    url: &str,
    exe: &Path,
    current: &str,
    last_check: &mut String,
    lang: Lang,
) -> io::Result<Option<ReadyUpdate>> {
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    if *last_check == today || dirty_git_worktree(directory(exe)?) {
        return Ok(None);
    }
    let bytes = get(url, current, true)?
        .with_config()
        .limit(2 << 20)
        .read_to_vec()
        .map_err(io::Error::other)?;
    let release: Release = serde_json::from_slice(&bytes)?;
    *last_check = today;
    if release.draft || release.prerelease || !newer_version(&release.tag_name, current) {
        return Ok(None);
    }
    let Some(asset) = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("MDNote.exe") && !a.browser_download_url.is_empty())
    else {
        return Ok(None);
    };
    let version = release
        .tag_name
        .strip_prefix('v')
        .unwrap_or(&release.tag_name);
    if version.contains(['/', '\\', ':', '\0']) {
        return Err(io::Error::other(
            lang.pick("无效的版本号", "Invalid release tag"),
        ));
    }
    let part = exe.with_file_name(format!(".MDNote-update-{version}.part"));
    let staged = exe.with_file_name(STAGED);
    validate_pair(exe, &staged)?;
    download_update_to(asset, current, &part, &staged, lang)?;
    Ok(Some(ReadyUpdate {
        version: version.into(),
        staged,
        digest: asset.digest.clone(),
        size: asset.size,
    }))
}

fn verify(
    mut reader: impl Read,
    mut output: impl Write,
    size: u64,
    digest: &str,
    lang: Lang,
) -> io::Result<()> {
    let mut hash = Sha256::new();
    let mut buf = [0; 65536];
    let mut written = 0;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        written += n as u64;
        if written > size {
            break;
        }
        output.write_all(&buf[..n])?;
        hash.update(&buf[..n]);
    }
    if size == 0 || written != size {
        return Err(io::Error::other(
            lang.pick("下载文件大小不匹配", "download size mismatch"),
        ));
    }
    if !digest.split_once(':').is_some_and(|(algorithm, expected)| {
        algorithm.eq_ignore_ascii_case("sha256")
            && expected
                .trim()
                .eq_ignore_ascii_case(&format!("{:x}", hash.finalize()))
    }) {
        return Err(io::Error::other(
            lang.pick("下载文件 SHA-256 不匹配", "download SHA-256 mismatch"),
        ));
    }
    Ok(())
}

fn download_update_to(
    asset: &Asset,
    current: &str,
    part: &Path,
    staged: &Path,
    lang: Lang,
) -> io::Result<()> {
    let mut body = get(&asset.browser_download_url, current, false)?;
    // An interrupted download can leave the reserved part name behind.
    if let Err(e) = fs::remove_file(part) {
        if e.kind() != io::ErrorKind::NotFound {
            return Err(e);
        }
    }
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(part)?;
    let result = verify(body.as_reader(), &mut file, asset.size, &asset.digest, lang)
        .and_then(|_| file.sync_all());
    drop(file);
    result
        .and_then(|_| fs::rename(part, staged))
        .inspect_err(|_| {
            let _ = fs::remove_file(part);
        })
}

fn directory(exe: &Path) -> io::Result<&Path> {
    exe.parent()
        .filter(|_| exe.is_absolute())
        .ok_or_else(|| io::ErrorKind::InvalidInput.into())
}
fn validate_pair(current: &Path, staged: &Path) -> io::Result<()> {
    if directory(current)? != directory(staged)?
        || staged.file_name() != Some(STAGED.as_ref())
        || !current
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        || current
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case(STAGED))
        || current
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}

fn old_path(current: &Path) -> PathBuf {
    let mut old = current.as_os_str().to_owned();
    old.push(".old");
    old.into()
}

/// Quit the caller only after this succeeds.
pub fn apply_update(current: &Path, ready: &ReadyUpdate, lang: Lang) -> io::Result<()> {
    validate_pair(current, &ready.staged)?;
    if dirty_git_worktree(directory(current)?) {
        return Err(io::Error::other(
            lang.pick("工作区有未提交的更改", "Git worktree has changes"),
        ));
    }
    let staged = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(&ready.staged)?;
    verify(&staged, io::sink(), ready.size, &ready.digest, lang)?;
    Command::new(&ready.staged)
        .arg("--apply-update")
        .arg(process::id().to_string())
        .arg(current)
        .arg(&ready.staged)
        .creation_flags(DETACHED_PROCESS.0)
        .spawn()?;
    Ok(())
}

// Unlike fs::rename, MoveFileW cannot overwrite a competing backup or restore.
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    unsafe {
        MoveFileW(
            &HSTRING::from(from.as_os_str()),
            &HSTRING::from(to.as_os_str()),
        )?;
    }
    Ok(())
}

fn replace(
    current: &Path,
    staged: &Path,
    start: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let old = old_path(current);
    let mut src = File::open(staged)?;
    // Left by an update whose clean-up did not come about.
    match fs::remove_file(&old) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    move_new(current, &old)?;
    let mut created = false;
    let result = (|| {
        let mut dst = File::create_new(current)?;
        created = true;
        io::copy(&mut src, &mut dst)?;
        dst.sync_all()?;
        drop(dst);
        start(&old)
    })();
    if let Err(err) = result {
        if created {
            fs::remove_file(current)?;
        }
        move_new(&old, current)?;
        return Err(err);
    }
    Ok(())
}

/// Pass full argv before acquiring the instance lock. Exit on true or error.
pub fn run_update_helper(exe: &Path, args: &[OsString]) -> io::Result<bool> {
    if !args.get(1).is_some_and(|a| a == "--apply-update") {
        return Ok(false);
    }
    let [_, _, pid, current, staged] = args else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let current = Path::new(current);
    let staged = Path::new(staged);
    validate_pair(current, staged)?;
    let pid = pid
        .to_str()
        .and_then(|p| p.parse::<u32>().ok())
        .filter(|p| *p != 0 && *p != process::id())
        .ok_or(io::ErrorKind::InvalidInput)?;
    if staged != exe {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    unsafe {
        match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(handle) => {
                let wait = WaitForSingleObject(handle, INFINITE);
                CloseHandle(handle)?;
                if wait != WAIT_OBJECT_0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => {}
            Err(e) => return Err(e.into()),
        }
    }
    replace(current, staged, |old| {
        Command::new(current)
            .arg("--cleanup-update")
            .arg(staged)
            .arg(old)
            .creation_flags(DETACHED_PROCESS.0)
            .spawn()?;
        Ok(())
    })?;
    Ok(true)
}

pub fn cleanup_update_files(exe: &Path, args: &[OsString]) -> io::Result<()> {
    let [_, flag, staged, old] = args else {
        return Ok(());
    };
    if flag != "--cleanup-update" {
        return Ok(());
    }
    let staged = Path::new(staged);
    validate_pair(exe, staged)?;
    if Path::new(old) != old_path(exe) || !exe.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    for path in [Path::new(old), staged] {
        for attempt in 1..=20 {
            match fs::remove_file(path) {
                Ok(()) => break,
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(e) if attempt == 20 => return Err(e),
                Err(_) => thread::sleep(Duration::from_millis(250)),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
    };
    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mdnote-{name}-{}", process::id()));
        fs::create_dir(&dir).unwrap();
        dir
    }
    fn server(body: &[u8]) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let body = body.to_owned();
        thread::spawn(move || {
            let (mut c, _) = listener.accept().unwrap();
            for line in BufReader::new(&c).lines() {
                if line.unwrap().is_empty() {
                    break;
                }
            }
            write!(
                c,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            c.write_all(&body).unwrap();
        });
        url
    }
    #[test]
    fn newer_version() {
        for (r, c, want) in [
            ("v1.5", "1.5", false),
            ("v1.7.7", "1.7.7", false),
            ("1.7.7", "v1.7.7", false),
            ("v1.6", "1.5", true),
            ("1.10", "1.9", true),
            ("2.0", "1.99.99", true),
            ("1.5.0", "1.5", false),
            ("1.4.9", "1.5", false),
            ("invalid", "1.5", false),
            ("V3.0-beta", "2.5", true),
        ] {
            assert_eq!(super::newer_version(r, c), want, "{r} vs {c}");
        }
    }
    #[test]
    fn download_update_to_verifies_digest() {
        let dir = temp("digest");
        let part = dir.join("update.part");
        let staged = dir.join("update.exe");
        let payload = b"replacement executable bytes";
        fs::write(&part, b"incomplete").unwrap();
        let mut asset = Asset {
            name: "MDNote.exe".into(),
            browser_download_url: server(payload),
            size: payload.len() as u64,
            digest: format!("sha256:{:x}", Sha256::digest(payload)),
        };
        download_update_to(&asset, "2.5", &part, &staged, Lang::En).unwrap();
        assert_eq!(fs::read(staged).unwrap(), payload);
        let bad = dir.join("bad.exe");
        for (size, digest) in [
            (asset.size, "sha256:deadbeef".into()),
            (asset.size + 1, asset.digest.clone()),
            (asset.size, String::new()),
        ] {
            asset.browser_download_url = server(payload);
            asset.digest = digest;
            asset.size = size;
            assert!(download_update_to(&asset, "2.5", &part, &bad, Lang::En).is_err());
            assert!(!bad.exists() && !part.exists());
        }
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn daily_release_filter_and_staging() {
        let dir = temp("daily");
        let exe = dir.join("MDNote.exe");
        let mut date = String::new();
        assert!(check_for_updates_daily(&server(b"{"), &exe, "2.5", &mut date, Lang::Zh).is_err());
        assert!(date.is_empty());
        let payload = b"new";
        let mut release = serde_json::json!({"tag_name":"v3.0","assets":[{"name":"MDNote.exe","browser_download_url":"http://127.0.0.1:1","size":3,"digest":format!("sha256:{:x}",Sha256::digest(payload))}]});
        for flag in ["draft", "prerelease", "name"] {
            let mut ignored = release.clone();
            if flag == "name" {
                ignored["assets"][0]["name"] = "other.exe".into()
            } else {
                ignored[flag] = true.into()
            }
            let url = server(ignored.to_string().as_bytes());
            assert!(
                check_for_updates_daily(&url, &exe, "2.5", &mut date, Lang::En)
                    .unwrap()
                    .is_none()
            );
            assert!(!date.is_empty());
            assert!(
                check_for_updates_daily(&url, &exe, "2.5", &mut date, Lang::En)
                    .unwrap()
                    .is_none()
            );
            date.clear();
        }
        release["assets"][0]["browser_download_url"] = server(payload).into();
        let url = server(release.to_string().as_bytes());
        let ready = check_for_updates_daily(&url, &exe, "2.5", &mut date, Lang::En)
            .unwrap()
            .unwrap();
        assert_eq!(ready.version, "3.0");
        assert_eq!(ready.staged(), dir.join(STAGED));
        assert_eq!(fs::read(ready.staged()).unwrap(), payload);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn replacement_rollback_and_cleanup() {
        let dir = temp("replace");
        let exe = dir.join("MDNote.exe");
        let staged = dir.join(STAGED);
        let old = old_path(&exe);
        fs::write(&exe, b"old").unwrap();
        assert!(replace(&exe, &staged, |_| panic!()).is_err());
        assert_eq!(fs::read(&exe).unwrap(), b"old");
        fs::write(&staged, b"new").unwrap();
        assert!(
            replace(&exe, &staged, |_| Err(
                io::ErrorKind::PermissionDenied.into()
            ))
            .is_err()
        );
        assert_eq!(fs::read(&exe).unwrap(), b"old");
        let args = [
            staged.clone().into_os_string(),
            "--apply-update".into(),
            "0".into(),
            exe.clone().into_os_string(),
            staged.clone().into_os_string(),
        ];
        assert!(run_update_helper(&staged, &args).is_err());
        replace(&exe, &staged, |backup| {
            assert_eq!(fs::read(backup)?, b"old");
            assert_eq!(fs::read(&exe)?, b"new");
            Ok(())
        })
        .unwrap();
        // A backup that was left over is in nobody's way.
        fs::write(&exe, b"newer").unwrap();
        replace(&exe, &staged, |backup| {
            assert_eq!(fs::read(backup)?, b"newer");
            Ok(())
        })
        .unwrap();
        let mut cleanup = [
            exe.clone().into_os_string(),
            "--cleanup-update".into(),
            staged.clone().into_os_string(),
            exe.clone().into_os_string(),
        ];
        assert!(cleanup_update_files(&exe, &cleanup).is_err());
        cleanup[3] = old.clone().into_os_string();
        cleanup_update_files(&exe, &cleanup).unwrap();
        assert!(!old.exists() && !staged.exists());
        assert_eq!(fs::read(&exe).unwrap(), b"new");
        fs::remove_dir_all(dir).unwrap();
    }
}
