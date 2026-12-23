use crate::notes;
use chrono::{Local, NaiveDateTime, SecondsFormat, TimeDelta};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
    sync::Mutex,
};

pub struct History {
    pub dir: PathBuf,
    /// Effective notes folder, including MDNote.
    pub root: PathBuf,
    pub log: PathBuf,
}

const STAMP: &str = "%Y%m%d-%H%M%S";
const MAX_BYTES: usize = 8 << 20;

pub(crate) fn hash(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn entries(dir: &Path) -> io::Result<Vec<String>> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir)? {
        let e = e?;
        let Ok(name) = e.file_name().into_string() else {
            continue;
        };
        if !name.starts_with('.') && e.file_type()?.is_file() {
            out.push(name);
        }
    }
    out.sort_unstable();
    Ok(out)
}

fn prune(dir: &Path) {
    let Ok(names) = entries(dir) else { return };
    let cutoff = (Local::now() - TimeDelta::days(90))
        .format(STAMP)
        .to_string();
    for (i, name) in names.iter().rev().enumerate().skip(20) {
        if i >= 200 || name < &cutoff {
            let _ = fs::remove_file(dir.join(name));
        }
    }
}

impl History {
    pub(crate) fn relative(&self, path: &Path) -> io::Result<String> {
        let full = std::path::absolute(path)?;
        if !self.root.as_os_str().is_empty() {
            let root = std::path::absolute(&self.root)?;
            if let Ok(rel) = full.strip_prefix(root) {
                return Ok(rel.to_string_lossy().replace('\\', "/"));
            }
        }
        let mut rel = String::from("_external");
        for c in full.components() {
            match c {
                Component::Prefix(vol) => rel.push_str(&format!(
                    "/{}",
                    vol.as_os_str()
                        .to_string_lossy()
                        .replace(':', "")
                        .replace(['\\', '/'], "_")
                )),
                Component::Normal(part) => {
                    rel.push('/');
                    rel.push_str(&part.to_string_lossy());
                }
                _ => (),
            }
        }
        Ok(rel)
    }

