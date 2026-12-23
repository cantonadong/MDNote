use crate::i18n::Lang;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    sync::Mutex,
};
use windows::Win32::{
    Foundation::{HLOCAL, LocalFree},
    Security::Cryptography::*,
};

#[derive(Clone, PartialEq, Eq)]
pub struct Settings {
    pub root_dir: String,
    pub window_maximized: bool,
    pub active_tab_path: String,
    pub open_tab_paths: Vec<String>,
    pub language: String,
    pub outline_auto_number: bool,
    pub grammar_check_enabled: bool,
    pub custom_dictionary: Vec<String>,
    pub sync_enabled: bool,
    pub sync_verified: bool,
    pub sync_url: String,
    pub sync_username: String,
    pub sync_password: String,
    pub sync_interval_minutes: i64,
    pub last_sync_time: String,
    pub last_sync_error: String,
    pub last_update_check_date: String,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            root_dir: Default::default(),
            window_maximized: Default::default(),
            active_tab_path: Default::default(),
            open_tab_paths: Default::default(),
            language: Default::default(),
            outline_auto_number: Default::default(),
            grammar_check_enabled: Default::default(),
            custom_dictionary: Default::default(),
            sync_enabled: Default::default(),
            sync_verified: Default::default(),
            sync_url: Default::default(),
            sync_username: Default::default(),
            sync_password: Default::default(),
            sync_interval_minutes: 5,
            last_sync_time: Default::default(),
            last_sync_error: Default::default(),
            last_update_check_date: Default::default(),
        }
    }
}

pub(crate) fn random_hex<const N: usize>() -> io::Result<String> {
    let mut bytes = [0; N];
    unsafe {
        BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG)
            .ok()
            .map_err(io::Error::other)?;
    }
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub(crate) fn atomic_write(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = path.with_file_name(format!(".mdnote-{}.tmp", random_hex::<16>()?));
    let mut file = fs::File::create_new(&tmp)?;
    let result = file.write_all(data).and_then(|_| file.sync_all());
    drop(file);
    let result = result.and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn dpapi(data: &[u8], encrypt: bool) -> io::Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into().map_err(io::Error::other)?,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        if encrypt {
            CryptProtectData(&input, None, None, None, None, 0, &mut out)
        } else {
            CryptUnprotectData(&input, None, None, None, None, 0, &mut out)
        }
        .map_err(io::Error::other)?;
        let bytes = if out.cbData == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec()
        };
        let _ = LocalFree(Some(HLOCAL(out.pbData.cast())));
        Ok(bytes)
    }
}

fn read_ini(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        r => r,
    }
}
/// Minutes between syncs; what cannot be meant is the five of a new installation.
pub fn interval(text: &str) -> i64 {
    text.trim().parse().ok().filter(|n| (1..=10_000_000).contains(n)).unwrap_or(5)
}
fn parse(text: &str) -> Settings {    let mut s = Settings::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let v = value.trim();
        match key.trim() {
            "RootDir" => s.root_dir = v.into(),
            "Maximized" => s.window_maximized = v == "true",
            "ActiveTab" => s.active_tab_path = v.into(),
            "Tab" => {
                if !v.is_empty() {
                    s.open_tab_paths.push(v.into())
                }
            }
            "Language" => s.language = v.into(),
            "OutlineAutoNumber" => s.outline_auto_number = v == "true",
            "GrammarCheckEnabled" => s.grammar_check_enabled = v == "true",
            "DictWord" => {
                if !v.is_empty() {
                    s.custom_dictionary.push(v.into())
                }
            }
            "SyncEnabled" => s.sync_enabled = v == "true",
            "SyncVerified" => s.sync_verified = v == "true",
            "SyncURL" => s.sync_url = v.into(),
            "SyncUsername" => s.sync_username = v.into(),
            "SyncPassword" => {
                s.sync_password = STANDARD
                    .decode(v)
                    .ok()
                    .filter(|b| !b.is_empty())
                    .and_then(|b| dpapi(&b, false).ok())
                    .and_then(|b| String::from_utf8(b).ok())
                    .unwrap_or_else(|| v.into())
            }
            "SyncIntervalMinutes" => {
                s.sync_interval_minutes = interval(v)
            }
            "LastSyncTime" => s.last_sync_time = v.into(),
            "LastSyncError" => s.last_sync_error = v.into(),
            "LastUpdateCheckDate" => s.last_update_check_date = v.into(),
            _ => {}
        }
    }
    s
}
pub fn load_settings(path: &Path) -> io::Result<Settings> {
    Ok(parse(&read_ini(path)?))
}

