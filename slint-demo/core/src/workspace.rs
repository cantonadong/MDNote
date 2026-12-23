use crate::{
    config::{self, Settings},
    i18n::Lang,
    icons, links,
};
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
    sync::MutexGuard,
};
use windows::{
    Win32::{
        Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW},
        System::Com::*,
        UI::{
            Input::KeyboardAndMouse::GetActiveWindow, Shell::*,
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    },
    core::{HSTRING, PCWSTR, w},
};

pub(crate) fn lock() -> io::Result<MutexGuard<'static, ()>> {
    Ok(crate::notes::lock())
}

pub fn effective_root(s: &Settings, lang: Lang) -> io::Result<PathBuf> {
    let parent = Path::new(&s.root_dir);
    if !parent.is_absolute() {
        return Err(io::Error::other(
            lang.pick("尚未设置根目录", "root folder is not set"),
        ));
    }
    Ok(parent.join("MDNote"))
}
pub(crate) fn markdown(p: &Path) -> bool {
    // Path::extension finds none in ".md".
    let name = p.file_name().unwrap_or_default().as_encoded_bytes();
    name.len() >= 3 && name[name.len() - 3..].eq_ignore_ascii_case(b".md")
}
/// What can be open as a note.
pub(crate) fn note(p: &Path) -> bool {
    markdown(p) || p.extension().is_some_and(|e| e.eq_ignore_ascii_case("txt"))
}
fn valid_name(name: &str) -> io::Result<()> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    if name.is_empty()
        || name.ends_with([' ', '.'])
        || name
            .chars()
            .any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
        || matches!(
            stem.as_str(),
            "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
        )
        || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|s| s.chars().count() == 1 && "123456789¹²³".contains(s))
    {
        return Err(io::Error::other("invalid file name"));
    }
    Ok(())
}
/// Refuses names Windows would reinterpret, and `p` itself being a link. Cloud placeholders
/// (OneDrive) are reparse points too, but not links.
pub(crate) fn check_path(p: &Path) -> io::Result<()> {
    if !p.is_absolute() {
        return Err(io::Error::other("absolute path required"));
    }
    for c in p.components() {
        match c {
            Component::Normal(n) => {
                valid_name(n.to_str().ok_or_else(|| io::Error::other("invalid path"))?)?
            }
            Component::ParentDir => return Err(io::Error::other("invalid parent traversal")),
            Component::Prefix(prefix)
                if !matches!(
                    prefix.kind(),
                    std::path::Prefix::Disk(_) | std::path::Prefix::UNC(..)
                ) =>
            {
                return Err(io::Error::other("invalid path prefix"));
            }
            _ => (),
        }
    }
    match fs::symlink_metadata(p) {
        Ok(m) if m.file_type().is_symlink() => {
            Err(io::Error::other(format!("link: {}", p.display())))
        }
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}
pub fn within_root(root: &Path, target: &Path) -> io::Result<()> {
    let outside = || io::Error::other(format!("path {target:?} is outside root directory"));
    if target.components().count() < root.components().count()
        || !root.components().zip(target.components()).all(|(a, b)| {
            a.as_os_str().to_string_lossy().to_lowercase()
                == b.as_os_str().to_string_lossy().to_lowercase()
        })
    {
        return Err(outside());
    }
    // Links above the root are the user's own arrangement.
    let below = target.components().count() - root.components().count();
    for path in target.ancestors().take(below) {
        check_path(path)?;
    }
    let base = fs::canonicalize(root)?;
    let mut existing = target;
    while !existing.try_exists()? {
        existing = existing.parent().ok_or_else(outside)?;
    }
    if !fs::canonicalize(existing)?.starts_with(base) {
        return Err(outside());
    }
    Ok(())
}
pub(crate) fn relative(root: &Path, p: &Path) -> io::Result<String> {
    within_root(root, p)?;
    Ok(p.components()
        .skip(root.components().count())
        .collect::<PathBuf>()
        .to_string_lossy()
        .into_owned())
}
pub(crate) fn remap(path: &str, old: &str, new: Option<&str>) -> Option<String> {
    let end = path
        .char_indices()
        .nth(old.chars().count())
        .map_or(path.len(), |(i, _)| i);
    let (prefix, rest) = path.split_at(end);
    if prefix.to_lowercase() == old.to_lowercase()
        && (rest.is_empty() || rest.starts_with(['\\', '/']))
    {
        new.map(|v| format!("{v}{rest}"))
    } else {
        Some(path.into())
    }
}

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub emoji: String,
}
pub fn list_dir(root: &Path, dir: &Path) -> io::Result<Vec<FileEntry>> {
    let _guard = lock()?;
    let prefix = relative(root, dir)?;
    let state = icons::load(root).unwrap_or_default();
    let mut result = Vec::new();
    for e in fs::read_dir(dir)? {
        let e = e?;
        let path = e.path();
        let name = e
            .file_name()
            .into_string()
            .map_err(|_| io::Error::other("invalid file name"))?;
        let m = e.metadata()?;
        let is_dir = m.is_dir();
        if e.file_type()?.is_symlink()
            || if is_dir {
                name.eq_ignore_ascii_case("Images")
            } else {
                !markdown(&path)
            }
        {
            continue;
        }
        let emoji = if is_dir {
            String::new()
        } else {
            state
                .icons
                .get(&icons::key(
                    &Path::new(&prefix).join(&name).to_string_lossy(),
                ))
                .cloned()
                .unwrap_or_default()
        };
        result.push(FileEntry {
            name,
            path,
            is_dir,
            emoji,
        });
    }
    result.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase()));
    Ok(result)
}
pub fn create_entry(root: &Path, parent: &Path, name: &str, is_dir: bool) -> io::Result<FileEntry> {
    let _guard = lock()?;
    valid_name(name)?;
    let path = parent.join(name);
    within_root(root, parent)?;
    if is_dir {
        fs::create_dir(&path)?
    } else {
        fs::File::create_new(&path)?;
    }
    Ok(FileEntry {
        name: name.into(),
        path,
        is_dir,
        emoji: String::new(),
    })
}

