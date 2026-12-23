use crate::{
    config::{atomic_write, random_hex},
    history::History,
    i18n::Lang,
    icons::read_json,
    workspace::{self, check_path, lock, markdown, note, within_root},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use percent_encoding::{CONTROLS, percent_decode_str, utf8_percent_encode};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

const TYPES: [(&str, &str); 9] = [
    ("apng", "image/apng"),
    ("avif", "image/avif"),
    ("bmp", "image/bmp"),
    ("gif", "image/gif"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("png", "image/png"),
    ("svg", "image/svg+xml"),
    ("webp", "image/webp"),
];
fn image_type(path: &Path) -> Option<(&'static str, &'static str)> {
    let ext = path.extension()?.to_str()?;
    TYPES
        .iter()
        .copied()
        .find(|(e, _)| ext.eq_ignore_ascii_case(e))
}
fn directory(root: &Path) -> io::Result<PathBuf> {
    let dir = root.join("Images");
    check_path(&dir)?;
    // Never the notes folder itself: when that is gone, the sync has to see it.
    match fs::create_dir(&dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e),
        _ => Ok(dir),
    }
}
fn allocate(dir: &Path, ext: &str) -> io::Result<PathBuf> {
    for _ in 0..16 {
        let p = dir.join(format!("{}.{ext}", random_hex::<16>()?));
        if !p.try_exists()? {
            return Ok(p);
        }
    }
    Err(io::Error::other("could not allocate image filename"))
}
fn store(root: &Path, ext: &str, data: &[u8]) -> io::Result<String> {
    let _guard = lock()?;
    let path = allocate(&directory(root)?, ext)?;
    write_new(&path, data)?;
    Ok(format!(
        "Images/{}",
        path.file_name().unwrap_or_default().to_string_lossy()
    ))
}
fn write_new(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut out = fs::File::create_new(path)?;
    out.write_all(data)?;
    out.sync_all()
}
pub fn resolve_image_source(root: &Path, src: &str) -> io::Result<PathBuf> {
    let raw = src.trim();
    if raw.is_empty() {
        return Err(io::Error::other("empty image path"));
    }
    let file = raw
        .get(..7)
        .is_some_and(|s| s.eq_ignore_ascii_case("file://"));
    let raw = if file {
        raw[7..].split(['?', '#']).next().unwrap_or_default()
    } else {
        raw
    };
    if !file && raw.contains("://") {
        return Err(io::Error::other("unsupported image URL"));
    }
    // Only an address is encoded; a file may well be called "a%20b.png".
    let mut value = if file {
        percent_decode_str(raw).decode_utf8().map_err(io::Error::other)?.replace('\\', "/")
    } else {
        raw.replace('\\', "/")
    };
    if file {
        if value.starts_with('/') && value.as_bytes().get(2) == Some(&b':') {
            value.remove(0);
        } else if !value.starts_with('/') && value.as_bytes().get(1) != Some(&b':') {
            value.insert_str(0, "//");
        }
    }
    let path = Path::new(&value);
    if let Some((parent, name)) = value.rsplit_once('/')
        && !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(':')
        && parent
            .rsplit('/')
            .next()
            .is_some_and(|p| p.eq_ignore_ascii_case("Images") || p.eq_ignore_ascii_case("Pic"))
    {
        let local = root.join("Images").join(name);
        check_path(&local)?;
        if local.is_file() || !path.is_absolute() {
            return Ok(local);
        }
    }
    std::path::absolute(path)
}
fn remote(src: &str) -> bool {
    let src = src.trim().to_ascii_lowercase();
    src.starts_with("http://") || src.starts_with("https://")
}
/// The image and its type as the server gives it.
fn download(url: &str) -> io::Result<(Vec<u8>, String)> {
    let response = ureq::get(url.trim()).call().map_err(io::Error::other)?;
    let mime = response.body().mime_type().unwrap_or_default().to_string();
    let mut body = response.into_body();
    let data = body.with_config().limit(1 << 30).read_to_vec().map_err(io::Error::other)?;
    Ok((data, mime))
}
fn extension(mime: &str) -> &'static str {
    match mime {
        "image/jpg" => "jpg",
        "image/apng" => "png",
        _ => TYPES.iter().find(|(_, m)| *m == mime).map_or("png", |(e, _)| *e),
    }
}
pub fn save_image_asset_from_path(root: &Path, src: &str) -> io::Result<String> {
    if remote(src) {
        let (data, mime) = download(src)?;
        let path = src.trim().split(['?', '#']).next().unwrap_or_default();
        let ext = image_type(Path::new(path)).map_or_else(|| extension(&mime), |(ext, _)| ext);
        return store(root, ext, &data);
    }
    let path = resolve_image_source(root, src)?;
    let (ext, _) = image_type(&path).ok_or_else(|| io::Error::other("unsupported image type"))?;
    store(root, ext, &fs::read(path)?)
}
pub fn save_image_asset_from_data(root: &Path, data: &str, mime: &str) -> io::Result<String> {
    let payload = data.trim();
    if payload.is_empty() {
        return Err(io::Error::other("empty image data"));
    }
    let (mime, body) = if let Some(url) = payload.strip_prefix("data:") {
        url.split_once(',')
            .ok_or_else(|| io::Error::other("invalid data URL"))?
    } else {
        (mime, payload)
    };
    let mime = mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    store(
        root,
        extension(&mime),
        &STANDARD
            .decode(body.replace(['\r', '\n'], ""))
            .map_err(io::Error::other)?,
    )
}
pub fn save_image_bytes(root: &Path, data: &[u8], mime: &str) -> io::Result<String> {
    store(root, extension(mime), data)
}
/// A picture on the web, to be shown.
pub fn fetch_image(url: &str) -> io::Result<Vec<u8>> {
    Ok(download(url)?.0)
}
pub fn save_document_image(root: &Path, src: &str, mime: &str) -> io::Result<String> {
    if mime.is_empty() {
        save_image_asset_from_path(root, src)
    } else {
        save_image_asset_from_data(root, src, mime)
    }
}
pub fn image_data_url(root: &Path, src: &str) -> io::Result<String> {
    let p = resolve_image_source(root, src)?;
    let (_, mime) = image_type(&p).ok_or_else(|| io::Error::other("unsupported image type"))?;
    Ok(format!(
        "data:{mime};base64,{}",
        STANDARD.encode(fs::read(p)?)
    ))
}
pub fn reveal_image_in_explorer(root: &Path, src: &str) -> io::Result<()> {
    let path = resolve_image_source(root, src)?;
    if !path.is_file() {
        return Err(io::Error::other("image source is not a file"));
    }
    workspace::reveal_in_explorer(&path)
}
pub fn save_image_as(root: &Path, src: &str, dst: &Path) -> io::Result<()> {
    let data = if remote(src) {
        download(src)?.0
    } else {
        fs::read(resolve_image_source(root, src)?)?
    };
    atomic_write(dst, &data)
}
pub fn save_image_dialog(root: &Path, src: &str, lang: Lang) -> io::Result<Option<PathBuf>> {
    let p = if remote(src) {
        PathBuf::from(src.trim().split(['?', '#']).next().unwrap_or_default())
    } else {
        resolve_image_source(root, src)?
    };
    let mut name = p
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("image.png")
        .to_owned();
    if image_type(&p).is_none() {
        name.push_str(".png")
    }
    let dst = workspace::file_dialog(workspace::Dialog::Image(&name), None, lang)?;
    if let Some(path) = &dst {
        save_image_as(root, src, path)?
    }
    Ok(dst)
}

