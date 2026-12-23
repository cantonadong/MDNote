use crate::{
    digest::Challenge,
    history::{History, hash},
    i18n::Lang,
    notes,
};
use base64::prelude::*;
use chrono::{DateTime, SecondsFormat, Utc};
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use quick_xml::{Reader, events::Event};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
    sync::Mutex,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use ureq::http::{Request, Response};

pub struct Remote {
    pub url: String,
    pub username: String,
    pub password: String,
    pub lang: Lang,
    /// Per request. None uses 30 seconds for sync and 15 for OPTIONS.
    pub timeout: Option<Duration>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncResult {
    pub success: bool,
    pub message: String,
    pub files_synced: usize,
    pub errors: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    synced_mod_time: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    synced_hash: String,
}
type Manifest = BTreeMap<String, Entry>;

fn load(path: &Path) -> io::Result<(Manifest, Vec<u8>)> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    let mut m: Manifest = serde_json::from_slice(&bytes).unwrap_or_default();
    if m.iter().any(|(path, e)| {
        !path.split('/').all(valid_name)
            || DateTime::parse_from_rfc3339(&e.synced_mod_time).is_err()
            || (!e.synced_hash.is_empty()
                && (e.synced_hash.len() != 64
                    || !e.synced_hash.bytes().all(|c| c.is_ascii_hexdigit())))
    }) {
        m.clear();
    }
    Ok((m, bytes))
}

/// Whose the sync record is: deletions are told from it, so it must not be used for another
/// notes folder or account.
fn owner(root: &Path, url: &str, username: &str) -> io::Result<String> {
    let root = std::path::absolute(root)?.to_string_lossy().to_lowercase();
    Ok(hash(format!("{root}\n{}\n{username}", url.trim().trim_end_matches('/')).as_bytes()))
}

/// Takes over the record of 2.5, which does not say whose it is. To be called with the settings it
/// was made with, before any of them can be changed.
pub fn claim(manifest: &Path, root: &Path, url: &str, username: &str) -> io::Result<()> {
    let path = manifest.with_extension("owner");
    if manifest.try_exists()? && !path.try_exists()? {
        notes::write_atomic(&path, owner(root, url, username)?.as_bytes())?;
    }
    Ok(())
}

/// The notes folder was moved as it is, so its sync record stays good.
pub fn root_moved(manifest: &Path, old: &Path, new: &Path, url: &str, username: &str) -> io::Result<()> {
    let path = manifest.with_extension("owner");
    if fs::read_to_string(&path).is_ok_and(|s| owner(old, url, username).is_ok_and(|o| o == s)) {
        notes::write_atomic(&path, owner(new, url, username)?.as_bytes())?;
    }
    Ok(())
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// The name as Windows compares it: letter by letter, so `ß` is not `SS`.
fn folded(rel: &str) -> String {
    let one = |c: char| {
        let mut upper = c.to_uppercase();
        if upper.len() == 1 { upper.next().unwrap_or(c) } else { c }
    };
    rel.chars().map(one).collect()
}

fn valid_name(s: &str) -> bool {
    let stem = s
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_uppercase();
    !s.is_empty()
        && !s.ends_with([' ', '.'])
        && !s.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        && !s.chars().any(char::is_control)
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix)
                .is_some_and(|n| n.chars().count() == 1 && "123456789¹²³".contains(n))
        })
}

fn walk_local(root: &Path) -> Result<BTreeSet<String>, String> {
    let mut files = BTreeSet::new();
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).map_err(err)? {
            let entry = entry.map_err(err)?;
            let p = entry.path();
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| p.display().to_string())?;
            if notes::is_temporary(&name) {
                continue;
            }
            let meta = fs::symlink_metadata(&p).map_err(err)?;
            // Cloud placeholders are reparse points too, but ordinary files to us.
            if meta.file_type().is_symlink() || !valid_name(&name) {
                return Err(p.display().to_string());
            }
            if meta.is_dir() {
                dirs.push(p);
                continue;
            }
            files.insert(
                p.strip_prefix(root)
                    .map_err(err)?
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
    }
    Ok(files)
}

#[derive(Default)]
struct Info {
    dir: bool,
    etag: String,
    modified: Option<DateTime<Utc>>,
}

fn href_path(href: &str) -> Result<String, String> {
    let raw = match href.split_once("://") {
        Some((_, rest)) => rest.find('/').map_or("", |i| &rest[i..]),
        None => href,
    };
    let raw = raw.split(['?', '#']).next().unwrap_or_default().trim_end_matches('/');
    if raw.to_ascii_lowercase().contains("%2f") {
        return Err(href.to_owned());
    }
    Ok(percent_decode_str(raw)
        .decode_utf8()
        .map_err(err)?
        .into_owned())
}

// Require the collection's own response and a complete multistatus before using omissions.
fn parse_list(bytes: &[u8], target: &str) -> Result<BTreeMap<String, Info>, String> {
    let target = href_path(target)?;
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().expand_empty_elements = true;
    let mut out = BTreeMap::new();
    let mut href = None;
    let mut info = Info::default();
    let mut props = Info::default();
    let mut propstat = false;
    let mut ok = false;
    let mut valid = false;
    let mut response = false;
    let mut done = false;
    let bad = "Invalid WebDAV multistatus";
    loop {
        match reader.read_event().map_err(err)? {
            Event::Start(e) => match e.local_name().as_ref() {
                b"response" => {
                    if response || done {
                        return Err(bad.into());
                    }
                    response = true;
                    valid = false;
                    info = Info::default();
                }
                b"propstat" => {
                    propstat = true;
                    ok = false;
                    props = Info::default();
                }
                b"collection" => props.dir = true,
                tag @ (b"href" | b"getlastmodified" | b"getetag" | b"status") => {
                    let text = reader.read_text(e.name()).map_err(err)?;
                    let value = quick_xml::escape::unescape(text.trim()).map_err(err)?;
                    match tag {
                        b"href" if !propstat && response => href = Some(href_path(&value)?),
                        b"getetag" => props.etag = value.into_owned(),
                        b"getlastmodified" => {
                            props.modified = DateTime::parse_from_rfc2822(&value)
                                .ok()
                                .map(|t| t.to_utc())
                        }
                        b"status" => {
                            ok = value.split_whitespace().nth(1) == Some("200");
                            if !ok && !propstat {
                                return Err(value.into_owned());
                            }
                        }
                        _ => (),
                    }
                }
                _ => (),
            },
            Event::End(e) => match e.local_name().as_ref() {
                b"propstat" => {
                    propstat = false;
                    if ok {
                        valid = true;
                        info.dir |= props.dir;
                        if !props.etag.is_empty() {
                            info.etag = std::mem::take(&mut props.etag);
                        }
                        if props.modified.is_some() {
                            info.modified = props.modified;
                        }
                    }
                }
                b"response" => {
                    if !response || !valid {
                        return Err(bad.into());
                    }
                    response = false;
                    let path = href.take().ok_or(bad)?;
                    let name = if path == target {
                        ""
                    } else {
                        let n = path
                            .strip_prefix(&target)
                            .and_then(|s| s.strip_prefix('/'))
                            .ok_or(bad)?;
                        if n.contains('/') {
                            return Err(bad.into());
                        }
                        n
                    };
                    if out
                        .insert(name.to_owned(), std::mem::take(&mut info))
                        .is_some()
                    {
                        return Err(bad.into());
                    }
                }
                b"multistatus" => done = true,
                _ => (),
            },
            Event::Eof => break,
            _ => (),
        }
    }
    if !done || response || !out.contains_key("") {
        return Err(bad.into());
    }
    Ok(out)
}

/// How the server wants to be told who it is.
enum Auth {
    /// Not known yet. Asked first where a password could be listened to, as 2.5 always did.
    Unknown,
    Basic,
    Digest(Challenge),
}

struct Dav<'a> {
    agent: ureq::Agent,
    auth: RefCell<Auth>,
    username: String,
    password: String,
    base: String,
    lang: Lang,
    cancel: &'a AtomicBool,
}

fn status(method: &str, code: u16) -> String {
    format!("{method} HTTP {code}")
}

