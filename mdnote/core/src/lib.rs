//! The parts of MDNote that need no window. Ported from the Go backend (repository root), whose
//! behaviour and file formats they keep.
//!
//! Every function takes the paths it works on. Nothing here looks up the running program's own
//! folder, so tests and the development build can never touch the real settings or notes.

/// `config.ini` and the password's encryption (settings.go, crypto.go).
pub mod config;
/// Copies of overwritten notes, and the sync log (history.go).
pub mod history;
/// Emoji icons of files and folders (fileicons.go).
pub mod icons;
/// Texts of the interface in both languages (i18n.svelte.ts, l10n.go).
pub mod i18n;
/// Signing in to servers that want no plain password (gowebdav).
mod digest;
/// The managed Images folder (image_assets.go).
pub mod images;
/// Stable ids of linked notes (linkids.go).
pub mod links;
/// Reading, checked saving and conflict copies (fsops.go).
pub mod notes;
/// Single instance, foreground mode, TouchDict pipe (singleinstance.go and others).
pub mod platform;
/// English spelling check (grammar/*.ts).
pub mod spelling;
/// WebDAV sync (sync.go).
pub mod sync;
/// Table grid and editing operations (tableOps.ts, prosemirror-tables).
pub mod table;
/// Self-update (update.go).
pub mod update;
/// The file tree's operations (fsops.go).
pub mod workspace;
/// The emoji the picker offers (emoji/catalogue.json).
pub mod emoji;
/// Heading numbers (outline.ts).
pub mod outline;
/// Find in the note (searchHighlight.ts).
pub mod search;
/// Word count (wordcount.ts).
pub mod wordcount;
/// Typed web and mail addresses (linkifyjs).
pub mod linkify;
