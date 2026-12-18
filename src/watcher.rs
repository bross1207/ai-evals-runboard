//! Watches a folder of `.jsonl` files on a background thread and sends new
//! events to the UI. It polls: every pass it reads whatever each file has
//! gained since the last pass. That is simple, works the same on every
//! platform, and is plenty fast for a dashboard.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::event::{parse_line, Event};

const POLL_INTERVAL: Duration = Duration::from_millis(400);

#[derive(Debug)]
pub enum Update {
    /// New events, in file order, plus how many lines could not be parsed.
    Events { events: Vec<Event>, bad_lines: usize },
    /// A file was replaced or shortened; forget this run and re-read it.
    Reset { run: String },
    /// The folder could not be read.
    FolderError(String),
}

/// Handle to a running watcher. Dropping it stops the thread.
pub struct Watcher {
    stop: Arc<AtomicBool>,
}

impl Watcher {
    /// `wake` is called after each update is sent (the app repaints).
    pub fn spawn(folder: PathBuf, tx: Sender<Update>, wake: impl Fn() + Send + 'static) -> Watcher {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        thread::spawn(move || {
            let mut tails: HashMap<PathBuf, Tail> = HashMap::new();
            let mut reported_error = false;
            while !stop_flag.load(Ordering::Relaxed) {
                match poll(&folder, &mut tails) {
                    Ok(updates) => {
                        reported_error = false;
                        let any = !updates.is_empty();
                        for update in updates {
                            if tx.send(update).is_err() {
                                return; // UI is gone
                            }
                        }
                        if any {
                            wake();
                        }
                    }
                    Err(message) => {
                        if !reported_error {
                            reported_error = true;
                            if tx.send(Update::FolderError(message)).is_err() {
                                return;
                            }
                            wake();
                        }
                    }
                }
                thread::sleep(POLL_INTERVAL);
            }
        });
        Watcher { stop }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Read position in one file.
#[derive(Default)]
struct Tail {
    /// Bytes consumed so far; always just after a newline.
    offset: u64,
}

/// One pass over the folder.
fn poll(folder: &Path, tails: &mut HashMap<PathBuf, Tail>) -> Result<Vec<Update>, String> {
    let entries = std::fs::read_dir(folder)
        .map_err(|e| format!("Cannot read {}: {e}", folder.display()))?;

    let mut files: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl") && path.is_file())
        .collect();
    files.sort(); // run ids start with a timestamp, so this is oldest first

    let mut updates = Vec::new();
    for path in files {
        let tail = tails.entry(path.clone()).or_default();
        // A file that can't be read right now is retried on the next pass.
        if let Ok(mut found) = read_new_lines(&path, tail) {
            updates.append(&mut found);
        }
    }
    Ok(updates)
}

