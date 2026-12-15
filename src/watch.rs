use crate::{naming, startup};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File, Metadata},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError},
    thread,
    time::{Duration, Instant, SystemTime},
};

const SCAN_INTERVAL: Duration = Duration::from_secs(1);
const SETTLE_TIME: Duration = Duration::from_secs(4);
const HISTORY_LIMIT: usize = 60;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Stamp {
    bytes: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

impl Stamp {
    fn read(path: &Path) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Expected a regular file",
            ));
        }
        Self::from_metadata(&metadata)
    }

    fn from_metadata(metadata: &Metadata) -> io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            bytes: metadata.len(),
            modified: metadata.modified()?,
            created: metadata.created().ok(),
            #[cfg(unix)]
            device: metadata.dev(),
            #[cfg(unix)]
            inode: metadata.ino(),
        })
    }

    fn same_file(self, other: Self) -> bool {
        #[cfg(unix)]
        {
            self.device == other.device
                && self.inode == other.inode
                && self.created == other.created
        }
        #[cfg(windows)]
        {
            self.created == other.created
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub enum Outcome {
    Renamed(PathBuf),
    Restored,
    Skipped(String),
    Failed(String),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Activity {
    pub id: u64,
    pub source: PathBuf,
    stamp: Stamp,
    pub outcome: Outcome,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Settings {
    #[serde(default = "existing_setup")]
    pub setup_complete: bool,
    #[serde(default = "automatic_updates_default")]
    pub automatic_updates: bool,
    pub active: bool,
    pub folders: Vec<PathBuf>,
    pub history: Vec<Activity>,
    next_id: u64,
}

fn existing_setup() -> bool {
    true
}

fn automatic_updates_default() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            setup_complete: false,
            automatic_updates: automatic_updates_default(),
            active: false,
            folders: dirs::download_dir()
                .and_then(|path| path.canonicalize().ok())
                .filter(|path| path.is_dir() && path.to_str().is_some())
                .into_iter()
                .collect(),
            history: Vec::new(),
            next_id: 1,
        }
    }
}

#[derive(Clone, Default, PartialEq)]
pub struct Snapshot {
    pub settings: Settings,
    pub blocked: bool,
    pub message: Option<String>,
    pub folder_error: Option<String>,
    pub processing: Option<PathBuf>,
    pub startup_enabled: bool,
    pub startup_error: Option<String>,
}

#[derive(Clone)]
pub enum Action {
    Active(bool),
    SetStartup(bool),
    SetAutomaticUpdates(bool),
    FinishSetup { active: bool, startup: bool },
    Add(PathBuf),
    Remove(PathBuf),
    Undo(u64),
    Retry(u64),
}

struct Storage {
    directory: PathBuf,
    _lock: File,
}

impl Storage {
    fn open(directory: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(&directory)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join("instance.lock"))?;
        lock.try_lock().map_err(|error| {
            io::Error::other(format!(
                "Could not lock Prudown's data directory. Another instance may be open. {error}"
            ))
        })?;
        Ok(Self {
            directory,
            _lock: lock,
        })
    }

    fn load(&self) -> io::Result<Settings> {
        match fs::read(self.directory.join("settings.json")) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Settings::default()),
            Err(error) => Err(error),
        }
    }

    fn save(&self, settings: &Settings) -> io::Result<()> {
        let mut temp = tempfile::NamedTempFile::new_in(&self.directory)?;
        serde_json::to_writer_pretty(&mut temp, settings)?;
        temp.write_all(b"\n")?;
        temp.as_file().sync_all()?;
        temp.persist(self.directory.join("settings.json"))?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Entry {
    stamp: Stamp,
    pending_since: Option<Instant>,
}

type Inventory = HashMap<PathBuf, Entry>;

fn scan(
    folder: &Path,
    previous: Option<&Inventory>,
    active: bool,
    now: Instant,
) -> io::Result<Inventory> {
    let mut next = Inventory::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if !kind.is_file()
            || path
                .file_name()
                .and_then(|name| name.to_str())
                .is_none_or(|name| name.starts_with('.'))
            || !naming::supported(&path)
            || !naming::needs_name(&path)
        {
            continue;
        }
        let stamp = match Stamp::read(&path) {
            Ok(stamp) => stamp,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let pending_since = if active {
            previous.and_then(|items| match items.get(&path) {
                Some(old) if old.stamp == stamp => old.pending_since,
                Some(old) if old.pending_since.is_some() => Some(now),
                Some(old) if old.stamp.same_file(stamp) => None,
                Some(_) => Some(now),
                None => Some(now),
            })
        } else {
            None
        };
        next.insert(
            path,
            Entry {
                stamp,
                pending_since,
            },
        );
    }
    Ok(next)
}

struct Job {
    path: PathBuf,
    entry: Entry,
    receiver: Receiver<Result<Option<String>, String>>,
}

struct Watcher {
    storage: Storage,
    state: Snapshot,
    inventories: HashMap<PathBuf, Inventory>,
    job: Option<Job>,
}

impl Watcher {
    fn new(storage: Storage) -> io::Result<Self> {
        let settings = storage.load()?;
        let (startup_enabled, startup_error) = match startup::enabled() {
            Ok(enabled) => (enabled, None),
            Err(error) => (false, Some(error.to_string())),
        };
        Ok(Self {
            storage,
            state: Snapshot {
                settings,
                startup_enabled,
                startup_error,
                ..Snapshot::default()
            },
            inventories: HashMap::new(),
            job: None,
        })
    }

    fn rescan(&mut self, now: Instant) {
        self.state.folder_error = None;
        for folder in &self.state.settings.folders {
            match scan(
                folder,
                self.inventories.get(folder),
                self.state.settings.active,
                now,
            ) {
                Ok(inventory) => {
                    self.inventories.insert(folder.clone(), inventory);
                }
                Err(error) => {
                    self.inventories.remove(folder);
                    if self.state.folder_error.is_none() {
                        self.state.folder_error =
                            Some(format!("Could not watch {}: {error}", folder.display()));
                    }
                }
            }
        }
    }

    fn apply(&mut self, action: Action) {
        self.state.message = None;
        let result = match action {
            Action::Active(active) => self.set_active(active),
            Action::SetStartup(enabled) => self.set_startup(enabled),
            Action::SetAutomaticUpdates(enabled) => {
                self.update_settings(|settings| settings.automatic_updates = enabled)
            }
            Action::FinishSetup { active, startup } => self.finish_setup(active, startup),
            Action::Add(path) => self.add_folder(path),
            Action::Remove(path) => self
                .update_settings(|settings| {
                    settings.folders.retain(|folder| folder != &path);
                    settings.active &= !settings.folders.is_empty();
                })
                .map(|()| {
                    self.inventories.remove(&path);
                    self.rescan(Instant::now());
                }),
            Action::Undo(id) => self.undo(id),
            Action::Retry(id) => self.retry(id),
        };
        if let Err(error) = result {
            self.state.message = Some(error.to_string());
        }
    }

    fn set_active(&mut self, active: bool) -> io::Result<()> {
        if active && (!self.state.settings.setup_complete || self.state.settings.folders.is_empty())
        {
            return Err(io::Error::other(
                "Choose a folder and finish setup before starting.",
            ));
        }
        self.update_settings(|settings| settings.active = active)?;
        // Establish a fresh baseline when resuming and invalidate any old inference.
        self.inventories.clear();
        self.rescan(Instant::now());
        Ok(())
    }

    fn set_startup(&mut self, enabled: bool) -> io::Result<()> {
        startup::set(enabled).map_err(|error| {
            io::Error::other(format!("Could not change launch at login: {error}"))
        })?;
        self.state.startup_enabled = enabled;
        self.state.startup_error = None;
        Ok(())
    }

    fn finish_setup(&mut self, active: bool, startup: bool) -> io::Result<()> {
        let previous_startup = self.state.startup_enabled;
        if startup != previous_startup {
            self.set_startup(startup)?;
        }
        let saved = self.update_settings(|settings| {
            settings.setup_complete = true;
            settings.active = active && !settings.folders.is_empty();
        });
        if let Err(error) = saved {
            if startup != previous_startup
                && let Err(rollback) = self.set_startup(previous_startup)
            {
                return Err(io::Error::other(format!(
                    "Could not save setup: {error}. {rollback}"
                )));
            }
            return Err(error);
        }
        self.inventories.clear();
        self.rescan(Instant::now());
        Ok(())
    }

    fn update_settings(&mut self, change: impl FnOnce(&mut Settings)) -> io::Result<()> {
        let mut settings = self.state.settings.clone();
        change(&mut settings);
        self.storage.save(&settings)?;
        self.state.settings = settings;
        Ok(())
    }

    fn add_folder(&mut self, path: PathBuf) -> io::Result<()> {
        let folder = path.canonicalize()?;
        if folder.to_str().is_none() {
            return Err(io::Error::other("Choose a folder with a Unicode path."));
        }
        if self.state.settings.folders.contains(&folder) {
            return Err(io::Error::other("This folder is already on the list."));
        }
        let inventory = scan(&folder, None, false, Instant::now())?;
        self.update_settings(|settings| settings.folders.push(folder.clone()))?;
        self.inventories.insert(folder, inventory);
        Ok(())
    }

    fn inventory_entry(&mut self, path: &Path) -> Option<&mut Entry> {
        self.inventories.get_mut(path.parent()?)?.get_mut(path)
    }

    fn mark_move(&mut self, source: &Path, target: &Path, stamp: Stamp) {
        if let Some(inventory) = source
            .parent()
            .and_then(|folder| self.inventories.get_mut(folder))
        {
            inventory.remove(source);
            inventory.insert(
                target.to_owned(),
                Entry {
                    stamp,
                    pending_since: None,
                },
            );
        }
    }

    fn tick(&mut self, now: Instant) {
        self.rescan(now);
        if let Some(job) = self.job.take() {
            match job.receiver.try_recv() {
                Ok(result) => self.finish(job, result),
                Err(TryRecvError::Empty) => self.job = Some(job),
                Err(TryRecvError::Disconnected) => {
                    self.finish(job, Err("The Mirage worker stopped.".into()))
                }
            }
        }
        if self.job.is_none() && self.state.settings.active {
            let next = self
                .inventories
                .values()
                .flatten()
                .filter(|(_, entry)| {
                    entry.stamp.bytes > 0
                        && entry.pending_since.is_some_and(|since| {
                            now.saturating_duration_since(since) >= SETTLE_TIME
                        })
                })
                .min_by_key(|(path, entry)| (entry.pending_since, *path))
                .map(|(path, entry)| (path.clone(), *entry));
            if let Some((path, entry)) = next {
                let (sender, receiver) = mpsc::channel();
                let input = path.clone();
                thread::spawn(move || {
                    let _ = sender.send(naming::suggest(&input));
                });
                self.job = Some(Job {
                    path,
                    entry,
                    receiver,
                });
            }
        }
        self.state.processing = self.job.as_ref().and_then(|job| {
            self.inventories
                .get(job.path.parent()?)?
                .get(&job.path)
                .filter(|entry| entry.pending_since == job.entry.pending_since)
                .map(|_| job.path.clone())
        });
    }

    fn finish(&mut self, job: Job, result: Result<Option<String>, String>) {
        let Some(entry) = self.inventory_entry(&job.path) else {
            return;
        };
        if entry.stamp != job.entry.stamp
            || entry.pending_since != job.entry.pending_since
            || Stamp::read(&job.path).ok() != Some(job.entry.stamp)
        {
            return;
        }
        entry.pending_since = None;
        let outcome = match result {
            Ok(Some(stem)) => match naming::rename_unique(&job.path, &stem) {
                Ok(Some(target)) => {
                    self.mark_move(&job.path, &target, job.entry.stamp);
                    Outcome::Renamed(target)
                }
                Ok(None) => Outcome::Skipped("The file already has the suggested name.".into()),
                Err(error) => Outcome::Failed(error.to_string()),
            },
            Ok(None) => Outcome::Skipped("Mirage did not find a usable name.".into()),
            Err(error) => Outcome::Failed(error),
        };
        let entry = Activity {
            id: self.state.settings.next_id,
            source: job.path,
            stamp: job.entry.stamp,
            outcome,
        };
        if let Err(error) = self.update_settings(|settings| {
            settings.next_id += 1;
            settings.history.insert(0, entry.clone());
            settings.history.truncate(HISTORY_LIMIT);
        }) {
            self.state.message = Some(format!("Could not save activity: {error}"));
            if let Outcome::Renamed(target) = &entry.outcome {
                self.rollback(target, &entry.source, entry.stamp);
            }
        }
    }

    fn rollback(&mut self, source: &Path, target: &Path, stamp: Stamp) {
        let result =
            verify_file(source, stamp).and_then(|()| naming::rename_no_replace(source, target));
        match result {
            Ok(()) => self.mark_move(source, target, stamp),
            Err(error) => {
                self.state.message = Some(format!(
                    "Could not save activity or reverse the move of {}: {error}",
                    source.display()
                ));
            }
        }
    }

    fn undo(&mut self, id: u64) -> io::Result<()> {
        let Some(index) = self
            .state
            .settings
            .history
            .iter()
            .position(|entry| entry.id == id)
        else {
            return Ok(());
        };
        let entry = self.state.settings.history[index].clone();
        let Outcome::Renamed(target) = entry.outcome else {
            return Ok(());
        };
        verify_file(&target, entry.stamp)?;
        naming::rename_no_replace(&target, &entry.source).map_err(|error| {
            io::Error::other(format!(
                "Could not restore {}: {error}",
                file_name(&entry.source)
            ))
        })?;
        self.mark_move(&target, &entry.source, entry.stamp);
        if let Err(error) = self.update_settings(|settings| {
            settings.history[index].outcome = Outcome::Restored;
        }) {
            self.rollback(&entry.source, &target, entry.stamp);
            return Err(io::Error::other(
                self.state
                    .message
                    .clone()
                    .unwrap_or_else(|| error.to_string()),
            ));
        }
        Ok(())
    }

    fn retry(&mut self, id: u64) -> io::Result<()> {
        let Some(activity) = self
            .state
            .settings
            .history
            .iter()
            .find(|entry| entry.id == id)
        else {
            return Ok(());
        };
        if !self.state.settings.active || !matches!(activity.outcome, Outcome::Failed(_)) {
            return Err(io::Error::other("Start watching before retrying."));
        }
        let path = activity.source.clone();
        let stamp = activity.stamp;
        verify_file(&path, stamp)?;
        if !naming::needs_name(&path) {
            return Err(io::Error::other(
                "This file no longer matches the renaming filter; its name will be preserved.",
            ));
        }
        let entry = self
            .inventory_entry(&path)
            .ok_or_else(|| io::Error::other("Add this file's folder before retrying."))?;
        entry.pending_since = Some(Instant::now());
        Ok(())
    }
}

fn verify_file(path: &Path, stamp: Stamp) -> io::Result<()> {
    if Stamp::read(path).ok() != Some(stamp) {
        return Err(io::Error::other(format!(
            "{} has moved or changed.",
            file_name(path)
        )));
    }
    Ok(())
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

pub fn run(directory: PathBuf, actions: Receiver<Action>, publish: impl Fn(Snapshot)) {
    let mut watcher = match Storage::open(directory).and_then(Watcher::new) {
        Ok(watcher) => watcher,
        Err(error) => {
            publish(Snapshot {
                blocked: true,
                message: Some(error.to_string()),
                ..Snapshot::default()
            });
            return;
        }
    };
    let mut last_snapshot = None;
    let mut next_scan = Instant::now();
    loop {
        let now = Instant::now();
        if now >= next_scan {
            watcher.tick(now);
            next_scan = now + SCAN_INTERVAL;
        }
        if last_snapshot.as_ref() != Some(&watcher.state) {
            publish(watcher.state.clone());
            last_snapshot = Some(watcher.state.clone());
        }
        match actions.recv_timeout(next_scan.saturating_duration_since(Instant::now())) {
            Ok(action) => watcher.apply(action),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watcher() -> (tempfile::TempDir, PathBuf, Watcher) {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("Downloads");
        fs::create_dir(&folder).unwrap();
        let storage = Storage::open(temp.path().join("config")).unwrap();
        let mut watcher = Watcher::new(storage).unwrap();
        watcher.state.settings.folders = vec![folder.clone()];
        watcher.state.settings.active = true;
        (temp, folder, watcher)
    }

    #[test]
    fn new_files_settle_without_backfilling_or_processing_partial_downloads() {
        let (_temp, folder, mut watcher) = watcher();
        let now = Instant::now();
        let old = folder.join("untitled.png");
        let partial = folder.join("IMG_123.png.crdownload");
        let new = folder.join("IMG_123.png");
        fs::write(&old, "existing").unwrap();
        watcher.rescan(now);
        fs::write(&old, "updated existing file").unwrap();
        fs::write(&partial, "first chunk").unwrap();
        watcher.rescan(now + SCAN_INTERVAL);
        assert!(
            watcher
                .inventory_entry(&old)
                .unwrap()
                .pending_since
                .is_none()
        );
        assert!(watcher.inventory_entry(&partial).is_none());

        fs::rename(partial, &new).unwrap();
        let arrival = now + 2 * SCAN_INTERVAL;
        watcher.rescan(arrival);
        assert_eq!(
            watcher.inventory_entry(&new).unwrap().pending_since,
            Some(arrival)
        );
        fs::write(&new, "first chunk and more").unwrap();
        let changed = arrival + SCAN_INTERVAL;
        watcher.rescan(changed);
        assert_eq!(
            watcher.inventory_entry(&new).unwrap().pending_since,
            Some(changed)
        );
    }

    #[test]
    fn only_generic_and_scrambled_arrivals_are_queued_for_inference() {
        let (_temp, folder, mut watcher) = watcher();
        let now = Instant::now();
        watcher.rescan(now);
        let descriptive = folder.join("chapter1section2page3notes4.pdf");
        let eligible = [
            "Untitled (1).pdf",
            "a8Z3k9M2p7Q4r6T1.jpg",
            "image.jpg",
            "image(1).jpg",
            "asdafasdafa.jpg",
        ]
        .map(|name| folder.join(name));
        for path in eligible.iter().chain([&descriptive]) {
            fs::write(path, "contents").unwrap();
        }
        let arrival = now + SCAN_INTERVAL;
        watcher.rescan(arrival);
        assert!(watcher.inventory_entry(&descriptive).is_none());
        for path in &eligible {
            assert_eq!(
                watcher.inventory_entry(path).unwrap().pending_since,
                Some(arrival)
            );
        }
        // With only a descriptive file left, a tick must not start the worker.
        for path in eligible {
            fs::remove_file(path).unwrap();
        }
        watcher.tick(arrival + SETTLE_TIME);
        assert!(watcher.job.is_none());
        assert!(watcher.state.settings.history.is_empty());
        assert_eq!(fs::read_to_string(descriptive).unwrap(), "contents");
    }

    #[test]
    fn undo_persists_and_never_overwrites_a_new_file_at_the_old_path() {
        let (_temp, folder, mut watcher) = watcher();
        watcher.rescan(Instant::now());
        let path = folder.join("IMG_313.png");
        fs::write(&path, "image").unwrap();
        watcher.rescan(Instant::now());
        let entry = *watcher.inventory_entry(&path).unwrap();
        let (_sender, receiver) = mpsc::channel();
        watcher.finish(
            Job {
                path: path.clone(),
                entry,
                receiver,
            },
            Ok(Some("a-bicycle".into())),
        );
        let target = folder.join("a-bicycle.png");
        assert!(target.exists());
        assert!(!path.exists());

        fs::write(&path, "replacement").unwrap();
        assert!(watcher.undo(1).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "replacement");
        fs::remove_file(&path).unwrap();

        watcher.undo(1).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "image");
        assert!(!target.exists());
        assert!(
            watcher
                .inventory_entry(&path)
                .unwrap()
                .pending_since
                .is_none()
        );
        assert_eq!(
            watcher.storage.load().unwrap().history[0].outcome,
            Outcome::Restored
        );
    }

    #[test]
    fn retry_explains_when_an_older_failure_no_longer_matches_the_filter() {
        let (_temp, folder, mut watcher) = watcher();
        let path = folder.join("chapter1section2page3notes4.pdf");
        fs::write(&path, "document").unwrap();
        let activity = Activity {
            id: 1,
            source: path.clone(),
            stamp: Stamp::read(&path).unwrap(),
            outcome: Outcome::Failed("Previous inference failed".into()),
        };
        // Model a failure saved before the stricter filename filter was added.
        watcher
            .update_settings(|settings| settings.history.push(activity))
            .unwrap();
        let mut watcher = Watcher::new(watcher.storage).unwrap();
        watcher.rescan(Instant::now());

        let error = watcher.retry(1).unwrap_err().to_string();
        assert!(
            error.contains("no longer matches the renaming filter"),
            "{error}"
        );
        assert!(watcher.inventory_entry(&path).is_none());
        assert!(watcher.job.is_none());
        assert_eq!(fs::read_to_string(path).unwrap(), "document");
    }

    #[test]
    fn pausing_discards_an_inflight_suggestion() {
        let (_temp, folder, mut watcher) = watcher();
        watcher.rescan(Instant::now());
        let path = folder.join("IMG_313.png");
        fs::write(&path, "image").unwrap();
        watcher.rescan(Instant::now());
        let entry = *watcher.inventory_entry(&path).unwrap();
        let (_sender, receiver) = mpsc::channel();
        watcher.apply(Action::Active(false));
        watcher.finish(
            Job {
                path: path.clone(),
                entry,
                receiver,
            },
            Ok(Some("a-bicycle".into())),
        );
        assert!(path.exists());
        assert!(watcher.state.settings.history.is_empty());
    }
}