impl<'a> Dav<'a> {
    fn new(remote: &Remote, cancel: &'a AtomicBool, seconds: u64) -> Self {
        let agent = ureq::Agent::config_builder()
            .allow_non_standard_methods(true)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(remote.timeout.unwrap_or(Duration::from_secs(seconds))))
            .proxy(None)
            .build()
            .into();
        let base = remote.url.trim().trim_end_matches('/').to_owned();
        let open = !base.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://"));
        Self {
            agent,
            auth: RefCell::new(if open { Auth::Unknown } else { Auth::Basic }),
            username: remote.username.clone(),
            password: remote.password.clone(),
            base,
            lang: remote.lang,
            cancel,
        }
    }

    fn check(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(self.lang.pick("同步已取消", "Sync cancelled").into());
        }
        Ok(())
    }

    fn url(&self, rel: &str) -> String {
        const ESCAPE: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
            .remove(b'.')
            .remove(b'-')
            .remove(b'_')
            .remove(b'~');
        let mut url = format!("{}/MDNote", self.base);
        for name in rel.split('/').filter(|s| !s.is_empty()) {
            url.push('/');
            url.push_str(&utf8_percent_encode(name, ESCAPE).to_string());
        }
        url
    }

    fn request(
        &self,
        method: &str,
        url: &str,
        header: Option<(&str, &str)>,
        body: Option<&[u8]>,
    ) -> Result<Response<ureq::Body>, String> {
        self.check()?;
        let mut response = self.send(method, url, header, body)?;
        // Once more, the way the server asks for. A digest challenge can also have run out.
        for _ in 0..2 {
            if response.status().as_u16() != 401 {
                break;
            }
            let asked = response.headers().get_all("www-authenticate").iter();
            let digest = asked.filter_map(|v| Challenge::new(v.to_str().ok()?)).next();
            let mut auth = self.auth.borrow_mut();
            *auth = match (&*auth, digest) {
                (_, Some(challenge)) => Auth::Digest(challenge),
                (Auth::Unknown, None) => Auth::Basic,
                _ => break,
            };
            drop(auth);
            self.check()?;
            response = self.send(method, url, header, body)?;
        }
        #[cfg(test)]
        tests::checkpoint();
        Ok(response)
    }

    fn send(
        &self,
        method: &str,
        url: &str,
        header: Option<(&str, &str)>,
        body: Option<&[u8]>,
    ) -> Result<Response<ureq::Body>, String> {
        let mut request = Request::builder()
            .method(method)
            .uri(url)
            .header("Accept-Encoding", "identity");
        let auth = match &mut *self.auth.borrow_mut() {
            Auth::Unknown => None,
            Auth::Basic => Some(format!(
                "Basic {}",
                BASE64_STANDARD.encode(format!("{}:{}", self.username, self.password))
            )),
            Auth::Digest(challenge) => {
                let path = url.split_once("://").map_or(url, |(_, rest)| rest.find('/').map_or("/", |i| &rest[i..]));
                Some(challenge.answer(method, path, &self.username, &self.password).map_err(err)?)
            }
        };
        if let Some(auth) = auth {
            request = request.header("Authorization", auth);
        }
        if let Some((key, value)) = header {
            request = request.header(key, value);
        }
        if method == "PROPFIND" {
            request = request.header("Content-Type", "application/xml; charset=utf-8");
        }
        match body {
            Some(data) => self.agent.run(request.body(data).map_err(err)?),
            None => self.agent.run(request.body(()).map_err(err)?),
        }
        .map_err(err)
    }

    fn bytes(&self, mut r: Response<ureq::Body>) -> Result<Vec<u8>, String> {
        let len = r
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok()?.parse::<usize>().ok());
        let data = r
            .body_mut()
            .with_config()
            .limit(u64::MAX)
            .read_to_vec()
            .map_err(err)?;
        if len.is_some_and(|n| n != data.len()) {
            return Err(self.lang.pick("响应不完整", "Incomplete response").into());
        }
        self.check()?;
        Ok(data)
    }

    fn get(&self, rel: &str) -> Result<Option<Vec<u8>>, String> {
        let r = self.request("GET", &self.url(rel), None, None)?;
        match r.status().as_u16() {
            200 => self.bytes(r).map(Some),
            404 => Ok(None),
            n => Err(status("GET", n)),
        }
    }

    fn props(&self, rel: &str, dir: bool) -> Result<Option<BTreeMap<String, Info>>, String> {
        let mut url = self.url(rel);
        if dir {
            url.push('/');
        }
        let xml=br#"<D:propfind xmlns:D="DAV:"><D:prop><D:resourcetype/><D:getetag/><D:getlastmodified/></D:prop></D:propfind>"#;
        let r = self.request(
            "PROPFIND",
            &url,
            Some(("Depth", if dir { "1" } else { "0" })),
            Some(xml),
        )?;
        match r.status().as_u16() {
            207 => parse_list(&self.bytes(r)?, &url).map(Some),
            404 => Ok(None),
            n => Err(status("PROPFIND", n)),
        }
    }

    fn stat(&self, rel: &str) -> Result<Info, String> {
        self.props(rel, false)?
            .and_then(|mut m| m.remove(""))
            .filter(|i| !i.dir)
            .ok_or_else(|| format!("PROPFIND {rel}"))
    }

    fn mkdir(&self, dir: &str) -> Result<(), String> {
        let r = self.request("MKCOL", &self.url(dir), None, None)?;
        match r.status().as_u16() {
            201 | 405 => Ok(()),
            n => Err(status("MKCOL", n)),
        }
    }

    /// The cloud's files, and the names that cannot exist here.
    fn walk(&self, known: bool) -> Result<(BTreeMap<String, Info>, Vec<String>), String> {
        let mut files = BTreeMap::new();
        let mut unusable = Vec::new();
        let mut dirs = vec![String::new()];
        while let Some(dir) = dirs.pop() {
            let mut list = self.props(&dir, true)?;
            if list.is_none() && dir.is_empty() && !known {
                self.mkdir("")?;
                list = self.props("", true)?;
            }
            let mut list = list.ok_or_else(|| status("PROPFIND", 404))?;
            if !list.remove("").is_some_and(|d| d.dir) {
                return Err(self.url(&dir));
            }
            for (name, info) in list {
                let rel = if dir.is_empty() {
                    name
                } else {
                    format!("{dir}/{name}")
                };
                if !rel.rsplit('/').next().is_some_and(valid_name) {
                    unusable.push(rel);
                } else if info.dir {
                    dirs.push(rel);
                } else {
                    files.insert(rel, info);
                }
            }
        }
        Ok((files, unusable))
    }
}

pub fn test_connection(remote: &Remote) -> Result<(), String> {
    let cancel = AtomicBool::new(false);
    let dav = Dav::new(remote, &cancel, 15);
    if dav.base.is_empty() || remote.username.is_empty() || remote.password.is_empty() {
        return Err(remote
            .lang
            .pick(
                "请填写地址、用户名和密码",
                "Enter the URL, username, and password",
            )
            .into());
    }
    dav.request("OPTIONS", &format!("{}/", dav.base), None, None)
        .and_then(|r| {
            if r.status().is_success() {
                Ok(())
            } else {
                Err(status("OPTIONS", r.status().as_u16()))
            }
        })
        .map_err(|e| {
            format!(
                "{}{e}",
                remote.lang.pick("连接失败：", "Connection failed: ")
            )
        })
}

struct Pass<'a> {
    dav: Dav<'a>,
    username: &'a str,
    h: &'a History,
    protected: &'a dyn Fn(&Path) -> bool,
    open: &'a [String],
    manifest: Manifest,
    synced: usize,
    errors: Vec<String>,
}

fn snapshot(h: &History, rel: &str, data: &[u8], reason: &str, lang: Lang) -> io::Result<()> {
    h.save(rel, data, reason).map_err(|e| {
        io::Error::other(format!(
            "{}{e}",
            lang.pick("保留本地历史副本失败：", "keep local history copy: ")
        ))
    })
}

