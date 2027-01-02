//! Reports files that change on disk while the app shows them.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use rune_fs_watch::{EventKind, RecursiveMode, WatchEvent, Watcher};

use crate::desktop::library;
use crate::formats;

/// A burst of changes is over once nothing changed for this long.
const QUIET: Duration = Duration::from_millis(300);
/// A burst that goes on is reported this often.
const LONGEST: Duration = Duration::from_secs(2);
/// A burst that touches more paths is reported as [`Changes::unknown`].
const MAX_PATHS: usize = 4096;

/// What a burst of changes left behind.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Changes {
    /// Anything may have changed, because there was too much to follow.
    pub(crate) unknown: bool,
    /// Supported files that were added or written.
    pub(crate) files: Vec<PathBuf>,
    /// Files and folders that are no longer there.
    pub(crate) gone: Vec<PathBuf>,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Targets {
    tree: Option<PathBuf>,
    folder: Option<PathBuf>,
}

enum Message {
    Watch(Targets),
    Event(WatchEvent),
    Stop,
}

/// Works on a thread of its own, because starting to watch a large folder takes long on Linux.
#[derive(Default)]
pub(crate) struct FileWatch {
    /// `None` until it starts.
    messages: Option<Sender<Message>>,
    targets: Targets,
}

impl FileWatch {
    /// Changes go to `report`, on the thread that watches.
    pub(crate) fn start(&mut self, report: impl Fn(Changes) + Send + 'static) {
        let (messages, received) = channel();
        let events = messages.clone();
        let thread = std::thread::Builder::new()
            .name("file-watch".into())
            .spawn(move || run(&received, events, report));
        self.messages = thread.is_ok().then_some(messages);
    }

    /// Watches everything below `tree` and the files directly in `folder`, and nothing else.
    pub(crate) fn watch(&mut self, tree: Option<&Path>, folder: Option<&Path>) {
        let folder = folder.filter(|folder| tree.is_none_or(|tree| !folder.starts_with(tree)));
        let targets = &mut self.targets;
        if targets.tree.as_deref() == tree && targets.folder.as_deref() == folder {
            return;
        }
        targets.tree = tree.map(Path::to_owned);
        targets.folder = folder.map(Path::to_owned);
        if let Some(messages) = &self.messages {
            let _ = messages.send(Message::Watch(targets.clone()));
        }
    }
}

impl Drop for FileWatch {
    fn drop(&mut self) {
        if let Some(messages) = &self.messages {
            let _ = messages.send(Message::Stop);
        }
    }
}

/// Without a watcher, or for a folder it cannot watch, changes still show when the window gets
/// the focus.
fn run(messages: &Receiver<Message>, events: Sender<Message>, report: impl Fn(Changes)) {
    let watcher = Watcher::new(move |event| {
        if let Ok(event) = event {
            let _ = events.send(Message::Event(event));
        }
    });
    let Ok(mut watcher) = watcher else {
        return;
    };
    let mut watched = Targets::default();
    let mut burst: Option<Burst> = None;
    loop {
        let message = match &burst {
            None => messages.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(burst) => match burst.due().checked_duration_since(Instant::now()) {
                Some(left) => messages.recv_timeout(left),
                None => Err(RecvTimeoutError::Timeout),
            },
        };
        match message {
            Ok(Message::Watch(targets)) => {
                for path in [&watched.tree, &watched.folder].into_iter().flatten() {
                    let _ = watcher.unwatch(path);
                }
                if let Some(tree) = &targets.tree {
                    let _ = watcher.watch(tree, RecursiveMode::Recursive);
                }
                if let Some(folder) = &targets.folder {
                    let _ = watcher.watch(folder, RecursiveMode::NonRecursive);
                }
                watched = targets;
            }
            Ok(Message::Event(event)) => {
                if matters(&event) {
                    burst.get_or_insert_with(Burst::new).add(event);
                }
            }
            Ok(Message::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
                let changes = burst.take().map(Burst::changes).unwrap_or_default();
                if changes != Changes::default() {
                    report(changes);
                }
            }
        }
    }
}

/// Folders tell nothing about themselves when something in them is written, and other files
/// are not shown.
fn matters(event: &WatchEvent) -> bool {
    event.need_rescan()
        || event.kind != EventKind::Modify
        || event
            .paths
            .iter()
            .any(|path| formats::is_supported_path(path))
}

struct Burst {
    first: Instant,
    last: Instant,
    unknown: bool,
    paths: HashSet<PathBuf>,
}

impl Burst {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            first: now,
            last: now,
            unknown: false,
            paths: HashSet::new(),
        }
    }

    fn due(&self) -> Instant {
        (self.last + QUIET).min(self.first + LONGEST)
    }

    fn add(&mut self, event: WatchEvent) {
        self.last = Instant::now();
        self.unknown |= event.need_rescan() || self.paths.len() > MAX_PATHS;
        if self.unknown {
            self.paths.clear();
        } else {
            self.paths.extend(event.paths);
        }
    }

    fn changes(self) -> Changes {
        let mut changes = Changes {
            unknown: self.unknown,
            ..Changes::default()
        };
        for path in self.paths {
            match std::fs::metadata(&path) {
                Ok(metadata) if metadata.is_dir() => {
                    let found = library::scan(&path, &AtomicBool::new(false));
                    changes.files.extend(found.unwrap_or_default().files);
                }
                Ok(_) if formats::is_supported_path(&path) => changes.files.push(path),
                Ok(_) => {}
                Err(_) => changes.gone.push(path),
            }
        }
        changes
            .files
            .retain(|path| !library::is_beside_regions(path));
        changes
    }
}
