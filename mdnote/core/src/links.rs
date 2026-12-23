use crate::{
    config::{atomic_write, random_hex},
    icons::read_json,
    workspace::{lock, relative, within_root},
};
use std::{
    collections::BTreeMap,
    io,
    path::{Component, Path, PathBuf},
};
const FILE: &str = ".mdnote-links.json";
pub(crate) type Registry = BTreeMap<String, String>;
pub(crate) fn load(root: &Path) -> io::Result<Registry> {
    match read_json(&root.join(FILE)) {
        // Damaged: `save` keeps it aside.
        Err(e) if matches!(e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof) => Ok(Registry::new()),
        other => other,
    }
}
pub(crate) fn save(root: &Path, m: &Registry) -> io::Result<()> {
    let path = root.join(FILE);
    if path.try_exists()? && read_json::<Registry>(&path).is_err() {
        // Never over anything, be it a link or an earlier one.
        let aside = root.join(format!("{FILE}.{}.bak", random_hex::<8>()?));
        io::copy(&mut std::fs::File::open(&path)?, &mut std::fs::File::create_new(aside)?)?;
    }
    atomic_write(&path, &serde_json::to_vec_pretty(m)?)
}
pub fn ensure_link_id(root: &Path, path: &Path) -> io::Result<String> {
    let _guard = lock()?;
    let rel = relative(root, path).or_else(|e| outside(root, path).ok_or(e))?;
    let mut reg = load(root)?;
    if let Some((id, _)) = reg
        .iter()
        .find(|(_, p)| p.to_lowercase() == rel.to_lowercase())
    {
        return Ok(id.clone());
    }
    let id = random_hex::<8>()?;
    if reg.contains_key(&id) {
        return Err(io::Error::other("duplicate link id"));
    }
    reg.insert(id.clone(), rel);
    save(root, &reg)?;
    Ok(id)
}
pub fn resolve_link_id(root: &Path, id: &str) -> io::Result<PathBuf> {
    let _guard = lock()?;
    let reg = load(root)?;
    let rel = reg
        .get(id)
        .ok_or_else(|| io::Error::other(format!("unknown link id {id:?}")))?;
    let path = root.join(rel);
    // Only on the way to a file elsewhere, which 2.5 noted like this too.
    if Path::new(rel).components().next() == Some(Component::ParentDir) {
        return std::path::absolute(path);
    }
    within_root(root, &path)?;
    Ok(path)
}

/// The way from `root` to a file outside of it on the same drive.
fn outside(root: &Path, path: &Path) -> Option<String> {
    let (root, path) = (std::path::absolute(root).ok()?, std::path::absolute(path).ok()?);
    let same = |(a, b): &(Component, Component)| a.as_os_str().to_string_lossy().to_lowercase() == b.as_os_str().to_string_lossy().to_lowercase();
    let shared = root.components().zip(path.components()).take_while(same).count();
    let up = root.components().count() - shared;
    if shared == 0 || up == 0 {
        return None;
    }
    let mut rel: PathBuf = std::iter::repeat_n(Component::ParentDir, up).collect();
    rel.extend(path.components().skip(shared));
    Some(rel.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_outside_of_the_notes() -> io::Result<()> {
        let d = crate::config::temp();
        let root = d.join("a").join("MDNote");
        std::fs::create_dir_all(&root)?;
        let file = d.join("附件").join("报价.xlsx");
        let id = ensure_link_id(&root, &file)?;
        assert_eq!(load(&root)?[&id], r"..\..\附件\报价.xlsx");
        assert_eq!((ensure_link_id(&root, &file)?, resolve_link_id(&root, &id)?), (id, file));
        assert!(ensure_link_id(&root, Path::new(r"\\server\share\x")).is_err());
        // Nothing else that could be in there leads out.
        save(&root, &Registry::from([("x".into(), r"C:\Windows\x".into()), ("y".into(), r"b\..\..\..\x".into())]))?;
        assert!(resolve_link_id(&root, "x").is_err() && resolve_link_id(&root, "y").is_err());
        std::fs::remove_dir_all(d)
    }
}
