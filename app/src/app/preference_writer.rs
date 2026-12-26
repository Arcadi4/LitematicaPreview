//! One writer per window. A save in progress finishes before the latest pending snapshot.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use parking_lot::{Condvar, Mutex};

use super::Dispatch;
use crate::preferences::Preferences;

#[derive(Default)]
pub(crate) struct PreferenceWriter {
    worker: Cell<Option<Worker>>,
    revision: u64,
}

struct Worker {
    queue: Arc<Queue>,
    thread: JoinHandle<()>,
}

#[derive(Default)]
struct Queue {
    state: Mutex<State>,
    wake: Condvar,
}

#[derive(Default)]
struct State {
    pending: Option<Snapshot>,
    closing: bool,
}

struct Snapshot {
    path: PathBuf,
    preferences: Preferences,
    dispatch: Option<Dispatch>,
    revision: u64,
}

impl PreferenceWriter {
    pub(crate) fn submit(
        &mut self,
        path: &Path,
        preferences: &Preferences,
        dispatch: Option<&Dispatch>,
    ) -> Result<(), String> {
        let worker = match self.worker.get_mut() {
            Some(worker) => worker,
            slot @ None => slot.insert(Worker::start()?),
        };
        self.revision += 1;
        let snapshot = Snapshot {
            path: path.to_owned(),
            preferences: preferences.clone(),
            dispatch: dispatch.cloned(),
            revision: self.revision,
        };
        worker.queue.state.lock().pending = Some(snapshot);
        worker.queue.wake.notify_one();
        Ok(())
    }

    /// Drain and join on quit. If the OS cancels shutdown, the next edit starts a new worker.
    pub(crate) fn flush(&self) {
        if let Some(worker) = self.worker.take() {
            worker.queue.state.lock().closing = true;
            worker.queue.wake.notify_one();
            let _ = worker.thread.join();
        }
    }
}

impl Drop for PreferenceWriter {
    fn drop(&mut self) {
        self.flush();
    }
}

impl Worker {
    fn start() -> Result<Self, String> {
        let queue = Arc::new(Queue::default());
        let jobs = Arc::clone(&queue);
        let thread = thread::Builder::new()
            .name("preference-writer".into())
            .spawn(move || {
                while let Some(snapshot) = jobs.next() {
                    snapshot.save();
                }
            })
            .map_err(|error| format!("Could not start saving preferences: {error}"))?;
        Ok(Self { queue, thread })
    }
}

impl Queue {
    fn next(&self) -> Option<Snapshot> {
        let mut state = self.state.lock();
        self.wake
            .wait_while(&mut state, |s| s.pending.is_none() && !s.closing);
        state.pending.take()
    }
}

impl Snapshot {
    fn save(self) {
        if let Err(error) = self.preferences.save(&self.path)
            && let Some(dispatch) = self.dispatch
        {
            dispatch.update(move |app, _| {
                // A newer edit can succeed before the UI handles this failure.
                if app.preference_writer.revision != self.revision {
                    return false;
                }
                app.notice = Some(error);
                true
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;
    use crate::app::App;

    #[test]
    fn closing_after_a_burst_writes_only_the_latest_pending_snapshot() {
        let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&path).unwrap();
        let mut writer = PreferenceWriter::default();
        let mut preferences = Preferences::default();

        // Hold the worker in the wake callback after a failed rename onto a directory.
        let (send, receive) = mpsc::channel();
        let gate = Arc::new(Mutex::new(()));
        let worker_gate = Arc::clone(&gate);
        let dispatch = Dispatch {
            send,
            wake: Arc::new(move || drop(worker_gate.lock())),
        };
        let hold = gate.lock();
        writer.submit(&path, &preferences, Some(&dispatch)).unwrap();
        let _failure = receive.recv_timeout(Duration::from_secs(5)).unwrap();

        let obsolete = path.join("obsolete.json");
        for fov in 30..60 {
            preferences.set_fov(fov as f32);
            writer.submit(&obsolete, &preferences, None).unwrap();
        }
        let latest = path.join("preferences.json");
        preferences.set_fov(95.0);
        writer.submit(&latest, &preferences, None).unwrap();
        drop(hold);
        drop(writer);

        assert!(!obsolete.exists());
        assert_eq!(Preferences::load(&latest).unwrap().fov, 95.0);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn save_failures_reach_the_notice_unless_a_newer_edit_supersedes_them() {
        let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&path).unwrap();
        let mut app = App::new();
        let dispatch = Dispatch {
            send: app.send.clone(),
            wake: Arc::new(|| ()),
        };
        let fail = |app: &mut App| {
            app.preference_writer
                .submit(&path, &app.preferences, Some(&dispatch))
                .unwrap();
            app.preference_writer.flush();
            app.receive.try_recv().unwrap()
        };
        let mut tx = rune::Tx::default();
        let current = fail(&mut app);
        assert!(current(&mut app, &mut tx));
        assert!(
            app.notice
                .as_deref()
                .unwrap()
                .contains("Could not save preferences")
        );

        let stale = fail(&mut app);
        let latest = path.join("preferences.json");
        app.preference_writer
            .submit(&latest, &app.preferences, Some(&dispatch))
            .unwrap();
        app.preference_writer.flush();
        assert!(latest.is_file());
        app.notice = Some("Binding changed".into());
        assert!(!stale(&mut app, &mut tx));
        assert_eq!(app.notice.as_deref(), Some("Binding changed"));
        std::fs::remove_dir_all(path).unwrap();
    }
}
