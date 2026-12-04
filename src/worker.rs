//! One background thread for everything slow: decoding, OCR and encoding what gets exported.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};

use rune::Waker;

use crate::ocr::{Finding, Scanner};
use crate::redact::{Picture, Rect, Style, compose};

pub enum Source {
    Bytes(Vec<u8>),
    Path(PathBuf),
}

pub enum Target {
    Clipboard,
    File(PathBuf),
}

pub enum Job {
    Open {
        seq: u64,
        source: Source,
    },
    Export {
        pic: Picture,
        regions: Vec<Rect>,
        style: Style,
        strength: f32,
        target: Target,
    },
}

pub enum Done {
    Opened {
        seq: u64,
        pic: Picture,
        name: String,
    },
    Scanned {
        seq: u64,
        found: Vec<Finding>,
    },
    Failed {
        seq: u64,
        error: String,
    },
    Copied {
        png: Vec<u8>,
    },
    Saved {
        path: PathBuf,
    },
    ExportFailed {
        error: String,
    },
}

pub struct Worker {
    jobs: mpsc::Sender<Job>,
    done: Arc<Mutex<Vec<Done>>>,
}

impl Worker {
    pub fn start(waker: Waker) -> Worker {
        let (jobs, rx) = mpsc::channel::<Job>();
        let done = Arc::new(Mutex::new(Vec::new()));
        let out = Arc::clone(&done);
        std::thread::Builder::new()
            .name("hush-worker".into())
            .spawn(move || {
                let post = |d: Done| {
                    out.lock().expect("worker results").push(d);
                    waker();
                };
                let scanner = Scanner::load();
                for job in rx {
                    match job {
                        Job::Open { seq, source } => {
                            let opened = match source {
                                Source::Bytes(bytes) => {
                                    Picture::decode(&bytes).map(|p| (p, "Pasted image".to_string()))
                                }
                                Source::Path(path) => std::fs::read(&path)
                                    .map_err(|e| e.to_string())
                                    .and_then(|bytes| {
                                        let name = path.file_stem().map_or("Image".into(), |s| {
                                            s.to_string_lossy().into_owned()
                                        });
                                        Picture::decode(&bytes).map(|p| (p, name))
                                    }),
                            };
                            let (pic, name) = match opened {
                                Ok(opened) => opened,
                                Err(error) => {
                                    post(Done::Failed { seq, error });
                                    continue;
                                }
                            };
                            post(Done::Opened {
                                seq,
                                pic: pic.clone(),
                                name,
                            });
                            match scanner
                                .as_ref()
                                .map_err(Clone::clone)
                                .and_then(|s| s.find(&pic))
                            {
                                Ok(found) => post(Done::Scanned { seq, found }),
                                Err(error) => post(Done::Failed { seq, error }),
                            }
                        }
                        Job::Export {
                            pic,
                            regions,
                            style,
                            strength,
                            target,
                        } => {
                            let png = compose(&pic, &regions, style, strength).png();
                            post(match target {
                                Target::Clipboard => Done::Copied { png },
                                Target::File(path) => match std::fs::write(&path, png) {
                                    Ok(()) => Done::Saved { path },
                                    Err(e) => Done::ExportFailed {
                                        error: e.to_string(),
                                    },
                                },
                            });
                        }
                    }
                }
            })
            .expect("spawn the worker thread");
        Worker { jobs, done }
    }

    pub fn send(&self, job: Job) {
        let _ = self.jobs.send(job);
    }

    pub fn take(&self) -> Vec<Done> {
        std::mem::take(&mut *self.done.lock().expect("worker results"))
    }
}