fn move_new(src: &Path, dst: &Path) -> io::Result<()> {
    unsafe {
        MoveFileExW(&crate::notes::wide(src)?, &crate::notes::wide(dst)?, MOVE_FILE_FLAGS(0))
            .map_err(|e| io::Error::from_raw_os_error((e.code().0 & 0xffff) as i32))
    }
}
fn copy_tree(src: &Path, dst: &Path) -> io::Result<()> {
    check_path(src)?;
    if src.is_dir() {
        fs::create_dir(dst)?;
        for e in fs::read_dir(src)? {
            let e = e?;
            copy_tree(&e.path(), &dst.join(e.file_name()))?;
        }
    } else {
        let mut from = fs::File::open(src)?;
        let mut to = fs::File::create_new(dst)?;
        io::copy(&mut from, &mut to)?;
        to.sync_all()?;
    }
    Ok(())
}
fn same_tree(src: &Path, dst: &Path) -> io::Result<()> {
    if src.is_dir() {
        for e in fs::read_dir(src)? {
            let e = e?;
            same_tree(&e.path(), &dst.join(e.file_name()))?;
        }
    } else if fs::read(src)? != fs::read(dst)? {
        return Err(io::Error::other(format!("file changed during copy: {}", src.display())));
    }
    Ok(())
}
/// A complete copy, or none.
fn copy_whole(src: &Path, dst: &Path) -> io::Result<()> {
    if dst.try_exists()? {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    // Under a name of its own until it is complete, so that only what was made here is removed.
    let name = dst.file_name().unwrap_or_default().to_string_lossy();
    let part = dst.with_file_name(format!("{name}.{}.part", config::random_hex::<8>()?));
    copy_tree(src, &part).and_then(|()| same_tree(src, &part)).and_then(|()| move_new(&part, dst)).inspect_err(|_| {
        let _ = remove(&part);
    })
}
// Never recursively discard changes made during a cross-volume copy.
fn remove_copied(src: &Path, dst: &Path) -> io::Result<()> {
    check_path(src)?;
    check_path(dst)?;
    if fs::metadata(src)?.is_dir() {
        for e in fs::read_dir(src)? {
            let e = e?;
            remove_copied(&e.path(), &dst.join(e.file_name()))?;
        }
        return fs::remove_dir(src);
    }
    if fs::read(src)? != fs::read(dst)? {
        return Err(io::Error::other(format!(
            "file changed during copy: {}",
            src.display()
        )));
    }
    fs::remove_file(src)
}
fn remove(path: &Path) -> io::Result<()> {
    if fs::metadata(path)?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}
fn relocate(src: &Path, dst: &Path) -> io::Result<()> {
    match move_new(src, dst) {
        Err(e) if e.raw_os_error() == Some(17) => {
            copy_whole(src, dst)?;
            remove_copied(src, dst)
        }
        other => other,
    }
}

fn change(root: &Path, src: &Path, dst: Option<&Path>) -> io::Result<()> {
    let old = relative(root, src)?;
    if old.is_empty() {
        return Err(io::Error::other("cannot modify root"));
    }
    let new = dst.map(|p| relative(root, p)).transpose()?;
    let original = icons::load(root)?;
    let mut state = original.clone();
    state.update(&old, new.as_deref());
    // A deleted note keeps its id, for when it is restored.
    let mut reg = if dst.is_some() { links::load(root)? } else { Default::default() };
    let mut changed = false;
    for p in reg.values_mut() {
        if let Some(mapped) = remap(p, &old, new.as_deref()) {
            changed |= *p != mapped;
            *p = mapped;
        }
    }
    if let Some(dst) = dst {
        relocate(src, dst)?
    } else {
        remove(src)?
    }
    let persist = || -> io::Result<()> {
        if state != original {
            state.save(root)?
        }
        if changed && let Err(e) = links::save(root, &reg) {
            if state != original {
                original.save(root)?
            }
            return Err(e);
        }
        Ok(())
    };
    if let Err(e) = persist() {
        if let Some(dst) = dst {
            relocate(dst, src).map_err(|r| io::Error::other(format!("{e}; restore path: {r}")))?
        }
        return Err(e);
    }
    Ok(())
}
pub fn rename_entry(root: &Path, path: &Path, name: &str) -> io::Result<PathBuf> {
    let _guard = lock()?;
    valid_name(name)?;
    let dst = path.with_file_name(name);
    change(root, path, Some(&dst))?;
    Ok(dst)
}
pub fn move_entry(root: &Path, src: &Path, dir: &Path) -> io::Result<PathBuf> {
    let _guard = lock()?;
    within_root(root, src)?;
    within_root(root, dir)?;
    let dest = fs::canonicalize(dir)?;
    let from = fs::canonicalize(src)?;
    if from.parent() == Some(&dest) {
        return Err(io::Error::other("already in target directory"));
    }
    if dest.starts_with(from) {
        return Err(io::Error::other("cannot move a directory into itself"));
    }
    let dst = dir.join(
        src.file_name()
            .ok_or_else(|| io::Error::other("invalid source"))?,
    );
    change(root, src, Some(&dst))?;
    Ok(dst)
}
pub fn delete_entry(root: &Path, path: &Path) -> io::Result<()> {
    let _guard = lock()?;
    change(root, path, None)
}

pub fn select_root_dir(config: &Path, parent: &Path, lang: Lang) -> io::Result<Settings> {
    {
        let _guard = lock()?;
        let root = parent.join("MDNote");
        check_path(&root)?;
        fs::create_dir_all(root)?;
        config::update_settings(config, |s| {
            s.root_dir = parent.to_string_lossy().into_owned()
        })?;
    }
    config::get_settings(config, lang)
}
pub fn migrate_root_dir(config: &Path, parent: &Path, lang: Lang) -> io::Result<Settings> {
    {
        let _guard = lock()?;
        let s = config::load_settings(config)?;
        let old = effective_root(&s, lang)?;
        let new = parent.join("MDNote");
        check_path(&old)?;
        check_path(&new)?;
        if old == new {
            return Ok(s);
        }
        // An empty folder in its place would look to the sync as if every note had been deleted.
        if !old.try_exists()? {
            return Err(io::Error::other(format!(
                "{}{}",
                lang.pick("找不到笔记根目录：", "Notes root folder not found: "),
                old.display()
            )));
        }
        let base = fs::canonicalize(&old)?;
        if new.try_exists()? && fs::canonicalize(&new)? == base {
            return Ok(s);
        }
        if fs::canonicalize(parent)?.starts_with(base) {
            return Err(io::Error::other(
                lang.pick("不能迁移到自身内部", "cannot migrate into itself"),
            ));
        }
        if new.try_exists()? {
            return Err(io::Error::other(lang.pick(
                "目标位置已存在 MDNote 文件夹",
                "the destination already contains an MDNote folder",
            )));
        }
        let mut copied = false;
        match move_new(&old, &new) {
            Err(e) if e.raw_os_error() == Some(17) => {
                copy_whole(&old, &new)?;
                copied = true;
            }
            other => other?,
        }
        if let Err(e) = config::update_settings(config, |s| {
            s.root_dir = parent.to_string_lossy().into_owned()
        }) {
            if copied {
                let _ = remove_copied(&new, &old);
            } else {
                relocate(&new, &old)?
            }
            return Err(e);
        }
        // Not before the new folder is the one in use: the sync would take files that are gone
        // from the old one for deleted. What cannot be removed stays there.
        if copied {
            let _ = remove_copied(&old, &new);
        }
    }
    config::get_settings(config, lang)
}
pub fn resolve_file_link(document: &Path, target: &Path) -> io::Result<PathBuf> {
    if target.is_absolute() {
        return std::path::absolute(target);
    }
    if target.as_os_str().is_empty()
        || !document.is_absolute()
        || matches!(target.components().next(), Some(Component::Prefix(_)))
    {
        return Err(io::Error::other("relative link requires a saved document"));
    }
    std::path::absolute(document.with_file_name(target))
}
pub fn file_exists(path: &Path) -> bool {
    path.exists()
}

fn shell(file: &str, args: &str) -> io::Result<()> {
    if file.is_empty() || file.contains('\0') || args.contains('\0') {
        return Err(io::Error::other("invalid shell argument"));
    }
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(file),
            &HSTRING::from(args),
            None,
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize <= 32 {
        return Err(io::Error::other(format!(
            "ShellExecuteW: {}",
            result.0 as isize
        )));
    }
    Ok(())
}
pub fn open_url(url: &str) -> io::Result<()> {
    if !["http://", "https://", "mailto:"]
        .iter()
        .any(|s| url.to_ascii_lowercase().starts_with(s))
    {
        return Err(io::Error::other("unsupported URL"));
    }
    shell(url, "")
}
pub fn open_with_default_app(path: &Path) -> io::Result<()> {
    fs::metadata(path)?;
    shell(&path.to_string_lossy(), "")
}
pub fn reveal_in_explorer(path: &Path) -> io::Result<()> {
    let path = std::path::absolute(path)?;
    fs::metadata(&path)?;
    shell("explorer.exe", &format!("/select,\"{}\"", path.display()))
}
pub enum Dialog<'a> {
    Open,
    Save(&'a str),
    Any,
    Root,
    Migration,
    Image(&'a str),
    Pdf(&'a str),
    Html(&'a str),
}
pub fn file_dialog(
    kind: Dialog<'_>,
    dir: Option<&Path>,
    lang: Lang,
) -> io::Result<Option<PathBuf>> {
    use Dialog::*;
    let title = match kind {
        Open => lang.pick("打开 Markdown 文件", "Open Markdown file"),
        Save(_) => lang.pick("另存为", "Save As"),
        Any => lang.pick("选择文件", "Select file"),
        Root => lang.pick("选择笔记根目录", "Select notes root folder"),
        Migration => lang.pick("选择迁移到的位置", "Select migration destination"),
        Image(_) => lang.pick("图片另存为", "Save image as"),
        Pdf(_) => lang.pick("另存为 PDF", "Save as PDF"),
        Html(_) => lang.pick("另存为 HTML", "Save as HTML"),
    };
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .map_err(io::Error::other)?;
        let show = || -> windows::core::Result<Option<PathBuf>> {
            let cls = if matches!(kind, Save(_) | Image(_) | Pdf(_) | Html(_)) {
                &FileSaveDialog
            } else {
                &FileOpenDialog
            };
            let dialog: IFileDialog = CoCreateInstance(cls, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetTitle(&HSTRING::from(title))?;
            if let Some(dir) = dir.filter(|d| d.is_dir()) {
                let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(dir), None)?;
                dialog.SetFolder(&item)?;
            }
            if let Save(name) | Image(name) | Pdf(name) | Html(name) = kind {
                let name = if name.is_empty() {
                    lang.pick("未命名", "Untitled")
                } else {
                    name
                };
                dialog.SetFileName(&HSTRING::from(name))?;
            }
            use Common::COMDLG_FILTERSPEC as Filter;
            let images = HSTRING::from(lang.pick("图片文件", "Image files"));
            let all = HSTRING::from(lang.pick("所有文件 (*.*)", "All files (*.*)"));
            match kind {
                Root | Migration => dialog
                    .SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?,
                Open | Save(_) => {
                    dialog.SetFileTypes(&[Filter {
                        pszName: w!("Markdown (*.md)"),
                        pszSpec: w!("*.md"),
                    }])?;
                    dialog.SetDefaultExtension(w!("md"))?;
                }
                Pdf(_) => {
                    dialog.SetFileTypes(&[Filter {
                        pszName: w!("PDF (*.pdf)"),
                        pszSpec: w!("*.pdf"),
                    }])?;
                    dialog.SetDefaultExtension(w!("pdf"))?;
                }
                Html(_) => {
                    dialog.SetFileTypes(&[Filter {
                        pszName: w!("HTML (*.html)"),
                        pszSpec: w!("*.html"),
                    }])?;
                    dialog.SetDefaultExtension(w!("html"))?;
                }
                Image(_) => dialog.SetFileTypes(&[
                    Filter {
                        pszName: PCWSTR(images.as_ptr()),
                        pszSpec: w!("*.png;*.jpg;*.jpeg;*.gif;*.webp;*.bmp;*.svg;*.avif"),
                    },
                    Filter {
                        pszName: PCWSTR(all.as_ptr()),
                        pszSpec: w!("*.*"),
                    },
                ])?,
                Any => (),
            }
            if let Err(e) = dialog.Show(Some(GetActiveWindow())) {
                if e.code().0 as u32 == 0x800704c7 {
                    return Ok(None);
                }
                return Err(e);
            }
            let raw = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = raw.to_string();
            CoTaskMemFree(Some(raw.0.cast()));
            Ok(Some(PathBuf::from(path?)))
        };
        let result = show();
        CoUninitialize();
        result.map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::temp;
    #[test]
    fn rename_move_delete_icons_links() -> io::Result<()> {
        let root = temp();
        let dir = create_entry(&root, &root, "中文", true)?.path;
        let file = create_entry(&root, &dir, "Test.MD", false)?.path;
        let id = links::ensure_link_id(&root, &file)?;
        assert_eq!(id.len(), 16);
        icons::set_file_emoji(&root, &file, "📚")?;
        let dir = rename_entry(&root, &dir, "B")?;
        let file = dir.join("Test.MD");
        assert_eq!(links::resolve_link_id(&root, &id)?, file);
        assert_eq!(list_dir(&root, &dir)?[0].emoji, "📚");
        let file = move_entry(&root, &file, &root)?;
        let file = rename_entry(&root, &file, "a.md")?;
        assert_eq!(links::resolve_link_id(&root, &id)?, file);
        create_entry(&root, &root, "Images", true)?;
        create_entry(&root, &root, "C.md", false)?;
        let entries = list_dir(&root, &root)?;
        assert_eq!(
            entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            ["B", "a.md", "C.md"]
        );
        assert_eq!(entries[1].emoji, "📚");
        delete_entry(&root, &file)?;
        assert_eq!(links::resolve_link_id(&root, &id)?, file);
        assert!(icons::load(&root)?.icons.is_empty());
        assert_eq!(icons::get_recent_file_emojis(&root)?, ["📚"]);
        fs::remove_dir_all(root)
    }
    #[test]
    fn damaged_registry_preserved() -> io::Result<()> {
        let root = temp();
        let p = create_entry(&root, &root, "a.md", false)?.path;
        let file = root.join(".mdnote-icons.json");
        fs::write(&file, "{")?;
        assert!(rename_entry(&root, &p, "b.md").is_err());
        assert!(p.exists());
        assert_eq!(fs::read_to_string(&file)?, "{");
        assert_eq!(list_dir(&root, &root)?.len(), 1);
        fs::remove_file(file)?;
        // Links go on with new ids; the damaged file is kept aside.
        let file = root.join(".mdnote-links.json");
        fs::write(&file, "{")?;
        let p = rename_entry(&root, &p, "b.md")?;
        assert_eq!(fs::read_to_string(&file)?, "{");
        let id = links::ensure_link_id(&root, &p)?;
        assert_eq!(links::resolve_link_id(&root, &id)?, p);
        let kept = fs::read_dir(&root)?.flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|x| x == "bak")).unwrap();
        assert_eq!(fs::read_to_string(kept)?, "{");
        assert!(markdown(&root.join(".md")) && !markdown(&root.join("md")));
        fs::remove_dir_all(root)
    }
    #[test]
    fn reject_escape_and_move_into_self() -> io::Result<()> {
        let d = temp();
        let root = d.join("Root");
        fs::create_dir(&root)?;
        let dir = create_entry(&root, &root, "Sub", true)?.path;
        let inner = create_entry(&root, &dir, "inside", true)?.path;
        assert!(move_entry(&root, &dir, &inner).is_err());
        assert!(move_entry(&root, &dir, &dir).is_err());
        assert!(delete_entry(&root, &root).is_err());
        assert!(within_root(&root, &root.join(r"..\elsewhere")).is_err());
        assert!(within_root(&root, &d.join("Root2")).is_err());
        within_root(&root, &d.join(r"rOoT\sUb"))?;
        for name in ["..", "a/b", "AUX.md", "a:b", "a.", "a\\b"] {
            assert!(create_entry(&root, &root, name, false).is_err());
        }
        let junction = root.join("outside");
        let outside = d.join("outside");
        fs::create_dir(&outside)?;
        let status = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&outside)
            .output()?;
        assert!(status.status.success());
        assert!(create_entry(&root, &junction, "escape.md", false).is_err());
        assert!(!outside.join("escape.md").exists());
        fs::remove_dir(junction)?;
        fs::remove_dir_all(d)
    }
    #[test]
    fn cross_volume_preserves_changes() -> io::Result<()> {
        let d = temp();
        let src = d.join("src");
        let dst = d.join("dst");
        fs::create_dir(&src)?;
        let note = src.join("a.md");
        fs::write(&note, "one")?;
        copy_tree(&src, &dst)?;
        fs::write(&note, "two")?;
        assert!(same_tree(&src, &dst).is_err());
        assert!(copy_whole(&src, &dst).is_err() && dst.exists());
        assert!(remove_copied(&src, &dst).is_err());
        assert_eq!(fs::read_to_string(&note)?, "two");
        fs::write(dst.join("a.md"), "two")?;
        remove_copied(&src, &dst)?;
        assert!(!src.exists());
        fs::remove_dir_all(d)
    }
    #[test]
    fn migrate_root_and_copy_tree() -> io::Result<()> {
        let d = temp();
        let ini = d.join("config.ini");
        let root = effective_root(&select_root_dir(&ini, &d, Lang::Zh)?, Lang::Zh)?;
        fs::write(root.join("a.md"), "abc")?;
        assert!(migrate_root_dir(&ini, &root, Lang::En).is_err());
        let dest = d.join("new");
        fs::create_dir(&dest)?;
        let new = effective_root(&migrate_root_dir(&ini, &dest, Lang::Zh)?, Lang::Zh)?;
        assert!(!root.exists());
        copy_tree(&new, &root)?;
        assert_eq!(fs::read_to_string(root.join("a.md"))?, "abc");
        assert!(copy_tree(&new, &root).is_err());
        // Gone: nothing is made in its place, and the setting stays.
        fs::remove_dir_all(&new)?;
        assert!(migrate_root_dir(&ini, &d.join("other"), Lang::En).is_err());
        assert!(!d.join("other").exists());
        assert_eq!(effective_root(&config::load_settings(&ini)?, Lang::En)?, new);
        fs::remove_dir_all(d)
    }

    /// Needs a folder on another drive in MDNOTE_TEST_OTHER_DRIVE.
    #[test]
    fn migrates_to_another_drive() -> io::Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        let Some(other) = std::env::var_os("MDNOTE_TEST_OTHER_DRIVE").map(PathBuf::from) else { return Ok(()) };
        let from = std::env::temp_dir().join(format!("mdnote-move-{}", std::process::id()));
        let to = other.join(format!("mdnote-move-{}", std::process::id()));
        fs::create_dir_all(&from)?;
        fs::create_dir_all(&to)?;
        let ini = from.join("config.ini");
        let old = effective_root(&select_root_dir(&ini, &from, Lang::En)?, Lang::En)?;
        fs::create_dir(old.join("dir"))?;
        for name in ["a.md", "dir/b.md", "dir/c.md"] {
            fs::write(old.join(name), name)?;
        }
        // One that cannot be deleted.
        let held = fs::OpenOptions::new().read(true).share_mode(1).open(old.join("dir/b.md"))?;
        let new = effective_root(&migrate_root_dir(&ini, &to, Lang::En)?, Lang::En)?;
        assert_eq!(new, to.join("MDNote"));
        for name in ["a.md", "dir/b.md", "dir/c.md"] {
            assert_eq!(fs::read_to_string(new.join(name))?, name);
        }
        assert!(old.join("dir/b.md").exists());
        drop(held);
        // One that cannot be read: nothing has changed afterwards.
        let held = fs::OpenOptions::new().read(true).share_mode(0).open(new.join("dir/b.md"))?;
        fs::remove_dir_all(&old)?;
        assert!(migrate_root_dir(&ini, &from, Lang::En).is_err());
        assert!(!old.exists() && new.join("a.md").exists());
        assert_eq!(effective_root(&config::load_settings(&ini)?, Lang::En)?, new);
        drop(held);
        fs::remove_dir_all(&from)?;
        fs::remove_dir_all(&to)
    }
}