fn registry(config: &Path) -> PathBuf {
    config.with_file_name("external-image-documents.json")
}
pub fn track_external_image_document(config: &Path, root: &Path, path: &Path) -> io::Result<()> {
    let _guard = lock()?;
    let path = std::path::absolute(path)?;
    if within_root(root, &path).is_ok() {
        return Ok(());
    }
    let file = registry(config);
    let mut paths: Vec<PathBuf> = read_json(&file)?;
    if !paths
        .iter()
        .any(|p| p.to_string_lossy().to_lowercase() == path.to_string_lossy().to_lowercase())
    {
        paths.push(path);
        atomic_write(&file, &serde_json::to_vec(&paths)?)?;
    }
    Ok(())
}
fn walk(dir: &Path, visit: &mut impl FnMut(&Path) -> io::Result<()>) -> io::Result<()> {
    for e in fs::read_dir(dir)? {
        let e = e?;
        let p = e.path();
        check_path(&p)?;
        if e.file_type()?.is_dir() {
            walk(&p, visit)?
        } else {
            visit(&p)?
        }
    }
    Ok(())
}
fn normalized(s: &str) -> io::Result<String> {
    let mut text = s.to_lowercase();
    let mut layer = s.to_owned();
    for round in 0..=4 {
        if !layer.contains('%') {
            break;
        }
        let decoded = percent_decode_str(&layer).decode_utf8_lossy();
        if decoded == layer {
            break;
        }
        if round == 4 {
            return Err(io::Error::other("ambiguous image encoding"));
        }
        text.push('\n');
        text.push_str(&decoded.to_lowercase());
        layer = decoded.into_owned();
    }
    if text.contains('\\') {
        text.push_str(&text.replace('\\', ""));
    }
    if text.contains("&amp;") {
        text.push_str(&text.replace("&amp;", "&"));
    }
    Ok(text)
}

