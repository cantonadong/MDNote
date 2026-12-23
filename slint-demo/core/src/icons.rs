use crate::{
    config::atomic_write,
    workspace::{lock, markdown, relative, remap},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io, path::Path};

const FILE: &str = ".mdnote-icons.json";
#[derive(Default, Serialize, Deserialize, Clone, PartialEq)]
pub(crate) struct FileIcons {
    pub icons: BTreeMap<String, String>,
    recent: Vec<String>,
}
pub(crate) fn read_json<T: Default + serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    crate::workspace::check_path(path)?;
    match fs::read(path) {
        Ok(data) => Ok(serde_json::from_slice(&data)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e),
    }
}
pub(crate) fn load(root: &Path) -> io::Result<FileIcons> {
    read_json(&root.join(FILE))
}
pub(crate) fn key(rel: &str) -> String {
    rel.replace('\\', "/").to_lowercase()
}
impl FileIcons {
    pub(crate) fn save(&self, root: &Path) -> io::Result<()> {
        atomic_write(&root.join(FILE), &serde_json::to_vec_pretty(self)?)
    }
    pub(crate) fn update(&mut self, old: &str, new: Option<&str>) {
        let old = key(old);
        let new = new.map(key);
        self.icons = std::mem::take(&mut self.icons)
            .into_iter()
            .filter_map(|(k, v)| remap(&k, &old, new.as_deref()).map(|p| (p, v)))
            .collect()
    }
}
pub fn get_recent_file_emojis(root: &Path) -> io::Result<Vec<String>> {
    let _guard = lock()?;
    Ok(load(root)?.recent)
}
pub fn set_file_emoji(root: &Path, path: &Path, emoji: &str) -> io::Result<()> {
    let _guard = lock()?;
    let k = key(&relative(root, path)?);
    if !markdown(path) || !fs::metadata(path)?.is_file() {
        return Err(io::Error::other("only Markdown files can have emoji icons"));
    }
    if emoji.len() > 128 || emoji.contains(['\r', '\n', '\t']) {
        return Err(io::Error::other("invalid emoji"));
    }
    let mut state = load(root)?;
    if emoji.is_empty() {
        state.icons.remove(&k);
    } else {
        state.icons.insert(k, emoji.into());
        let mut recent = vec![emoji.to_owned()];
        for e in state.recent {
            if !e.is_empty() && !recent.contains(&e) && recent.len() < 6 {
                recent.push(e)
            }
        }
        state.recent = recent;
    }
    state.save(root)
}