fn save(path: &Path, s: &Settings, old: &str) -> io::Result<()> {
    let mut body = String::new();
    let mut put = |key: &str, v: &str| -> io::Result<()> {
        if v.contains(['\r', '\n']) {
            return Err(io::Error::other("invalid INI value"));
        }
        body.push_str(&format!("{key}={v}\n"));
        Ok(())
    };
    put("RootDir", &s.root_dir)?;
    put("Maximized", &s.window_maximized.to_string())?;
    if !s.active_tab_path.is_empty() {
        put("ActiveTab", &s.active_tab_path)?;
    }
    for v in &s.open_tab_paths {
        put("Tab", v)?;
    }
    if !s.language.is_empty() {
        put("Language", &s.language)?;
    }
    put("OutlineAutoNumber", &s.outline_auto_number.to_string())?;
    put("GrammarCheckEnabled", &s.grammar_check_enabled.to_string())?;
    for v in &s.custom_dictionary {
        put("DictWord", v)?;
    }
    put("SyncEnabled", &s.sync_enabled.to_string())?;
    put("SyncVerified", &s.sync_verified.to_string())?;
    if !s.sync_url.is_empty() {
        put("SyncURL", &s.sync_url)?;
    }
    if !s.sync_username.is_empty() {
        put("SyncUsername", &s.sync_username)?;
    }
    if !s.sync_password.is_empty() {
        put(
            "SyncPassword",
            &STANDARD.encode(dpapi(s.sync_password.as_bytes(), true)?),
        )?;
    }
    if s.sync_interval_minutes > 0 {
        put("SyncIntervalMinutes", &s.sync_interval_minutes.to_string())?;
    }
    if !s.last_sync_time.is_empty() {
        put("LastSyncTime", &s.last_sync_time)?;
    }
    if !s.last_sync_error.is_empty() {
        put("LastSyncError", &s.last_sync_error)?;
    }
    if !s.last_update_check_date.is_empty() {
        put("LastUpdateCheckDate", &s.last_update_check_date)?;
    }
    let mut out = String::new();
    if old.is_empty() {
        out.push_str("; MDNote 配置文件——RootDir 记录左侧目录树当前展示的笔记根目录在系统中的绝对路径。\n[General]\n");
    }
    let has_general = old.lines().any(|l| l.trim() == "[General]");
    if !has_general {
        out.push_str(&body);
    }
    let mut inserted = false;
    for line in old.split_inclusive('\n') {
        if let Some((key, _)) = line.split_once('=')
            && matches!(
                key.trim(),
                "RootDir"
                    | "Maximized"
                    | "ActiveTab"
                    | "Tab"
                    | "Language"
                    | "OutlineAutoNumber"
                    | "GrammarCheckEnabled"
                    | "DictWord"
                    | "SyncEnabled"
                    | "SyncVerified"
                    | "SyncURL"
                    | "SyncUsername"
                    | "SyncPassword"
                    | "SyncIntervalMinutes"
                    | "LastSyncTime"
                    | "LastSyncError"
                    | "LastUpdateCheckDate"
            )
        {
            continue;
        }
        out.push_str(line);
        if !inserted && line.trim() == "[General]" {
            if !line.ends_with('\n') {
                out.push('\n')
            }
            out.push_str(&body);
            inserted = true;
        }
    }
    atomic_write(path, out.as_bytes())
}

