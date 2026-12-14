//! Project storage: per project a folder with a split project (`<name>/<name>.oecp`
//! with one file per page and record, see `openecraft_core::storage`; it opens in the
//! editor like any other project) and a state file (`<name>.state.json`: revision,
//! id counter, who created and last changed it, what it was copied from) in the data
//! directory. A change writes only the files it concerns,
//! each atomically.

use openecraft_core::collab::{name_key, stored_name, CopySource, ProjectMeta, ID_BLOCK};
use openecraft_core::model::{Project, NEWEST_FORMAT};
use openecraft_core::store::split_folder::{self as folder, Tracked};
use openecraft_core::storage::INDEX_EXT;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};

/// Project files of earlier versions of the server.
const OLD_EXT: &str = "oec";
const STATE_EXT: &str = "state.json";
/// Earlier revisions kept per project (in memory) to find what a save changed.
pub const KEPT_REVISIONS: usize = 16;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    revision: u64,
    next_id: u64,
    /// Missing in the state files of earlier versions: not known.
    #[serde(flatten)]
    meta: ProjectMeta,
    /// The project it was copied from.
    #[serde(skip_serializing_if = "Option::is_none")]
    copied_from: Option<CopySource>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub project: Project,
    /// Incremented on every change of the project.
    pub revision: u64,
    /// First object id not given to a session yet.
    pub next_id: u64,
    /// Who created and last changed the project.
    pub meta: ProjectMeta,
    /// The project it was copied from.
    pub copied_from: Option<CopySource>,
}

/// What the server needs of the place its projects are kept. [`Store`] keeps them in a data
/// directory; another implementation (a database with object storage) can take its place
/// without a change of the routes. Reads give the project of the current revision from
/// memory: an implementation outside the process keeps what it loaded.
pub trait ProjectStore: Send {
    /// Names of the projects, in order.
    fn names(&self) -> Box<dyn Iterator<Item = &str> + '_>;
    fn len(&self) -> usize {
        self.names().count()
    }
    fn get(&self, name: &str) -> Option<&Entry>;
    /// The project as of `revision`: the current one or one of the kept revisions.
    fn at(&self, name: &str, revision: u64) -> Option<&Project>;
    /// The project whose name differs from `name` at most in case.
    fn taken(&self, name: &str) -> Option<&str>;
    /// Adds a new project of `user` (the caller checks that the name is free).
    fn create(&mut self, name: &str, project: Project, user: &str, now: u64, from: Option<CopySource>) -> io::Result<()>;
    /// Replaces the project; a new revision if it changed. Returns the revision.
    fn save(&mut self, name: &str, project: Project, user: &str, now: u64) -> io::Result<u64>;
    fn delete(&mut self, name: &str) -> io::Result<()>;
    /// Reserves [`ID_BLOCK`] object ids for a session; returns the first one.
    fn reserve_ids(&mut self, name: &str) -> io::Result<u64>;
}

impl ProjectStore for Store {
    fn names(&self) -> Box<dyn Iterator<Item = &str> + '_> {
        Box::new(self.projects.keys().map(String::as_str))
    }
    fn len(&self) -> usize {
        self.projects.len()
    }
    fn get(&self, name: &str) -> Option<&Entry> {
        Store::get(self, name)
    }
    fn at(&self, name: &str, revision: u64) -> Option<&Project> {
        Store::at(self, name, revision)
    }
    fn taken(&self, name: &str) -> Option<&str> {
        Store::taken(self, name)
    }
    fn create(&mut self, name: &str, project: Project, user: &str, now: u64, from: Option<CopySource>) -> io::Result<()> {
        Store::create(self, name, project, user, now, from)
    }
    fn save(&mut self, name: &str, project: Project, user: &str, now: u64) -> io::Result<u64> {
        Store::save(self, name, project, user, now)
    }
    fn delete(&mut self, name: &str) -> io::Result<()> {
        Store::delete(self, name)
    }
    fn reserve_ids(&mut self, name: &str) -> io::Result<u64> {
        Store::reserve_ids(self, name)
    }
}

pub struct Store {
    dir: Option<PathBuf>,
    pub projects: BTreeMap<String, Entry>,
    /// The last [`KEPT_REVISIONS`] revisions before the current one, oldest first.
    past: BTreeMap<String, VecDeque<(u64, Project)>>,
    /// The files of each project as they were written: a save writes what changed.
    tracked: BTreeMap<String, Option<Tracked>>,
    /// Projects of a newer format found at start: left alone on disk, their names stay taken.
    skipped: Vec<String>,
}

impl Store {
    /// A store that is not persisted (tests).
    #[cfg(test)]
    pub fn in_memory() -> Store {
        Store { dir: None, projects: BTreeMap::new(), past: BTreeMap::new(), tracked: BTreeMap::new(), skipped: Vec::new() }
    }