    pub(crate) fn save(&self, rel: &str, data: &[u8], reason: &str) -> io::Result<()> {
        // Sync overwrites and deletes unattended, so it keeps large files as well.
        if data.is_empty() || (reason == "before-save" && data.len() > MAX_BYTES) {
            return Ok(());
        }
        if rel.is_empty()
            || !Path::new(rel)
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, rel.to_owned()));
        }
        static SNAPSHOT: Mutex<()> = Mutex::new(());
        let _guard = SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner());
        let dir = self.dir.join(rel);
        fs::create_dir_all(&dir)?;
        let names = entries(&dir)?;
        let now = Local::now();
        if reason == "before-save"
            && let Some(t) = names
                .last()
                .and_then(|s| s.get(..15))
                .and_then(|s| NaiveDateTime::parse_from_str(s, STAMP).ok())
                .and_then(|t| t.and_local_timezone(Local).earliest())
            && now - t < TimeDelta::minutes(10)
        {
            return Ok(());
        }
        let (_, ext) = notes::split_name(Path::new(rel))?;
        let suffix = format!("-{}{ext}", &hash(data)[..12]);
        for name in names.iter().filter(|n| n.ends_with(&suffix)) {
            if fs::read(dir.join(name))? == data {
                return Ok(());
            }
        }
        let path = dir.join(format!("{}-{reason}{suffix}", now.format(STAMP)));
        notes::create_atomic(&path, data)?;
        prune(&dir);
        Ok(())
    }

    pub(crate) fn record(
        &self,
        action: &str,
        rel: &str,
        before: Option<&[u8]>,
        after: Option<&[u8]>,
        detail: &str,
    ) {
        static LOG: Mutex<()> = Mutex::new(());
        let _guard = LOG.lock().unwrap_or_else(|e| e.into_inner());
        if fs::metadata(&self.log).is_ok_and(|m| m.len() > 2 << 20) {
            let mut old = self.log.as_os_str().to_owned();
            old.push(".1");
            let _ = fs::rename(&self.log, old);
        }
        if let Ok(mut out) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)
        {
            let short =
                |d: Option<&[u8]>| d.map_or_else(|| "-".into(), |b| hash(b)[..12].to_string());
            let stamp = Local::now().to_rfc3339_opts(SecondsFormat::Secs, true);
            let tab = if detail.is_empty() { "" } else { "\t" };
            let _ = writeln!(
                out,
                "{stamp}\t{action}\t{rel}\t{} -> {}{tab}{detail}",
                short(before),
                short(after)
            );
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{notes, sync::tests::Site};

    #[test]
    fn history_download_keeps_replaced_local_version() {
        let s = Site::new();
        let p = "hist-download.md";
        s.seed(p, "home version");
        s.cloud(p, "other computer version");
        s.sync();
        assert_eq!(s.local_text(p), "other computer version");
        assert_eq!(s.history(p), ["home version"]);
        assert!(
            fs::read_to_string(&s.h.log)
                .unwrap()
                .contains("download\thist-download.md")
        );
    }

    #[test]
    fn history_upload_keeps_replaced_cloud_version() {
        let s = Site::new();
        let p = "hist-upload.md";
        s.seed(p, "cloud version");
        s.local(p, "shorter");
        s.sync();
        assert_eq!(s.cloud_text(p), "shorter");
        assert_eq!(s.history(p), ["cloud version"]);
    }

    #[test]
    fn history_cloud_deletion_keeps_local_copy() {
        let s = Site::new();
        let p = "hist-delete.md";
        s.seed(p, "deleted elsewhere");
        fs::remove_file(s.dav.join(p)).unwrap();
        s.sync();
        assert!(!s.h.root.join(p).exists());
        assert_eq!(s.history(p), ["deleted elsewhere"]);
    }

    #[test]
    fn history_editor_save_keeps_previous_version_at_most_every_interval() {
        let s = Site::new();
        let p = s.h.root.join("note.md");
        s.local("note.md", "long original text");
        notes::write_checked(&s.h, &p, "short", "long original text").unwrap();
        notes::write_checked(&s.h, &p, "short again", "short").unwrap();
        assert_eq!(s.history("note.md"), ["long original text"]);
    }

    #[test]
    fn history_prune_keeps_newest_up_to_max() {
        let s = Site::new();
        let d = &s.h.dir;
        fs::create_dir(d).unwrap();
        fs::write(d.join(".snapshot.tmp"), "").unwrap();
        for i in 0..205 {
            fs::write(d.join(format!("20990101-{i:06}-x-h.md")), "x").unwrap();
        }
        prune(d);
        fs::remove_file(d.join(".snapshot.tmp")).unwrap();
        assert_eq!(fs::read_dir(d).unwrap().count(), 200);
        assert!(!d.join("20990101-000004-x-h.md").exists());
        assert!(d.join("20990101-000005-x-h.md").exists());
    }

    #[test]
    fn age_floor_dedup_and_log_rotation() {
        let s = Site::new();
        let d = s.h.dir.join("a.md");
        fs::create_dir_all(&d).unwrap();
        for i in 0..25 {
            fs::write(d.join(format!("20000101-{i:06}-x-h.md")), "x").unwrap();
        }
        s.h.save("a.md", b"abc", "local-before-delete").unwrap();
        s.h.save("a.md", b"abc", "before-save").unwrap();
        assert_eq!(s.history("a.md").len(), 20);
        assert_eq!(s.history("a.md").iter().filter(|x| *x == "abc").count(), 1);
        fs::File::create(&s.h.log)
            .unwrap()
            .set_len(2097153)
            .unwrap();
        s.h.record("upload", "a.md", None, Some(b"abc"), "");
        assert!(s.h.log.with_extension("log.1").exists());
        assert!(
            fs::read_to_string(&s.h.log)
                .unwrap()
                .ends_with("\tupload\ta.md\t- -> ba7816bf8f01\n")
        );
    }
}