static CONFIG: Mutex<()> = Mutex::new(());
pub fn save_settings(path: &Path, s: &Settings) -> io::Result<()> {
    let _guard = CONFIG.lock().map_err(|_| io::Error::other("config lock"))?;
    save(path, s, &read_ini(path)?)
}
pub fn update_settings(path: &Path, edit: impl FnOnce(&mut Settings)) -> io::Result<Settings> {
    let _guard = CONFIG.lock().map_err(|_| io::Error::other("config lock"))?;
    let old = read_ini(path)?;
    let mut s = parse(&old);
    edit(&mut s);
    save(path, &s, &old)?;
    Ok(s)
}
pub fn get_settings(path: &Path, lang: Lang) -> io::Result<Settings> {
    let s = load_settings(path)?;
    if !s.root_dir.is_empty() {
        crate::images::migrate_legacy_pic(
            &crate::workspace::effective_root(&s, lang)?,
            &path.with_file_name("Pic"),
        )?;
    }
    Ok(s)
}
pub fn save_app_settings(
    path: &Path,
    language: String,
    outline: bool,
    grammar: bool,
) -> io::Result<Settings> {
    update_settings(path, |s| {
        s.language = language;
        s.outline_auto_number = outline;
        s.grammar_check_enabled = grammar
    })
}
pub fn add_dictionary_word(path: &Path, word: String) -> io::Result<Settings> {
    update_settings(path, |s| {
        if !s.custom_dictionary.contains(&word) {
            s.custom_dictionary.push(word)
        }
    })
}
pub fn save_open_tabs(path: &Path, tabs: Vec<String>, active: String) -> io::Result<()> {
    update_settings(path, |s| {
        s.open_tab_paths = tabs;
        s.active_tab_path = active
    })
    .map(drop)
}
pub fn on_before_close(path: &Path, maximized: bool, restore_maximized: bool) -> io::Result<()> {
    update_settings(path, |s| {
        s.window_maximized = maximized || restore_maximized
    })
    .map(drop)
}

#[cfg(test)]
pub(crate) fn temp() -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("笔记 {}", random_hex::<8>().unwrap()));
    fs::create_dir(&p).unwrap();
    p
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn intervals_that_make_no_sense() {
        assert_eq!(["7", " 60 ", "0", "-3", "x", "200000000000000000"].map(interval), [7, 60, 5, 5, 5, 5]);
    }
    #[test]
    fn config_25_roundtrip() -> io::Result<()> {
        let d = temp();
        let p = d.join("config.ini");
        assert_eq!(load_settings(&p)?.sync_interval_minutes, 5);
        fs::write(
            &p,
            "[General]\r\nRootDir=C:\\中文 路径\r\nTab=a\nTab=b\nDictWord=A\nDictWord=B\nSyncPassword=明文=123\n[Future]\r\n  Key = a=b  \r\nKey=2\r\n",
        )?;
        let mut s = load_settings(&p)?;
        assert_eq!(s.root_dir, r"C:\中文 路径");
        assert_eq!(s.sync_password, "明文=123");
        assert_eq!(s.open_tab_paths, ["a", "b"]);
        assert_eq!(s.custom_dictionary, ["A", "B"]);
        s.sync_enabled = true;
        s.sync_verified = true;
        s.sync_url = "https://example.org".into();
        s.language = "zh".into();
        save_settings(&p, &s)?;
        let raw = read_ini(&p)?;
        assert!(!raw.contains("明文"));
        assert!(raw.contains("[Future]\r\n  Key = a=b  \r\nKey=2\r\n"));
        assert!(load_settings(&p)? == s);
        on_before_close(&p, false, true)?;
        assert!(load_settings(&p)?.window_maximized);
        fs::remove_dir_all(d)
    }
}