/// Reads the complete lines added to `path` since the last call.
fn read_new_lines(path: &Path, tail: &mut Tail) -> std::io::Result<Vec<Update>> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut updates = Vec::new();

    if len < tail.offset {
        // Shorter than what we've read: the file was replaced.
        tail.offset = 0;
        if let Some(stem) = path.file_stem() {
            updates.push(Update::Reset { run: stem.to_string_lossy().into_owned() });
        }
    }
    if len == tail.offset {
        return Ok(updates);
    }

    file.seek(SeekFrom::Start(tail.offset))?;
    let mut bytes = Vec::with_capacity((len - tail.offset) as usize);
    file.read_to_end(&mut bytes)?;

    // Only consume up to the last newline. A partial final line means the
    // writer is mid-write; it will be picked up next pass (SPEC.md §6).
    let Some(last_newline) = bytes.iter().rposition(|&b| b == b'\n') else {
        return Ok(updates);
    };
    tail.offset += last_newline as u64 + 1;

    let mut events = Vec::new();
    let mut bad_lines = 0;
    for line in bytes[..last_newline].split(|&b| b == b'\n') {
        let line = String::from_utf8_lossy(line);
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match parse_line(line) {
            Ok(event) => events.push(event),
            Err(_) => bad_lines += 1,
        }
    }
    if !events.is_empty() || bad_lines > 0 {
        updates.push(Update::Events { events, bad_lines });
    }
    Ok(updates)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A fresh folder under the system temp directory.
    fn temp_folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("runboard-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn log_line(run: &str, message: &str) -> String {
        format!(r#"{{"v":1,"ts":"2026-12-16T21:00:00Z","run":"{run}","kind":"log","level":"info","message":"{message}"}}"#)
    }

    fn counts(updates: &[Update]) -> (usize, usize) {
        updates.iter().fold((0, 0), |(events, bad), update| match update {
            Update::Events { events: e, bad_lines } => (events + e.len(), bad + bad_lines),
            _ => (events, bad),
        })
    }

    #[test]
    fn tails_files_as_they_grow() {
        let folder = temp_folder("tail");
        let path = folder.join("r1.jsonl");
        let mut tails = HashMap::new();

        // Empty folder: nothing to report.
        assert!(poll(&folder, &mut tails).unwrap().is_empty());

        let mut file = File::create(&path).unwrap();
        writeln!(file, "{}", log_line("r1", "one")).unwrap();
        writeln!(file, "{}", log_line("r1", "two")).unwrap();
        assert_eq!(counts(&poll(&folder, &mut tails).unwrap()), (2, 0));

        // Nothing new: nothing reported, nothing re-read.
        assert!(poll(&folder, &mut tails).unwrap().is_empty());

        // A half-written line is left alone until its newline arrives.
        let third = log_line("r1", "three");
        let (head, rest) = third.split_at(30);
        write!(file, "{head}").unwrap();
        file.flush().unwrap();
        assert!(poll(&folder, &mut tails).unwrap().is_empty());
        writeln!(file, "{rest}").unwrap();
        assert_eq!(counts(&poll(&folder, &mut tails).unwrap()), (1, 0));

        // Bad lines are counted; blank lines and other files are ignored.
        writeln!(file, "not json\n\n{}", log_line("r1", "four")).unwrap();
        std::fs::write(folder.join("notes.txt"), "ignore me\n").unwrap();
        assert_eq!(counts(&poll(&folder, &mut tails).unwrap()), (1, 1));

        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn reports_a_replaced_file_and_reads_it_again() {
        let folder = temp_folder("reset");
        let path = folder.join("r2.jsonl");
        let mut tails = HashMap::new();

        std::fs::write(&path, format!("{}\n{}\n", log_line("r2", "a"), log_line("r2", "b"))).unwrap();
        assert_eq!(counts(&poll(&folder, &mut tails).unwrap()), (2, 0));

        std::fs::write(&path, format!("{}\n", log_line("r2", "c"))).unwrap();
        let updates = poll(&folder, &mut tails).unwrap();
        assert!(matches!(&updates[0], Update::Reset { run } if run == "r2"));
        assert_eq!(counts(&updates), (1, 0));

        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn reads_every_line_of_the_bundled_samples() {
        let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("sample-runs");
        let (events, bad) = counts(&poll(&samples, &mut HashMap::new()).unwrap());
        assert!(events > 100, "only {events} events in sample-runs");
        assert_eq!(bad, 0);
    }

    #[test]
    fn missing_folder_is_an_error_not_a_panic() {
        let missing = std::env::temp_dir().join("runboard-test-does-not-exist");
        let err = poll(&missing, &mut HashMap::new()).unwrap_err();
        assert!(err.starts_with("Cannot read"));
    }

    #[test]
    fn watcher_thread_delivers_updates_and_stops_when_dropped() {
        let folder = temp_folder("thread");
        std::fs::write(folder.join("r3.jsonl"), format!("{}\n", log_line("r3", "hello"))).unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        let watcher = Watcher::spawn(folder.clone(), tx, || {});
        let update = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(counts(&[update]), (1, 0));

        drop(watcher);
        // After the stop flag is seen the thread exits and the channel closes.
        let closed = (0..50).any(|_| {
            thread::sleep(Duration::from_millis(100));
            matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected))
        });
        assert!(closed, "watcher thread did not stop");

        std::fs::remove_dir_all(&folder).unwrap();
    }
}