    /// Opens (and creates) the data directory and loads its projects. Project files
    /// of earlier versions (`<name>.oec`) are converted to split projects first.
    pub fn open(dir: &Path) -> io::Result<Store> {
        std::fs::create_dir_all(dir)?;
        // Name → the project is still a project file of an earlier version.
        let mut found: BTreeMap<String, bool> = BTreeMap::new();
        for file in std::fs::read_dir(dir)? {
            let path = file?.path();
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else { continue };
            let (name, old) = match file_name.strip_suffix(&format!(".{OLD_EXT}")) {
                Some(name) if path.is_file() => (name, true),
                _ if path.is_dir() && index(dir, file_name).is_file() => (file_name, false),
                _ => continue,
            };
            if !stored_name(name) {
                log::warn!("skipping {}: not a valid project name", path.display());
                continue;
            }
            if let Some(other) = found.keys().find(|n| *n != name && name_key(n) == name_key(name)) {
                log::warn!("skipping {}: the name differs from project {other} only in case", path.display());
                continue;
            }
            if !old && found.contains_key(name) {
                log::warn!("{name}.{OLD_EXT} is left alone: the project has a folder already");
            }
            // The folder of a project counts, whichever is found first.
            let old = old && found.get(name).copied().unwrap_or(true);
            found.insert(name.to_string(), old);
        }
        let mut projects = BTreeMap::new();
        let mut tracked = BTreeMap::new();
        let mut skipped = Vec::new();
        for (name, old) in found {
            let path = index(dir, &name);
            let invalid = |e: String| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {e}", path.display()));
            let mut project = if old {
                let file = dir.join(format!("{name}.{OLD_EXT}"));
                let text = std::fs::read_to_string(&file)?;
                // Before it is read: one of a newer format this version cannot read is skipped too.
                if let Err(e) = openecraft_core::archive::refuse_newer_file(text.as_bytes()) {
                    log::error!("skipping {}: {e}", file.display());
                    skipped.push(name);
                    continue;
                }
                let mut project = Project::read_json(&text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {e}", file.display())))?;
                project.normalize();
                let mut files = None;
                folder::save_tracked(&path, &project, &mut files).map_err(io::Error::other)?;
                tracked.insert(name.clone(), files);
                let mut kept = file.clone().into_os_string();
                kept.push(".bak");
                std::fs::rename(&file, &kept)?;
                log::info!("converted {} to a split project in {}; the file is kept as {}", file.display(), path.parent().unwrap_or(dir).display(), Path::new(&kept).display());
                project
            } else {
                let (project, _, files) = match folder::open_tracked(&path) {
                    Ok(read) => read,
                    // A project of a newer format is skipped, not a reason to stop the server.
                    Err(e) if openecraft_core::storage::refuse_newer_index(std::fs::read(&path).ok().as_deref()).is_err() => {
                        log::error!("skipping {}: {e}", path.display());
                        skipped.push(name);
                        continue;
                    }
                    Err(e) => return Err(invalid(e)),
                };
                tracked.insert(name.clone(), Some(files));
                project
            };
            let state_path = dir.join(format!("{name}.{STATE_EXT}"));
            let state: State = match std::fs::read_to_string(&state_path) {
                Ok(text) => serde_json::from_str(&text).map_err(|e| invalid(e.to_string()))?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => State::default(),
                Err(e) => return Err(e),
            };
            let next_id = state.next_id.max(project.next_id);
            // The project files no longer hold the counter: the state file does.
            project.next_id = next_id;
            projects.insert(name, Entry { project, revision: state.revision.max(1), next_id, meta: state.meta, copied_from: state.copied_from });
        }
        Ok(Store { dir: Some(dir.to_path_buf()), projects, past: BTreeMap::new(), tracked, skipped })
    }

    pub fn get(&self, name: &str) -> Option<&Entry> {
        self.projects.get(name)
    }

    /// The project as of `revision`: the current one or one of the kept revisions.
    pub fn at(&self, name: &str, revision: u64) -> Option<&Project> {
        match self.projects.get(name) {
            Some(e) if e.revision == revision => Some(&e.project),
            _ => self.past.get(name)?.iter().find(|(r, _)| *r == revision).map(|(_, p)| p),
        }
    }

    /// The project whose name differs from `name` at most in case: both would be
    /// the same file on Windows and macOS.
    pub fn taken(&self, name: &str) -> Option<&str> {
        let key = name_key(name);
        self.projects.keys().chain(&self.skipped).find(|n| name_key(n) == key).map(String::as_str)
    }

    /// Stores `entry` under `name`: in memory only if writing the files succeeded.
    fn put(&mut self, name: &str, mut entry: Entry) -> io::Result<()> {
        entry.project.next_id = entry.next_id;
        if let Some(dir) = &self.dir {
            let path = index(dir, name);
            let files = self.tracked.entry(name.to_string()).or_default();
            match folder::save_tracked(&path, &entry.project, files) {
                Ok(saved) if saved.foreign > 0 => log::warn!("{}: {} files were changed by another program; they are not part of the project until the server is started again", path.display(), saved.foreign),
                Ok(_) => {}
                // The server's project counts: files another program changed are replaced.
                Err(e) => {
                    log::warn!("{e}; the files are replaced by the project of the server");
                    *files = None;
                    folder::save_tracked(&path, &entry.project, files).map_err(io::Error::other)?;
                }
            }
            let state = State { revision: entry.revision, next_id: entry.next_id, meta: entry.meta.clone(), copied_from: entry.copied_from.clone() };
            write(&dir.join(format!("{name}.{STATE_EXT}")), &serde_json::to_string_pretty(&state).map_err(io::Error::other)?)?;
        }
        self.projects.insert(name.to_string(), entry);
        Ok(())
    }

    /// Adds a new project of `user` (the caller checks that the name is free); `now`
    /// in seconds since 1970, `from` the project it is a copy of. If its files cannot
    /// be written, nothing of it stays.
    pub fn create(&mut self, name: &str, mut project: Project, user: &str, now: u64, from: Option<CopySource>) -> io::Result<()> {
        refuse_newer(&project)?;
        // The files of a skipped project are not written over (nor removed when that fails).
        if let Some(other) = self.skipped.iter().find(|n| name_key(n) == name_key(name)) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{other} is a project of a newer format on disk")));
        }
        project.normalize();
        let next_id = project.next_id;
        let result = self.put(name, Entry { project, revision: 1, next_id, meta: ProjectMeta::created(user, now), copied_from: from });
        if result.is_err() {
            self.tracked.remove(name);
            if let Some(dir) = &self.dir {
                let _ = std::fs::remove_dir_all(dir.join(name));
                let _ = std::fs::remove_file(dir.join(format!("{name}.{STATE_EXT}")));
            }
        }
        result
    }

