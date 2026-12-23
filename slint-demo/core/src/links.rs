use crate::{
    config::{atomic_write, random_hex},
    icons::read_json,
    workspace::{lock, relative, within_root},
};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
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
    let rel = relative(root, path)?;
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
    within_root(root, &path)?;
    Ok(path)
}