impl Pass<'_> {
    fn agree(&mut self, rel: &str, data: &[u8], info: &Info) {
        self.manifest.insert(
            rel.into(),
            Entry {
                synced_hash: hash(data),
                synced_mod_time: info
                    .modified
                    .map(|mt| mt.to_rfc3339_opts(SecondsFormat::Secs, true))
                    .unwrap_or_else(|| "0001-01-01T00:00:00Z".into()),
            },
        );
    }

    fn check_protected(&self, path: &Path) -> Result<(), String> {
        self.dav.check()?;
        if (self.protected)(path) {
            return Err(self
                .dav
                .lang
                .pick(
                    "笔记有未保存的修改，已跳过",
                    "Skipped note with unsaved changes",
                )
                .into());
        }
        Ok(())
    }

    fn changed(&self) -> String {
        self.dav
            .lang
            .pick(
                "同步期间云端文件已更改，请重试",
                "cloud file changed during sync; retry sync",
            )
            .into()
    }

    fn cloud(&mut self, rel: &str, old: Option<&[u8]>, new: Option<&[u8]>) -> Result<(), String> {
        let dav = &self.dav;
        let method = if new.is_some() { "PUT" } else { "DELETE" };
        let tag;
        let condition = if let Some(old) = old {
            tag = dav.stat(rel)?.etag;
            if dav.get(rel)?.as_deref() != Some(old) {
                return Err(self.changed());
            }
            if tag.is_empty() || tag.starts_with("W/") {
                return Err(dav
                    .lang
                    .pick(
                        "云端未提供强 ETag，已跳过写入",
                        "cloud server did not provide a strong ETag; write skipped",
                    )
                    .into());
            }
            snapshot(
                self.h,
                rel,
                old,
                if new.is_some() {
                    "cloud-before-upload"
                } else {
                    "cloud-before-delete"
                },
                dav.lang,
            )
            .map_err(err)?;
            ("If-Match", tag.as_str())
        } else {
            if let Some(data) = dav.get(rel)? {
                if Some(data.as_slice()) != new {
                    return Err(self.changed());
                }
                let info = dav.stat(rel)?;
                self.agree(rel, &data, &info);
                return Ok(());
            }
            for (i, _) in rel.match_indices('/') {
                dav.mkdir(&rel[..i])?;
            }
            ("If-None-Match", "*")
        };
        if new.is_none() {
            let path = self.h.root.join(rel);
            let _guard = notes::lock();
            self.check_protected(&path)?;
            if path.try_exists().map_err(err)? {
                return Err(path.display().to_string());
            }
        }
        let r = dav.request(method, &dav.url(rel), Some(condition), new)?;
        if !matches!(r.status().as_u16(), 200 | 201 | 204) {
            return Err(status(method, r.status().as_u16()));
        }
        if let Some(data) = new {
            let info = dav.stat(rel)?;
            self.agree(rel, data, &info);
            self.h.record("upload", rel, old, new, "");
        } else {
            self.manifest.remove(rel);
            self.h.record("delete-cloud", rel, old, None, "");
        }
        Ok(())
    }

    fn conflict(&mut self, rel: &str, data: &[u8]) -> Result<(), String> {
        let path = self.h.root.join(rel);
        let copy = {
            let _guard = notes::lock();
            self.check_protected(&path)?;
            // A partial PUT can itself have been reconciled as a conflict first.
            let first = notes::conflict_path(&path, data).map_err(err)?;
            let mut candidate = first.clone();
            loop {
                match fs::read(&candidate) {
                    Ok(bytes) if bytes == data => break candidate,
                    Ok(_) => candidate = notes::conflict_path(&candidate, data).map_err(err)?,
                    Err(e) if candidate == first && e.kind() == io::ErrorKind::NotFound => {
                        self.check_protected(&candidate)?;
                        break notes::conflict_copy(&path, data).map_err(err)?;
                    }
                    Err(e) => return Err(err(e)),
                }
            }
        };
        let name = self.h.relative(&copy).map_err(err)?;
        self.cloud(&name, None, Some(data))
    }

    fn local(
        &mut self,
        rel: &str,
        old: Option<&[u8]>,
        new: Option<(&[u8], &Info)>,
    ) -> Result<(), String> {
        let path = self.h.root.join(rel);
        let _guard = notes::lock();
        self.check_protected(&path)?;
        let lang = self.dav.lang;
        let reason = if new.is_some() {
            "local-before-download"
        } else {
            "local-before-delete"
        };
        notes::apply(&path, old, new.map(|(bytes, _)| bytes), || {
            if let Some(old) = old {
                snapshot(self.h, rel, old, reason, lang)?;
            }
            Ok(())
        })
        .map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                lang.pick(
                    "同步期间本地文件已更改，请重试",
                    "local file changed during sync; retry sync",
                )
                .to_owned()
            } else {
                err(e)
            }
        })?;
        if let Some((data, info)) = new {
            if let Some(mt) = info.modified {
                fs::File::options()
                    .write(true)
                    .open(&path)
                    .and_then(|f| f.set_modified(mt.into()))
                    .map_err(err)?;
            }
            self.agree(rel, data, info);
            self.h.record("download", rel, old, Some(data), "");
        } else {
            self.manifest.remove(rel);
            self.h
                .record("delete-local", rel, old, None, "deleted in cloud");
        }
        Ok(())
    }

    fn reconcile(
        &mut self,
        rel: &str,
        has_local: bool,
        remote: Option<&Info>,
    ) -> Result<bool, String> {
        let local = if has_local {
            let _guard = notes::lock();
            Some(fs::read(self.h.root.join(rel)).map_err(err)?)
        } else {
            None
        };
        let base = self.manifest.get(rel).map(|e| e.synced_hash.as_str());
        let cloud = if let Some(info) = remote {
            Some((self.dav.get(rel)?.ok_or_else(|| self.changed())?, info))
        } else {
            None
        };
        // A picture that one side no longer needed may be in a note that came from the other.
        // The notes are done by now, so it can be told; if some are not, later.
        if picture(rel) && base.is_some() && local.is_some() != cloud.is_some() {
            if !self.errors.is_empty() {
                return Ok(false);
            }
            if crate::images::in_use(self.h, rel, self.open) {
                match (&local, &cloud) {
                    (Some(a), _) => self.cloud(rel, None, Some(a))?,
                    (_, Some((b, info))) => self.local(rel, None, Some((b, info)))?,
                    _ => (),
                }
                return Ok(true);
            }
        }
        match (local.as_deref(), cloud.as_ref()) {
            (Some(a), Some((b, info))) => {
                if a == b {
                    self.agree(rel, a, info);
                    return Ok(false);
                }
                if Some(hash(b).as_str()) == base {
                    self.cloud(rel, Some(b), Some(a))?;
                } else {
                    if Some(hash(a).as_str()) != base {
                        self.h.record(
                            "conflict",
                            rel,
                            Some(a),
                            Some(b),
                            "local kept as conflict copy, cloud version downloaded",
                        );
                        self.conflict(rel, a)?;
                    }
                    self.local(rel, Some(a), Some((b, info)))?;
                }
            }
            (Some(a), None) => {
                if let Some(previous) = base {
                    if self.dav.get(rel)?.is_some() {
                        return Err(self.changed());
                    }
                    if hash(a) != previous {
                        self.conflict(rel, a)?;
                    }
                    self.local(rel, Some(a), None)?;
                } else {
                    self.cloud(rel, None, Some(a))?;
                }
            }
            (None, Some((b, info))) => {
                if Some(hash(b).as_str()) == base {
                    self.cloud(rel, Some(b), None)?;
                } else {
                    self.local(rel, None, Some((b, info)))?;
                }
            }
            (None, None) => {
                self.manifest.remove(rel);
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn run(&mut self, path: &Path) -> Result<(), String> {
        let lang = self.dav.lang;
        self.dav.check()?;
        if self.dav.base.is_empty() {
            return Err(lang
                .pick("尚未配置云同步", "Cloud sync is not configured")
                .into());
        }
        if self.h.root.as_os_str().is_empty() {
            return Err(lang
                .pick("尚未设置笔记根目录", "Notes root folder is not set")
                .into());
        }
        let root = std::path::absolute(&self.h.root).map_err(err)?;
        let key = root.to_string_lossy().to_uppercase();
        for p in [path, &self.h.dir, &self.h.log] {
            let full = std::path::absolute(p).map_err(err)?;
            if Path::new(&full.to_string_lossy().to_uppercase()).starts_with(&key) {
                return Err(lang
                    .pick(
                        "历史、日志和同步记录必须放在笔记目录外",
                        "Keep history, log and sync record outside the notes folder",
                    )
                    .into());
            }
        }
        static ACTIVE: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
        if !ACTIVE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone())
        {
            return Err(lang
                .pick("已有同步任务正在进行", "A sync task is already running")
                .into());
        }
        let result = self.sync_files(path);
        ACTIVE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        result
    }

    fn sync_files(&mut self, path: &Path) -> Result<(), String> {
        let lang = self.dav.lang;
        let (manifest, previous) = load(path).map_err(err)?;
        let owner_path = path.with_extension("owner");
        let owner = owner(&self.h.root, &self.dav.base, self.username).map_err(err)?;
        let recorded = match fs::read_to_string(&owner_path) {
            Ok(s) => Some(s),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(err(e)),
        };
        // Without a record of this folder and account both sides are merged and nothing is deleted.
        let foreign = recorded.as_ref() != Some(&owner);
        if !foreign {
            self.manifest = manifest;
        }
        let known = !self.manifest.is_empty();
        if known && !self.h.root.try_exists().map_err(err)? {
            return Err(lang
                .pick("找不到笔记根目录", "Notes root folder not found")
                .into());
        }
        fs::create_dir_all(&self.h.root).map_err(err)?;
        let mut local = walk_local(&self.h.root).map_err(|e| {
            format!(
                "{}{e}",
                lang.pick("读取本地文件列表失败：", "Failed to read local file list: ")
            )
        })?;
        let (remote, unusable) = self.dav.walk(known).map_err(|e| {
            format!(
                "{}{e}",
                lang.pick("读取云端文件列表失败：", "Failed to read cloud file list: ")
            )
        })?;
        // Names that differ in case only are one file here. If each side has one of them, or none,
        // it goes by the cloud's name; otherwise none of them is touched.
        let mut names: BTreeMap<String, [Vec<String>; 3]> = BTreeMap::new();
        for (i, rel) in local
            .iter()
            .map(|rel| (0, rel))
            .chain(remote.keys().map(|rel| (1, rel)))
            .chain(self.manifest.keys().map(|rel| (2, rel)))
        {
            names.entry(folded(rel)).or_default()[i].push(rel.clone());
        }
        let mut clash = Vec::new();
        for [here, there, known] in names.into_values() {
            if here.len() > 1 || there.len() > 1 {
                clash.extend(here.into_iter().chain(there).chain(known));
                continue;
            }
            let Some(name) = there.first().or(here.first()).or(known.first()).cloned() else { continue };
            if here.iter().any(|rel| *rel != name) {
                local.remove(&here[0]);
                local.insert(name.clone());
            }
            if !known.is_empty() && !known.contains(&name) {
                if let Some(entry) = self.manifest.remove(&known[0]) {
                    self.manifest.insert(name.clone(), entry);
                }
            }
            for rel in known.iter().filter(|rel| **rel != name) {
                self.manifest.remove(rel);
            }
        }
        clash.sort_unstable();
        clash.dedup();
        let paths: BTreeSet<_> = local
            .iter()
            .chain(remote.keys())
            .chain(self.manifest.keys())
            .cloned()
            .collect();
        let mut paths: Vec<_> = paths.into_iter().filter(|rel| !clash.contains(rel)).collect();
        for rel in unusable.iter().chain(&clash) {
            self.errors.push(format!(
                "{}{rel}",
                lang.pick("无效或重复路径，已跳过：", "Invalid or duplicate path, skipped: ")
            ));
        }
        paths.retain(|rel| !rel.split('/').any(notes::is_temporary));
        paths.sort_by_key(|p| (picture(p), std::cmp::Reverse(p.matches(".conflict-").count())));
        for rel in paths {
            // What has been done so far is noted below.
            if self.dav.check().is_err() {
                break;
            }
            match self.reconcile(&rel, local.contains(&rel), remote.get(&rel)) {
                Ok(true) => self.synced += 1,
                Ok(false) => (),
                Err(e) if local.contains(&rel) && !remote.contains_key(&rel) => {
                    let deleting = self.manifest.contains_key(&rel);
                    self.errors.push(match (lang, deleting) {
                        (Lang::Zh, true) => format!("删除本地 {rel} 失败：{e}"),
                        (Lang::Zh, false) => format!("上传 {rel} 失败：{e}"),
                        (Lang::En, true) => format!("Failed to delete local {rel}: {e}"),
                        (Lang::En, false) => format!("Failed to upload {rel}: {e}"),
                    });
                }
                Err(e) => self.errors.push(format!("{rel}: {e}")),
            }
            #[cfg(test)]
            tests::checkpoint();
        }
        let data = serde_json::to_vec(&self.manifest).map_err(err)?;
        (|| {
            // Nobody's until both are written.
            if foreign {
                notes::write_atomic(&owner_path, b"")?;
            }
            if data != previous {
                notes::write_atomic(path, &data)?;
            }
            if foreign {
                notes::write_atomic(&owner_path, owner.as_bytes())?;
            }
            Ok(())
        })()
        .map_err(|e: io::Error| {
            format!("{}{e}", lang.pick("保存同步记录失败：", "Failed to save sync record: "))
        })?;
        self.dav.check()
    }
}

/// Whether it is one of the pictures the program manages, which it also deletes by itself.
fn picture(rel: &str) -> bool {
    rel.split_once('/').is_some_and(|(dir, _)| dir.eq_ignore_ascii_case("Images"))
}

/// The protection callback runs under the note lock and must not call note I/O. The pictures in
/// `open`, what is open in the program, are not deleted.
pub fn perform(
    remote: &Remote,
    history: &History,
    manifest: &Path,
    protected: &dyn Fn(&Path) -> bool,
    open: &[String],
    cancel: &AtomicBool,
) -> SyncResult {
    let mut pass = Pass {
        dav: Dav::new(remote, cancel, 30),
        username: &remote.username,
        h: history,
        protected,
        open,
        manifest: Manifest::new(),
        synced: 0,
        errors: Vec::new(),
    };
    if let Err(e) = pass.run(manifest) {
        pass.errors.push(e);
    }
    let success = pass.errors.is_empty();
    let message = if success {
        remote.lang.pick("同步完成", "Sync complete").into()
    } else {
        pass.errors.join("; ")
    };
    SyncResult {
        success,
        message,
        files_synced: pass.synced,
        errors: pass.errors,
    }
}
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{
        env,
        io::{BufRead, BufReader, Read, Write},
        net::{TcpListener, TcpStream},
        path::PathBuf,
        process::{self, Command},
        sync::{Arc, Mutex, atomic::AtomicUsize},
        thread,
    };

    #[derive(Clone, Copy, PartialEq)]
    enum Fault {
        None,
        Offline,
        Timeout,
        HalfPut,
        Server,
        Weak,
        Race,
        Editor,
        Omit,
        Truncate,
        BadXml,
        Digest,
    }

    pub(crate) struct Site {
        base: PathBuf,
        pub h: History,
        pub dav: PathBuf,
        manifest: PathBuf,
        remote: Remote,
        fault: Arc<Mutex<Fault>>,
        server: Option<thread::JoinHandle<()>>,
    }

    fn put(path: &Path, data: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn site_paths(base: &Path) -> History {
        History {
            dir: base.join("history"),
            root: base.join("notes"),
            log: base.join("sync.log"),
        }
    }

    fn remote(url: String) -> Remote {
        Remote {
            url,
            username: "test".into(),
            password: "test".into(),
            lang: Lang::En,
            timeout: None,
        }
    }

    impl Site {
        pub fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let base = env::temp_dir().join(format!(
                "mdnote-{}-{}-{}",
                process::id(),
                Utc::now().timestamp_micros(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&base).unwrap();
            let h = site_paths(&base);
            fs::create_dir(&h.root).unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/dav", listener.local_addr().unwrap());
            let fault = Arc::new(Mutex::new(Fault::None));
            let state = fault.clone();
            let root = base.join("server");
            fs::create_dir(&root).unwrap();
            let dav = root.join("MDNote");
            let server = thread::spawn(move || {
                for stream in listener.incoming() {
                    let mut stream = stream.unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(3)))
                        .unwrap();
                    if Arc::strong_count(&state) == 1 {
                        break;
                    }
                    let fault = *state.lock().unwrap();
                    let _ = serve(&mut stream, &root, fault);
                }
            });
            Self {
                h,
                dav,
                manifest: base.join("syncstate.json"),
                base,
                remote: remote(url),
                fault,
                server: Some(server),
            }
        }
        pub fn local(&self, p: &str, v: &str) {
            put(&self.h.root.join(p), v);
        }
        pub fn cloud(&self, p: &str, v: &str) {
            put(&self.dav.join(p), v);
        }
        pub fn local_text(&self, p: &str) -> String {
            fs::read_to_string(self.h.root.join(p)).unwrap()
        }
        pub fn cloud_text(&self, p: &str) -> String {
            fs::read_to_string(self.dav.join(p)).unwrap()
        }
        pub fn seed(&self, p: &str, v: &str) {
            self.local(p, v);
            self.sync();
        }
        fn run(&self) -> SyncResult {
            perform(
                &self.remote,
                &self.h,
                &self.manifest,
                &|_| false,
                &[],
                &AtomicBool::new(false),
            )
        }
        pub fn sync(&self) -> usize {
            let r = self.run();
            assert!(r.success, "{r:?}");
            r.files_synced
        }
        pub fn history(&self, p: &str) -> Vec<String> {
            fs::read_dir(self.h.dir.join(p))
                .unwrap()
                .map(|e| fs::read_to_string(e.unwrap().path()).unwrap())
                .collect()
        }
        fn recover(&self, p: &str, values: &[&str]) {
            self.sync();
            assert_eq!(self.sync(), 0);
            let mut kept = Vec::new();
            for dir in [&self.h.root, &self.dav, &self.h.dir.join(p)] {
                if dir.exists() {
                    for entry in fs::read_dir(dir).unwrap() {
                        let entry = entry.unwrap();
                        let name = entry.file_name().into_string().unwrap();
                        if name == p
                            || name.contains(".conflict-")
                            || (dir.starts_with(&self.h.dir) && !name.starts_with('.'))
                        {
                            kept.push(fs::read_to_string(entry.path()).unwrap());
                        }
                    }
                }
            }
            for v in values {
                assert!(kept.iter().any(|s| s == v), "missing {v} in {kept:?}");
            }
        }
    }

    impl Drop for Site {
        fn drop(&mut self) {
            self.fault = Arc::new(Mutex::new(Fault::None));
            let addr = self
                .remote
                .url
                .trim_start_matches("http://")
                .split('/')
                .next()
                .unwrap();
            let _ = TcpStream::connect(addr);
            self.server.take().unwrap().join().unwrap();
            fs::remove_dir_all(&self.base).unwrap();
        }
    }

    fn serve(stream: &mut TcpStream, root: &Path, fault: Fault) -> std::io::Result<()> {
        let mut r = BufReader::new(&mut *stream);
        let mut line = String::new();
        r.read_line(&mut line)?;
        let mut words = line.split_whitespace();
        let Some(method) = words.next() else {
            return Ok(());
        };
        let uri = words.next().unwrap();
        let mut headers = BTreeMap::new();
        for l in (&mut r).lines() {
            let l = l?;
            if l.is_empty() {
                break;
            }
            let (k, v) = l.split_once(':').unwrap();
            headers.insert(k.to_lowercase(), v.trim().to_string());
        }
        let header = |k: &str| headers.get(k).map(String::as_str).unwrap_or("");
        let len = header("content-length").parse().unwrap_or(0);
        let rel = percent_encoding::percent_decode_str(uri.strip_prefix("/dav").unwrap())
            .decode_utf8()
            .unwrap();
        let rel = rel.trim_matches('/');
        assert!(!rel.contains("..") && !rel.contains(['\\', ':']));
        let path = root.join(rel);
        let mut data = vec![0; len];
        if fault == Fault::Offline {
            return Ok(());
        }
        if fault == Fault::Timeout {
            thread::sleep(Duration::from_millis(150));
            return Ok(());
        }
        if fault == Fault::HalfPut && method == "PUT" {
            assert!(len > 1);
            r.read_exact(&mut data[..len / 2])?;
            fs::write(path, &data[..len / 2])?;
            return Ok(());
        }
        r.read_exact(&mut data)?;
        let mut body = Vec::new();
        let etag = |p: &Path| {
            format!(
                "{}\"{}\"",
                if fault == Fault::Weak { "W/" } else { "" },
                crate::history::hash(&fs::read(p).unwrap())
            )
        };
        let mut asks = String::new();
        let status = if fault == Fault::Digest {
            // Answers itself what it asks, with the one answer it expects.
            asks = "WWW-Authenticate: Digest realm=\"r\", nonce=\"n1\", algorithm=MD5\r\n".into();
            let secret = Challenge::new("Digest realm=\"r\", nonce=\"n1\", algorithm=MD5").unwrap().answer(method, uri, "test", "test");
            if header("authorization") == secret.unwrap() { 200 } else { 401 }
        } else if header("authorization") != "Basic dGVzdDp0ZXN0" {
            401
        } else if fault == Fault::Server && method == "PUT" {
            503
        } else {
            match method {
                "OPTIONS" => 200,
                "MKCOL" if path.exists() => 405,
                "MKCOL" => {
                    fs::create_dir(path)?;
                    201
                }
                "PUT" | "DELETE" => {
                    if fault == Fault::Race {
                        fs::write(&path, "racing cloud")?;
                    }
                    let ok = if path.exists() {
                        header("if-match") == etag(&path)
                    } else {
                        header("if-none-match") == "*"
                    };
                    if !ok {
                        412
                    } else if method == "PUT" {
                        fs::write(path, data)?;
                        201
                    } else {
                        fs::remove_file(path)?;
                        204
                    }
                }
                _ if !path.exists() => 404,
                "GET" => {
                    if fault == Fault::Editor {
                        let h = site_paths(root.parent().unwrap());
                        notes::write_checked(&h, &h.root.join("a.md"), "editor", "base")?;
                    }
                    body = fs::read(path)?;
                    200
                }
                "PROPFIND" => {
                    let mut paths = vec![path.clone()];
                    if header("depth") == "1" && path.is_dir() && fault != Fault::Omit {
                        for entry in fs::read_dir(path)? {
                            paths.push(entry?.path());
                        }
                    }
                    let mut xml =
                        String::from("<?xml version=\"1.0\"?><D:multistatus xmlns:D=\"DAV:\">");
                    for p in paths {
                        let name = p
                            .strip_prefix(root)
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .replace('\\', "/");
                        let href = name
                            .split('/')
                            .map(|s| {
                                percent_encoding::utf8_percent_encode(
                                    s,
                                    percent_encoding::NON_ALPHANUMERIC,
                                )
                                .to_string()
                            })
                            .collect::<Vec<_>>()
                            .join("/");
                        let (slash, kind, tag) = if p.is_dir() {
                            ("/", "<D:collection/>", String::new())
                        } else {
                            ("", "", etag(&p).replace('"', "&quot;"))
                        };
                        xml += &format!(
                            "<D:response><D:href>/dav/{href}{slash}</D:href><D:propstat><D:prop><D:resourcetype>{kind}</D:resourcetype><D:getetag>{tag}</D:getetag><D:getlastmodified>Wed, 21 Oct 2015 07:28:00 GMT</D:getlastmodified></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"
                        );
                    }
                    if fault != Fault::BadXml {
                        xml += "</D:multistatus>";
                    }
                    body = xml.into_bytes();
                    207
                }
                _ => 400,
            }
        };
        write!(
            stream,
            "HTTP/1.1 {status} Test\r\nConnection: close\r\nDAV: 1,2\r\n{asks}Content-Length: {}\r\n\r\n",
            body.len()
        )?;
        if fault == Fault::Truncate && method == "GET" {
            body.truncate(body.len() / 2);
        }
        stream.write_all(&body)
    }

    #[test]
    fn sync_new_local_file_uploads() {
        let s = Site::new();
        s.seed("a.md", "hello from local");
        assert_eq!(s.cloud_text("a.md"), "hello from local");
    }
    #[test]
    fn sync_new_remote_file_downloads() {
        let s = Site::new();
        s.cloud("b.md", "hello from cloud");
        s.sync();
        assert_eq!(s.local_text("b.md"), "hello from cloud");
    }
    #[test]
    fn sync_round_trip_then_no_op() {
        let s = Site::new();
        s.local("c.md", "v1");
        assert_eq!(s.sync(), 1);
        assert_eq!(s.sync(), 0);
        let m: serde_json::Value = serde_json::from_slice(&fs::read(&s.manifest).unwrap()).unwrap();
        assert_eq!(m["c.md"]["syncedModTime"], "2015-10-21T07:28:00Z");
        assert_eq!(m["c.md"]["syncedHash"], crate::history::hash(b"v1"));
    }
    #[test]
    fn sync_newer_local_edit_wins_and_propagates() {
        let s = Site::new();
        s.seed("d.md", "v1");
        s.local("d.md", "v2-local-edit");
        s.sync();
        assert_eq!(s.cloud_text("d.md"), "v2-local-edit");
    }
    #[test]
    fn sync_newer_remote_edit_wins_and_propagates() {
        let s = Site::new();
        s.seed("g.md", "v1");
        s.cloud("g.md", "v2-remote-edit");
        s.sync();
        assert_eq!(s.local_text("g.md"), "v2-remote-edit");
    }
    #[test]
    fn sync_deletion_mirrored_remote_to_local() {
        let s = Site::new();
        s.seed("e.md", "will be deleted remotely");
        fs::remove_file(s.dav.join("e.md")).unwrap();
        s.sync();
        assert!(!s.h.root.join("e.md").exists());
    }
    #[test]
    fn a_picture_that_is_in_a_note_stays() {
        // Not needed here any more, but the note was changed in the cloud meanwhile.
        let s = Site::new();
        s.local("Images/p.png", "picture");
        s.seed("a.md", "![](Images/p.png)");
        fs::remove_file(s.h.root.join("Images/p.png")).unwrap();
        s.local("a.md", "none");
        s.cloud("a.md", "changed ![](Images/p.png)");
        s.sync();
        assert_eq!(s.local_text("Images/p.png"), "picture");
        assert_eq!(s.cloud_text("Images/p.png"), "picture");
        // The same the other way round.
        fs::remove_file(s.dav.join("Images/p.png")).unwrap();
        s.sync();
        assert_eq!(s.cloud_text("Images/p.png"), "picture");
        // In a text file, in a note elsewhere, or in what is open and not saved.
        let gone = || {
            let _ = fs::remove_file(s.dav.join("Images/p.png"));
        };
        s.local("a.md", "none");
        s.local("b.TXT", "![](Images/p.png)");
        s.sync();
        gone();
        s.sync();
        assert_eq!(s.cloud_text("Images/p.png"), "picture");
        s.local("b.TXT", "none");
        let outside = s.h.log.with_file_name("outside.md");
        notes::write(&s.h, &outside, "![](Images/p.png)").unwrap();
        s.sync();
        gone();
        s.sync();
        assert_eq!(s.cloud_text("Images/p.png"), "picture");
        fs::write(&outside, "none").unwrap();
        gone();
        let open = ["![](Images/p.png)".to_owned()];
        assert!(perform(&s.remote, &s.h, &s.manifest, &|_| false, &open, &AtomicBool::new(false)).success);
        assert_eq!(s.cloud_text("Images/p.png"), "picture");
        // Used nowhere, it goes.
        s.sync();
        fs::remove_file(s.h.root.join("Images/p.png")).unwrap();
        s.sync();
        assert!(!s.dav.join("Images/p.png").exists());
    }
    #[test]
    fn sync_deletion_mirrored_local_to_remote() {
        let s = Site::new();
        s.seed("f.md", "will be deleted locally");
        fs::remove_file(s.h.root.join("f.md")).unwrap();
        s.sync();
        assert!(!s.dav.join("f.md").exists());
        assert_eq!(s.history("f.md"), ["will be deleted locally"]);
    }
    #[test]
    fn sync_nested_directories() {
        let s = Site::new();
        s.seed("sub/nested.md", "nested content");
        assert_eq!(s.cloud_text("sub/nested.md"), "nested content");
        let p = "sub/中文 空格/#100% &.md";
        s.cloud(p, "cloud");
        s.sync();
        assert_eq!(s.local_text(p), "cloud");
    }

    #[test]
    fn connection_and_credentials() {
        let mut s = Site::new();
        test_connection(&s.remote).unwrap();
        *s.fault.lock().unwrap() = Fault::Digest;
        test_connection(&s.remote).unwrap();
        s.remote.password = "wrong".into();
        assert!(test_connection(&s.remote).is_err());
        *s.fault.lock().unwrap() = Fault::None;
        assert!(test_connection(&s.remote).is_err());
        s.remote.lang = Lang::Zh;
        s.remote.password.clear();
        assert_eq!(
            test_connection(&s.remote).unwrap_err(),
            "请填写地址、用户名和密码"
        );
    }

    #[test]
    fn missing_corrupt_legacy_and_invalid_manifest_never_prove_deletion() {
        for m in [
            None,
            Some("{"),
            Some("null"),
            Some(r#"{"a.md":{"syncedModTime":"2015-10-21T07:28:00Z"}}"#),
            Some(r#"{"a.md":{"syncedHash":"broken"}}"#),
        ] {
            let s = Site::new();
            s.local("a.md", "mine");
            s.cloud("b.md", "theirs");
            s.local("both.md", "local");
            s.cloud("both.md", "cloud");
            if let Some(data) = m {
                fs::write(&s.manifest, data).unwrap();
                claim(&s.manifest, &s.h.root, &s.remote.url, "test").unwrap();
            }
            s.recover("both.md", &["local", "cloud"]);
            assert_eq!(s.local_text("both.md"), "cloud");
            assert_eq!(s.local_text("b.md"), "theirs");
            if m.is_some_and(|x| x.contains("syncedModTime")) {
                assert!(!s.h.root.join("a.md").exists());
                assert_eq!(s.history("a.md"), ["mine"]);
            } else {
                assert_eq!(s.cloud_text("a.md"), "mine");
            }
        }
    }

    #[test]
    fn offline_timeout_half_put_server_error_and_bad_responses() {
        for f in [
            Fault::Offline,
            Fault::Timeout,
            Fault::HalfPut,
            Fault::Server,
            Fault::Weak,
            Fault::Truncate,
            Fault::BadXml,
            Fault::Omit,
            Fault::Race,
        ] {
            let mut s = Site::new();
            s.seed("a.md", "original");
            s.local("a.md", "new local");
            *s.fault.lock().unwrap() = f;
            if f == Fault::Timeout {
                s.remote.timeout = Some(Duration::from_millis(35));
            }
            let r = s.run();
            assert!(!r.success, "{r:?}");
            *s.fault.lock().unwrap() = Fault::None;
            s.remote.timeout = None;
            if f == Fault::HalfPut {
                assert_eq!(s.cloud_text("a.md"), "new ");
            }
            if f == Fault::Race {
                assert_eq!(s.cloud_text("a.md"), "racing cloud");
            }
            s.recover("a.md", &["original", "new local"]);
            if f == Fault::Race {
                assert_eq!(s.local_text("a.md"), "racing cloud");
            }
        }
    }

    #[test]
    fn deletion_vs_edits_and_conditional_delete() {
        let s = Site::new();
        s.seed("a.md", "original");
        s.local("a.md", "new local");
        fs::remove_file(s.dav.join("a.md")).unwrap();
        s.recover("a.md", &["new local"]);
        assert!(!s.h.root.join("a.md").exists());
        s.seed("b.md", "base");
        fs::remove_file(s.h.root.join("b.md")).unwrap();
        *s.fault.lock().unwrap() = Fault::Race;
        assert!(!s.run().success);
        *s.fault.lock().unwrap() = Fault::None;
        s.recover("b.md", &["base", "racing cloud"]);
        assert_eq!(s.local_text("b.md"), "racing cloud");
    }

    #[test]
    fn editor_saves_during_remote_read() {
        let s = Site::new();
        s.seed("a.md", "base");
        s.cloud("a.md", "cloud");
        *s.fault.lock().unwrap() = Fault::Editor;
        assert!(!s.run().success);
        assert_eq!(s.local_text("a.md"), "editor");
        *s.fault.lock().unwrap() = Fault::None;
        s.recover("a.md", &["editor", "cloud"]);
    }

    #[test]
    fn partial_conflict_upload_then_retry() {
        let s = Site::new();
        s.seed("a.md", "base");
        s.cloud("a.md", "theirs");
        s.local("a.md", "my complete note");
        *s.fault.lock().unwrap() = Fault::HalfPut;
        assert!(!s.run().success);
        *s.fault.lock().unwrap() = Fault::None;
        assert_eq!(s.local_text("a.md"), "my complete note");
        s.recover("a.md", &["my complete note", "theirs"]);
        assert_eq!(s.local_text("a.md"), "theirs");
    }

    #[test]
    fn manifest_replace_denied_then_retry() {
        use std::os::windows::fs::OpenOptionsExt;
        let s = Site::new();
        s.seed("a.md", "base");
        s.cloud("a.md", "cloud");
        let handle = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&s.manifest)
            .unwrap();
        let previous = fs::read(&s.manifest).unwrap();
        assert!(!s.run().success);
        assert_eq!(fs::read(&s.manifest).unwrap(), previous);
        drop(handle);
        s.recover("a.md", &["base", "cloud"]);
    }

    #[test]
    fn disk_full_mid_write_then_retry() {
        for n in 1..=3 {
            let s = Site::new();
            s.seed("a.md", "original");
            s.cloud("a.md", "updated");
            FAIL_WRITE.set(n);
            assert!(!s.run().success);
            assert_eq!(FAIL_WRITE.get(), 0);
            assert_eq!(
                s.local_text("a.md"),
                if n < 3 { "original" } else { "updated" }
            );
            s.recover("a.md", &["original", "updated"]);
        }
    }

    thread_local! {pub(crate) static FAIL_WRITE:std::cell::Cell<usize>=const{std::cell::Cell::new(0)};}

    #[test]
    fn metadata_inside_notes_is_never_uploaded() {
        let mut s = Site::new();
        s.h.dir = s.h.root.join("history");
        s.local("history/secret.md", "private");
        assert!(!s.run().success);
        assert!(!s.dav.join("history/secret.md").exists());
    }

    #[test]
    fn large_files_are_kept_before_deletion() {
        let s = Site::new();
        let data = "x".repeat((8 << 20) + 1);
        s.h.save("large.md", data.as_bytes(), "before-save").unwrap();
        assert!(!s.h.dir.exists());
        s.seed("large.png", &data);
        fs::remove_file(s.h.root.join("large.png")).unwrap();
        s.sync();
        assert!(!s.dav.join("large.png").exists());
        assert!(s.history("large.png") == [data]);
    }

    /// Names Windows cannot hold must not stop the rest; what differs in case only is one note.
    #[test]
    fn unusable_names_are_skipped() {
        let s = Site::new();
        s.cloud("CON.md", "x");
        s.cloud("A.md", "cloud");
        s.local("a.md", "local");
        s.local("fine.md", "fine");
        let r = s.run();
        assert_eq!(r.errors.len(), 1, "{r:?}");
        assert_eq!(s.cloud_text("fine.md"), "fine");
        assert_eq!((s.cloud_text("A.md"), s.local_text("a.md")), ("cloud".into(), "cloud".into()));
        let copy = notes::conflict_path(Path::new("A.md"), b"local").unwrap();
        assert_eq!(s.cloud_text(copy.to_str().unwrap()), "local");
    }

    #[test]
    fn concurrent_sync_same_root_is_rejected() {
        let s = Site::new();
        s.cloud("a.md", "cloud");
        let r = perform(
            &s.remote,
            &s.h,
            &s.manifest,
            &|_| {
                assert_eq!(s.run().message, "A sync task is already running");
                false
            },
            &[],
            &AtomicBool::new(false),
        );
        assert!(r.success);
        assert_eq!(s.sync(), 0);
    }

    #[test]
    fn a_shorter_cloud_version_is_no_broken_upload() {
        let s = Site::new();
        s.seed("a.md", "ABC");
        s.local("a.md", "ABCD");
        s.cloud("a.md", "AB");
        s.sync();
        assert_eq!((s.local_text("a.md"), s.cloud_text("a.md")), ("AB".into(), "AB".into()));
        let kept = names(&s.h.root).into_iter().find(|n| n != "a.md").unwrap();
        assert_eq!(s.local_text(&kept), "ABCD");
    }

    #[test]
    fn names_that_only_uppercase_makes_equal_are_two_notes() {
        let s = Site::new();
        s.seed("straße.md", "same");
        fs::remove_file(s.h.root.join("straße.md")).unwrap();
        fs::remove_file(s.dav.join("straße.md")).unwrap();
        s.cloud("STRASSE.md", "same");
        s.local("COM٤.md", "a digit, but no device");
        s.sync();
        assert_eq!(s.local_text("STRASSE.md"), "same");
        assert_eq!(s.cloud_text("STRASSE.md"), "same");
        assert_eq!(s.cloud_text("COM٤.md"), "a digit, but no device");
    }

    #[test]
    fn missing_root_is_not_a_mass_deletion() {
        let s = Site::new();
        s.seed("a.md", "original");
        for dir in [&s.dav, &s.h.root] {
            let moved = dir.with_file_name("moved");
            fs::rename(dir, &moved).unwrap();
            assert!(!s.run().success);
            fs::rename(moved, dir).unwrap();
            assert_eq!(s.sync(), 0);
            assert_eq!(s.local_text("a.md"), "original");
            assert_eq!(s.cloud_text("a.md"), "original");
        }
    }

    #[test]
    fn empty_binary_and_legacy_manifest() {
        let s = Site::new();
        s.local("empty.md", "");
        let data = [0, 255, 0, 32, 1];
        fs::write(s.h.root.join("image.png"), data).unwrap();
        s.sync();
        assert_eq!(fs::read(s.dav.join("image.png")).unwrap(), data);
        assert_eq!(s.cloud_text("empty.md"), "");
        s.local("empty.md", "mine");
        s.cloud("empty.md", "theirs");
        fs::write(
            &s.manifest,
            br#"{"empty.md":{"syncedModTime":"2015-10-21T07:28:00Z"}}"#,
        )
        .unwrap();
        s.recover("empty.md", &["mine", "theirs"]);
        assert_eq!(s.local_text("empty.md"), "theirs");
    }

    #[test]
    fn disk_write_failure_then_retry() {
        for upload in [false, true] {
            let s = Site::new();
            s.seed("a.md", "base");
            if upload {
                s.local("a.md", "other")
            } else {
                s.cloud("a.md", "other")
            }
            fs::write(&s.h.dir, "block history").unwrap();
            assert!(!s.run().success);
            assert_ne!(s.local_text("a.md"), s.cloud_text("a.md"));
            fs::remove_file(&s.h.dir).unwrap();
            fs::remove_file(&s.manifest).unwrap();
            fs::create_dir(&s.manifest).unwrap();
            assert!(!s.run().success);
            fs::remove_dir(&s.manifest).unwrap();
            s.recover("a.md", &["base", "other"]);
        }
    }

    #[test]
    fn a_cancelled_sync_notes_what_it_has_done() {
        let s = Site::new();
        s.local("a.md", "a");
        s.local("b.md", "b");
        let cancel = AtomicBool::new(false);
        // Asked before the first download, which is let through; the next is not begun.
        s.cloud("0.md", "0");
        let stop = |_: &Path| {
            cancel.store(true, Ordering::Relaxed);
            false
        };
        assert!(!perform(&s.remote, &s.h, &s.manifest, &stop, &[], &cancel).success);
        let noted = load(&s.manifest).unwrap().0;
        assert!(noted.contains_key("0.md") && !noted.contains_key("b.md"));
        s.sync();
        assert_eq!((s.cloud_text("a.md"), s.cloud_text("b.md"), s.local_text("0.md")), ("a".into(), "b".into(), "0".into()));
    }

    #[test]
    fn protected_and_cancelled() {
        for delete in [true, false] {
            let s = Site::new();
            s.seed("a.md", "base");
            if delete {
                fs::remove_file(s.dav.join("a.md")).unwrap()
            } else {
                s.cloud("a.md", "cloud")
            }
            for cancel in [false, true] {
                let r = perform(
                    &s.remote,
                    &s.h,
                    &s.manifest,
                    &|p| !cancel && p == s.h.root.join("a.md"),
                    &[],
                    &AtomicBool::new(cancel),
                );
                assert!(!r.success);
                assert_eq!(s.local_text("a.md"), "base");
            }
            s.recover(
                "a.md",
                if delete {
                    &["base"]
                } else {
                    &["base", "cloud"]
                },
            );
        }
    }

    static STEP: AtomicUsize = AtomicUsize::new(0);
    pub(crate) fn checkpoint() {
        let n = STEP.load(Ordering::Relaxed);
        if n > 0 && STEP.fetch_sub(1, Ordering::Relaxed) == 1 {
            process::exit(87);
        }
    }

    #[test]
    fn interrupted_at_each_step_then_resync() {
        if let Ok(n) = env::var("MDNOTE_TEST_STEP") {
            let base = PathBuf::from(env::var_os("MDNOTE_TEST_TEMP").unwrap());
            assert!(base.starts_with(env::temp_dir()));
            let url = env::var("MDNOTE_TEST_URL").unwrap();
            assert!(url.starts_with("http://127.0.0.1:"));
            STEP.store(n.parse().unwrap(), Ordering::Relaxed);
            let r = perform(
                &remote(url),
                &site_paths(&base),
                &base.join("syncstate.json"),
                &|_| false,
                &[],
                &AtomicBool::new(false),
            );
            assert!(r.success, "{r:?}");
            return;
        }
        for n in 1..100 {
            let s = Site::new();
            for p in ["a.md", "b.md", "c.md", "d.md", "e.md", "h.md"] {
                s.local(p, &format!("base {p}"));
            }
            s.sync();
            s.local("a.md", "mine");
            s.cloud("a.md", "theirs");
            s.local("b.md", "upload");
            s.cloud("c.md", "download");
            fs::remove_file(s.h.root.join("d.md")).unwrap();
            fs::remove_file(s.dav.join("e.md")).unwrap();
            s.local("nested/f.md", "new local");
            s.cloud("g.md", "new cloud");
            s.local("h.md", "edit versus deletion");
            fs::remove_file(s.dav.join("h.md")).unwrap();
            let output = Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "sync::tests::interrupted_at_each_step_then_resync",
                    "--nocapture",
                ])
                .env("MDNOTE_TEST_STEP", n.to_string())
                .env("MDNOTE_TEST_TEMP", &s.base)
                .env("MDNOTE_TEST_URL", &s.remote.url)
                .output()
                .unwrap();
            if output.status.success() {
                assert!(n > 15);
                println!("Recovered after {} interrupted steps", n - 1);
                return;
            }
            assert_eq!(
                output.status.code(),
                Some(87),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            s.recover("a.md", &["mine", "theirs"]);
            assert_eq!(s.local_text("a.md"), "theirs");
            assert_eq!(s.cloud_text("b.md"), "upload");
            assert_eq!(s.local_text("c.md"), "download");
            assert_eq!(s.cloud_text("nested/f.md"), "new local");
            assert_eq!(s.local_text("g.md"), "new cloud");
            assert!(!s.h.root.join("h.md").exists());
            assert!(s.history("h.md").contains(&"edit versus deletion".into()));
            for p in ["b.md", "c.md", "d.md", "e.md"] {
                assert!(s.history(p).contains(&format!("base {p}")), "step {n}, {p}");
            }
        }
        panic!("checkpoint loop did not finish");
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        v.sort();
        v
    }

    #[test]
    fn another_root_or_account_deletes_nothing() {
        let mut s = Site::new();
        s.local("a.md", "one");
        s.seed("b.md", "two");
        let first = s.h.root.clone();
        s.h.root = first.with_file_name("other");
        fs::create_dir(&s.h.root).unwrap();
        s.sync();
        assert_eq!(names(&s.dav), ["a.md", "b.md"]);
        assert_eq!(names(&s.h.root), ["a.md", "b.md"]);
        // Another, empty account.
        fs::remove_dir_all(&s.dav).unwrap();
        fs::create_dir(&s.dav).unwrap();
        s.remote.url.push_str("///");
        assert_eq!(owner(&s.h.root, &s.remote.url, "test").unwrap(), fs::read_to_string(s.manifest.with_extension("owner")).unwrap());
        fs::write(s.manifest.with_extension("owner"), owner(&s.h.root, "http://elsewhere", "test").unwrap()).unwrap();
        s.sync();
        assert_eq!(names(&s.dav), ["a.md", "b.md"]);
        // Moved as it is: what was deleted since then still is.
        let to = first.with_file_name("moved");
        fs::rename(&s.h.root, &to).unwrap();
        root_moved(&s.manifest, &s.h.root, &to, &s.remote.url, "test").unwrap();
        s.h.root = to;
        fs::remove_file(s.h.root.join("a.md")).unwrap();
        s.sync();
        assert_eq!(names(&s.dav), ["b.md"]);
    }

    /// The record of 2.5 does not say whose it is.
    #[test]
    fn a_record_without_an_owner_deletes_nothing() {
        for account in [false, true] {
            let mut s = Site::new();
            s.local("a.md", "one");
            s.seed("b.md", "two");
            fs::remove_file(s.manifest.with_extension("owner")).unwrap();
            if account {
                fs::remove_dir_all(&s.dav).unwrap();
                fs::create_dir(&s.dav).unwrap();
            } else {
                s.h.root = s.h.root.with_file_name("other");
                fs::create_dir(&s.h.root).unwrap();
            }
            s.sync();
            assert_eq!(names(&s.dav), ["a.md", "b.md"]);
            assert_eq!(names(&s.h.root), ["a.md", "b.md"]);
        }
    }

    #[test]
    fn a_claimed_record_knows_deletions_but_not_for_another_folder() {
        let mut s = Site::new();
        s.local("a.md", "one");
        s.seed("b.md", "two");
        fs::remove_file(s.manifest.with_extension("owner")).unwrap();
        claim(&s.manifest, &s.h.root, &s.remote.url, "test").unwrap();
        fs::remove_file(s.h.root.join("a.md")).unwrap();
        s.sync();
        assert_eq!(names(&s.dav), ["b.md"]);
        s.h.root = s.h.root.with_file_name("other");
        fs::create_dir(&s.h.root).unwrap();
        claim(&s.manifest, &s.h.root, &s.remote.url, "test").unwrap();
        s.sync();
        assert_eq!(names(&s.dav), ["b.md"]);
    }

    #[test]
    fn root_moved_during_sync_loses_nothing() {
        let mut s = Site::new();
        s.seed("a.md", "one");
        s.cloud("z.md", "new in cloud");
        let to = s.h.root.with_file_name("migrated");
        let done = std::cell::Cell::new(false);
        perform(
            &s.remote,
            &s.h,
            &s.manifest,
            &|_| {
                if !done.replace(true) {
                    fs::rename(&s.h.root, &to).unwrap();
                }
                false
            },
            &[],
            &AtomicBool::new(false),
        );
        s.h.root = to;
        s.sync();
        assert_eq!(names(&s.dav), ["a.md", "z.md"]);
        assert_eq!(names(&s.h.root), ["a.md", "z.md"]);
    }

    #[test]
    fn a_name_in_another_case_stays_one_note() {
        let s = Site::new();
        s.seed("Note.md", "one");
        let to = s.h.root.join("note.md");
        fs::rename(s.h.root.join("Note.md"), &to).unwrap();
        assert_eq!(s.sync(), 0);
        s.local("note.md", "edited here");
        s.sync();
        assert_eq!(s.cloud_text("Note.md"), "edited here");
        s.cloud("Note.md", "edited there");
        s.sync();
        assert_eq!(s.local_text("note.md"), "edited there");
        assert_eq!((names(&s.h.root).len(), names(&s.dav).len()), (1, 1));
        // Deleted here, then there.
        fs::remove_file(&to).unwrap();
        s.sync();
        assert!(names(&s.dav).is_empty());
        s.seed("Two.md", "two");
        fs::rename(s.h.root.join("Two.md"), s.h.root.join("two.md")).unwrap();
        fs::remove_file(s.dav.join("Two.md")).unwrap();
        s.sync();
        assert!(names(&s.h.root).is_empty());
        assert_eq!(s.sync(), 0);
    }
}