/// A note as far as the pictures in it go. A text file may be in another encoding, which a
/// picture's name is no part of.
fn read_note(p: &Path) -> io::Result<String> {
    if markdown(p) {
        return fs::read_to_string(p);
    }
    Ok(String::from_utf8_lossy(&fs::read(p)?).into_owned())
}

/// The notes elsewhere that were ever open.
fn external(registry: &Path, visit: &mut impl FnMut(&str) -> io::Result<()>) -> io::Result<()> {
    for path in read_json::<Vec<PathBuf>>(registry)? {
        match read_note(&path) {
            Ok(text) => visit(&text)?,
            // Deleted. With its folder gone too, it may just be a drive that is not connected.
            Err(e) if e.kind() == io::ErrorKind::NotFound && path.parent().is_some_and(Path::is_dir) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Whether a note or something in `open` has the picture; what cannot be read may have it.
pub(crate) fn in_use(h: &History, picture: &str, open: &[String]) -> bool {
    let name = picture.rsplit('/').next().unwrap_or_default().to_lowercase();
    let found = std::cell::Cell::new(false);
    let look = |text: &str| -> io::Result<()> {
        found.set(found.get() || normalized(text)?.contains(&name));
        Ok(())
    };
    let read = open.iter().try_for_each(|text| look(text)).and_then(|()| external(&registry(&h.log), &mut |text| look(text))).and_then(|()| {
        walk(&h.root, &mut |p| if !found.get() && note(p) { look(&read_note(p)?) } else { Ok(()) })
    });
    found.get() || read.is_err()
}

/// Pictures that came after `taken`, when `open_contents` were, may be in use by now.
pub fn cleanup_unused_images(
    config: &Path,
    root: &Path,
    open_contents: &[String],
    taken: std::time::SystemTime,
) -> io::Result<()> {
    let _guard = lock()?;
    let dir = root.join("Images");
    check_path(&dir)?;
    if !dir.try_exists()? {
        return Ok(());
    }
    let mut contents: Vec<_> = open_contents
        .iter()
        .map(|s| normalized(s))
        .collect::<io::Result<_>>()?;
    external(&registry(config), &mut |text| {
        contents.push(normalized(text)?);
        Ok(())
    })?;
    let mut candidates = Vec::new();
    walk(root, &mut |p| {
        if note(p) {
            contents.push(normalized(&read_note(p)?)?)
        } else if image_type(p).is_some()
            && p.strip_prefix(root)
                .ok()
                .and_then(|r| r.components().next())
                .is_some_and(|c| c.as_os_str().eq_ignore_ascii_case("Images"))
        {
            candidates.push(p.to_owned())
        }
        Ok(())
    })?;
    for p in candidates {
        let name = p
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        if !contents.iter().any(|s| s.contains(&name)) && fs::metadata(&p)?.created()? <= taken {
            fs::remove_file(p)?
        }
    }
    Ok(())
}

fn file_url(path: &str) -> String {
    const SET: &percent_encoding::AsciiSet = &CONTROLS
        .add(b' ')
        .add(b'"')
        .add(b'#')
        .add(b'%')
        .add(b'\'')
        .add(b'(')
        .add(b')')
        .add(b'*')
        .add(b',')
        .add(b';')
        .add(b'<')
        .add(b'>')
        .add(b'?')
        .add(b'[')
        .add(b']')
        .add(b'^')
        .add(b'!')
        .add(b'`')
        .add(b'{')
        .add(b'|')
        .add(b'}');
    format!(
        "file:///{}",
        utf8_percent_encode(&path.replace('\\', "/"), SET)
    )
}
pub fn migrate_legacy_pic(root: &Path, pic: &Path) -> io::Result<()> {
    let _guard = lock()?;
    check_path(pic)?;
    if !pic.try_exists()? || !root.try_exists()? {
        return Ok(());
    }
    let dir = directory(root)?;
    if fs::canonicalize(pic)? == fs::canonicalize(&dir)? {
        return Ok(());
    }
    let mut moved = Vec::new();
    for entry in fs::read_dir(pic)? {
        let entry = entry?;
        let src = entry.path();
        check_path(&src)?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let Some((ext, _)) = image_type(&src) else {
            continue;
        };
        let mut dst = dir.join(entry.file_name());
        let bytes = fs::read(&src)?;
        check_path(&dst)?;
        if dst.try_exists()? {
            if fs::read(&dst)? != bytes {
                dst = allocate(&dir, ext)?;
                write_new(&dst, &bytes)?;
            }
        } else {
            write_new(&dst, &bytes)?
        }
        moved.push((src, dst));
    }
    if !moved.is_empty() {
        walk(root, &mut |p| {
            if !note(p) {
                return Ok(());
            }
            let original = match fs::read_to_string(p) {
                // A text file in another encoding was never open here.
                Err(e) if e.kind() == io::ErrorKind::InvalidData && !markdown(p) => return Ok(()),
                other => other?,
            };
            let mut updated = original.clone();
            for (src, dst) in &moved {
                let a = src.to_string_lossy();
                let b = dst.to_string_lossy();
                updated = updated
                    .replace(&file_url(&a), &file_url(&b))
                    .replace(a.as_ref(), &b)
                    .replace(&a.replace('\\', "/"), &b.replace('\\', "/"));
            }
            if updated != original {
                if fs::read_to_string(p)? != original {
                    return Err(io::Error::other(format!(
                        "note changed during migration: {}",
                        p.display()
                    )));
                }
                atomic_write(p, updated.as_bytes())?
            }
            Ok(())
        })?;
        for (src, dst) in moved {
            if fs::read(&src)? == fs::read(dst)? {
                fs::remove_file(src)?
            }
        }
    }
    let _ = fs::remove_dir(pic);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::temp;
    fn later() -> std::time::SystemTime {
        std::time::SystemTime::now() + std::time::Duration::from_secs(1)
    }

    #[test]
    fn cleanup_unused_images_keeps_references() -> io::Result<()> {
        let d = temp();
        let root = d.join("MDNote");
        fs::create_dir(&root)?;
        let dir = directory(&root)?;
        let ini = d.join("config.ini");
        for name in [
            "tab.png",
            "outside.jpg",
            "中 文.webp",
            "back.gif",
            "case.JPEG",
            "r&d.png",
            "unused.png",
            "other.txt",
            "text.png",
        ] {
            fs::write(dir.join(name), b"data")?;
        }
        let external = d.join("外部.md");
        fs::write(&external, "![](Images/outside.jpg)")?;
        track_external_image_document(&ini, &root, &external)?;
        fs::write(
            root.join("doc.MD"),
            r"![](file:///C:/Images/%E4%B8%AD%20%E6%96%87.webp) ![](images\BACK.gif) ![](IMAGES/Case.jpeg) <img data-src=Images/r&amp;d.png>",
        )?;
        fs::write(root.join("gbk.txt"), b"\xd6\xd0 ![](Images/text.png)")?;
        // Nothing that is newer than what is known of the notes.
        cleanup_unused_images(&ini, &root, &[], std::time::UNIX_EPOCH)?;
        cleanup_unused_images(&ini, &root, &["![](Images/tab.png)".into()], later())?;
        assert!(!dir.join("unused.png").exists());
        assert_eq!(fs::read_dir(dir)?.count(), 8);
        fs::remove_dir_all(d)
    }
    #[test]
    fn read_failure_aborts_cleanup() -> io::Result<()> {
        let d = temp();
        let root = d.join("MDNote");
        fs::create_dir(&root)?;
        let dir = directory(&root)?;
        let ini = d.join("config.ini");
        let p = dir.join("unused.png");
        fs::write(&p, "x")?;
        let note = root.join("bad.md");
        fs::write(&note, [255])?;
        assert!(cleanup_unused_images(&ini, &root, &[], later()).is_err());
        assert!(p.exists());
        fs::remove_file(note)?;
        track_external_image_document(&ini, &root, &d.join("drive").join("missing.md"))?;
        assert!(cleanup_unused_images(&ini, &root, &[], later()).is_err());
        assert!(p.exists());
        fs::create_dir(d.join("drive"))?;
        cleanup_unused_images(&ini, &root, &[], later())?;
        assert!(!p.exists());
        fs::remove_dir_all(d)
    }
    #[test]
    fn corrupt_external_registry_aborts_cleanup() -> io::Result<()> {
        let d = temp();
        let root = d.join("MDNote");
        fs::create_dir(&root)?;
        let dir = directory(&root)?;
        let ini = d.join("config.ini");
        let p = dir.join("unused.png");
        fs::write(&p, "x")?;
        fs::write(registry(&ini), "[")?;
        assert!(cleanup_unused_images(&ini, &root, &[], later()).is_err());
        assert!(track_external_image_document(&ini, &root, &d.join("a.md")).is_err());
        assert_eq!(fs::read_to_string(registry(&ini))?, "[");
        assert!(p.exists());
        fs::remove_dir_all(d)
    }
    #[test]
    fn save_resolve_migrate() -> io::Result<()> {
        let d = temp();
        let root = d.join("MDNote");
        assert!(directory(&root).is_err() && !root.exists());
        fs::create_dir(&root)?;
        let reference = save_document_image(&root, "data:image/jpeg;base64,YWJj", "image/png")?;
        assert_eq!(reference.len(), 43);
        assert!(reference.ends_with(".jpg"));
        assert_eq!(
            image_data_url(&root, &reference)?,
            "data:image/jpeg;base64,YWJj"
        );
        let pic = d.join("Pic");
        fs::create_dir(&pic)?;
        let src = pic.join("中 文.png");
        fs::write(&src, "abc")?;
        let url = file_url(&src.to_string_lossy());
        let note = root.join("a.md");
        fs::write(&note, &url)?;
        migrate_legacy_pic(&root, &pic)?;
        assert!(!src.exists());
        let dst = root.join("Images").join("中 文.png");
        assert_eq!(fs::read_to_string(note)?, file_url(&dst.to_string_lossy()));
        assert_eq!(resolve_image_source(&root, &url)?, dst);
        assert_eq!(resolve_image_source(&root, r"..\Pic\中 文.png")?, dst);
        // A name that looks like an encoded one.
        for (name, data) in [("a%20b.png", "encoded"), ("a b.png", "plain")] {
            fs::write(d.join(name), data)?;
        }
        let odd = save_image_asset_from_path(&root, &d.join("a%20b.png").to_string_lossy())?;
        assert_eq!(fs::read(resolve_image_source(&root, &odd)?)?, b"encoded");
        let copied = save_image_asset_from_path(&root, &url)?;
        let saved = d.join("out.png");
        save_image_as(&root, &copied, &saved)?;
        assert_eq!(fs::read(saved)?, b"abc");
        fs::remove_dir_all(d)
    }
}
