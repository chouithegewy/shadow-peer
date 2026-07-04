use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use super::config::BridgeConfig;
use super::magnet::sanitize_magnet_for_tor;
use super::worker::{RqbitWorker, ShadowPeerWorker, WorkerJob};

static JOB_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone)]
pub(crate) struct JobManager {
    config: BridgeConfig,
    jobs: Arc<Mutex<HashMap<String, Job>>>,
    worker: Arc<dyn ShadowPeerWorker>,
}

impl JobManager {
    pub fn new(config: BridgeConfig) -> Self {
        let worker = Arc::new(RqbitWorker::new(config.socks_addr, config.job_timeout));
        Self {
            config,
            jobs: Arc::new(Mutex::new(HashMap::new())),
            worker,
        }
    }

    pub fn start_job(&self, source: &str) -> Result<JobSnapshot, String> {
        let sanitized = sanitize_magnet_for_tor(source)?;
        let id = new_job_id();
        let dir = self.config.cache_dir.join(&id);
        fs::create_dir_all(&dir).map_err(|error| {
            format!("failed to create job cache dir {}: {error}", dir.display())
        })?;
        fs::write(dir.join("source.magnet"), &sanitized.magnet)
            .map_err(|error| format!("failed to write sanitized magnet: {error}"))?;

        let mut job = Job {
            id: id.clone(),
            info_hash: sanitized.info_hash.clone(),
            state: JobState::Queued,
            dropped_udp_trackers: sanitized.dropped_udp_trackers,
            dropped_unsupported_sources: sanitized.dropped_unsupported_sources,
            video_path: None,
            error: None,
            log: Vec::new(),
        };
        job.log(format!(
            "queued {}; dropped {} udp tracker(s), {} unsupported source(s)",
            sanitized.info_hash,
            sanitized.dropped_udp_trackers,
            sanitized.dropped_unsupported_sources
        ));

        {
            let mut jobs = self.jobs.lock().expect("job mutex poisoned");
            jobs.insert(id.clone(), job);
        }

        let manager = self.clone();
        let worker = Arc::clone(&self.worker);
        let worker_job = WorkerJob {
            id: id.clone(),
            source: sanitized.magnet,
            cache_dir: dir,
        };
        thread::spawn(move || run_worker_job(manager, worker, worker_job));

        self.snapshot(&id)
            .ok_or_else(|| "job was not recorded".to_string())
    }

    pub fn snapshot(&self, id: &str) -> Option<JobSnapshot> {
        let jobs = self.jobs.lock().expect("job mutex poisoned");
        jobs.get(id).map(Job::snapshot)
    }

    pub fn snapshots(&self) -> Vec<JobSnapshot> {
        let jobs = self.jobs.lock().expect("job mutex poisoned");
        let mut snapshots = jobs.values().map(Job::snapshot).collect::<Vec<_>>();
        snapshots.sort_by(|left, right| left.id.cmp(&right.id));
        snapshots
    }

    pub fn media_path(&self, id: &str) -> Option<PathBuf> {
        let jobs = self.jobs.lock().expect("job mutex poisoned");
        jobs.get(id).and_then(|job| job.video_path.clone())
    }

    fn update<F>(&self, id: &str, update: F)
    where
        F: FnOnce(&mut Job),
    {
        let mut jobs = self.jobs.lock().expect("job mutex poisoned");
        if let Some(job) = jobs.get_mut(id) {
            update(job);
        }
    }
}

#[derive(Clone, Debug)]
struct Job {
    id: String,
    info_hash: String,
    state: JobState,
    dropped_udp_trackers: usize,
    dropped_unsupported_sources: usize,
    video_path: Option<PathBuf>,
    error: Option<String>,
    log: Vec<String>,
}

impl Job {
    fn log(&mut self, message: impl Into<String>) {
        self.log.push(message.into());
        if self.log.len() > 40 {
            self.log.remove(0);
        }
    }

    fn snapshot(&self) -> JobSnapshot {
        JobSnapshot {
            id: self.id.clone(),
            info_hash: self.info_hash.clone(),
            state: self.state.as_str().to_string(),
            dropped_udp_trackers: self.dropped_udp_trackers,
            dropped_unsupported_sources: self.dropped_unsupported_sources,
            media_path: self
                .video_path
                .as_ref()
                .map(|_| format!("/media/{}", self.id)),
            error: self.error.clone(),
            log: self.log.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum JobState {
    Queued,
    Downloading,
    Ready,
    Failed,
}

impl JobState {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Downloading => "downloading",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct JobSnapshot {
    pub id: String,
    pub info_hash: String,
    pub state: String,
    pub dropped_udp_trackers: usize,
    pub dropped_unsupported_sources: usize,
    pub media_path: Option<String>,
    pub error: Option<String>,
    pub log: Vec<String>,
}

impl JobSnapshot {
    pub fn is_ready(&self) -> bool {
        self.state == "ready"
    }
}

fn run_worker_job(manager: JobManager, worker: Arc<dyn ShadowPeerWorker>, worker_job: WorkerJob) {
    let id = worker_job.id.clone();
    manager.update(&id, |job| {
        job.state = JobState::Downloading;
        job.log(format!(
            "starting {} through configured SOCKS egress",
            worker.name()
        ));
    });

    match worker.run(worker_job) {
        Ok(output) => {
            manager.update(&id, |job| match output.video_path {
                Some(path) => {
                    job.video_path = Some(path);
                    job.state = JobState::Ready;
                    job.log("download complete; media ready");
                }
                None => {
                    job.state = JobState::Failed;
                    job.error =
                        Some("download completed but no playable video file was found".to_string());
                    job.log("no video file found");
                }
            });
        }
        Err(error) => {
            manager.update(&id, |job| {
                job.state = JobState::Failed;
                job.error = Some(error);
                job.log("shadow peer worker failed");
            });
        }
    }
}

fn new_job_id() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let counter = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{now:x}-{counter:x}")
}