    /// Replaces the project; a new revision, last changed by `user` at `now`, if it
    /// changed. Returns the revision.
    pub fn save(&mut self, name: &str, project: Project, user: &str, now: u64) -> io::Result<u64> {
        refuse_newer(&project)?;
        let Some(old) = self.projects.get(name) else {
            return Err(io::Error::new(io::ErrorKind::NotFound, name.to_string()));
        };
        let mut project = project;
        project.next_id = old.next_id;
        project.format = project.file_format();
        if project == old.project {
            return Ok(old.revision);
        }
        let before = (old.revision, old.project.clone());
        let mut meta = old.meta.clone();
        meta.changed(user, now);
        let entry = Entry { project, revision: old.revision + 1, next_id: old.next_id, meta, copied_from: old.copied_from.clone() };
        let revision = entry.revision;
        self.put(name, entry)?;
        let past = self.past.entry(name.to_string()).or_default();
        past.push_back(before);
        if past.len() > KEPT_REVISIONS {
            past.pop_front();
        }
        Ok(revision)
    }

    /// Removes the project with its folder and state file.
    pub fn delete(&mut self, name: &str) -> io::Result<()> {
        if self.projects.remove(name).is_none() {
            return Err(io::Error::new(io::ErrorKind::NotFound, name.to_string()));
        }
        self.past.remove(name);
        self.tracked.remove(name);
        if let Some(dir) = &self.dir {
            let removed = [std::fs::remove_dir_all(dir.join(name)), std::fs::remove_file(dir.join(format!("{name}.{STATE_EXT}")))];
            for result in removed {
                match result {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Reserves [`ID_BLOCK`] object ids for a session; returns the first one.
    pub fn reserve_ids(&mut self, name: &str) -> io::Result<u64> {
        let Some(entry) = self.projects.get_mut(name) else {
            return Err(io::Error::new(io::ErrorKind::NotFound, name.to_string()));
        };
        // Only the counter changes, and it is kept in the state file, not in the project
        // files: nothing of the project is cloned, compared or written again.
        let first = entry.next_id;
        entry.next_id += ID_BLOCK;
        entry.project.next_id = entry.next_id;
        if let Some(dir) = &self.dir {
            let state = State { revision: entry.revision, next_id: entry.next_id, meta: entry.meta.clone(), copied_from: entry.copied_from.clone() };
            let written = serde_json::to_string_pretty(&state).map_err(io::Error::other).and_then(|text| write(&dir.join(format!("{name}.{STATE_EXT}")), &text));
            if let Err(e) = written {
                entry.next_id = first;
                entry.project.next_id = first;
                return Err(e);
            }
        }
        Ok(first)
    }
}

/// Why a project of the file format `format` is refused (D-R5): one of a newer format is
/// neither opened nor accepted, this server would stamp what it cannot upgrade with its
/// own format. The server names itself: the one to update.
pub fn newer_refusal(format: u32) -> Option<String> {
    (format > NEWEST_FORMAT).then(|| openecraft_i18n::tr_fmt!("The project server ({}) accepts file formats up to {}; the project is in format {}. Update the server.", env!("CARGO_PKG_VERSION"), NEWEST_FORMAT, format))
}

fn refuse_newer(project: &Project) -> io::Result<()> {
    newer_refusal(project.format).map_or(Ok(()), |e| Err(io::Error::new(io::ErrorKind::InvalidInput, e)))
}

/// Index file of the project `name` in the data directory.
fn index(dir: &Path, name: &str) -> PathBuf {
    dir.join(name).join(format!("{name}.{INDEX_EXT}"))
}

/// Writes a temporary file first so a crash never leaves a half written file.
fn write(path: &Path, content: &str) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests;
