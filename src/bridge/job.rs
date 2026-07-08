use std::collections::{HashMap, HashSet};
use std::env;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json;

use super::cache::{create_private_dir, write_private_file};
use super::config::BridgeConfig;
use super::egress::{EgressPolicy, EgressStatus, scrub_event};
use super::magnet::sanitize_magnet_for_tor;
use super::scheduler::{
    SchedulerError, SchedulerSnapshot, WorkerCommandKind, WorkerLease, WorkerScheduler,
};
use super::worker::{ShadowPeerWorker, WorkerJob, worker_from_config};
use crate::overlay::job::JobState;

static JOB_COUNTER: AtomicU64 = AtomicU64::new(0);
const MAX_PEER_ID_BYTES: usize = 128;
const MAX_HAVE_PIECES_PER_REPORT: usize = 4096;

fn insert_mock_job(jobs: &mut HashMap<String, Job>) {
    let mock_metadata = JobTorrentMetadata {
        name: "mock_video.mp4".to_string(),
        piece_length: 1024,
        piece_hashes: vec![
            "376f19001dc171e2eb9c56962ca32478caaa7e39".to_string(),
            "4d48270227c93709b861270721fa459eaaa1ec30".to_string(),
        ],
        files: vec![crate::bridge::worker::FileInfo {
            path: "mock_video.mp4".to_string(),
            length: 2048,
        }],
    };
    let now = now_secs();
    let mock_job = Job {
        id: "mock-job-999".to_string(),
        info_hash: "mock-info-hash-999".to_string(),
        sanitized_magnet: "magnet:?xt=urn:btih:mock...".to_string(),
        download_source: "magnet:?xt=urn:btih:mock...".to_string(),
        web_seed_base: None,
        state: JobState::Downloading,
        dropped_udp_trackers: 0,
        dropped_unsupported_sources: 0,
        tor_compatible_sources: 1,
        video_path: None,
        error: None,
        log: Vec::new(),
        cancel_flag: Arc::new(AtomicBool::new(false)),
        created_at: now,
        expires_at: now.saturating_add(86400),
        torrent_metadata: Some(mock_metadata),
        browser_peers: HashMap::new(),
        worker_ids: Vec::new(),
        next_browser_shadow_sequence: 0,
        sse_clients: Vec::new(),
    };
    jobs.insert("mock-job-999".to_string(), mock_job);
}

#[derive(Clone)]
pub(crate) struct JobManager {
    config: BridgeConfig,
    jobs: Arc<Mutex<HashMap<String, Job>>>,
    worker: Arc<dyn ShadowPeerWorker>,
    scheduler: WorkerScheduler,
    egress_policy: EgressPolicy,
}

impl JobManager {
    pub fn new(config: BridgeConfig) -> Self {
        let worker = worker_from_config(&config);
        Self::with_worker(config, worker)
    }

    fn with_worker(config: BridgeConfig, worker: Arc<dyn ShadowPeerWorker>) -> Self {
        let mut jobs = HashMap::new();

        if env::var_os("BRIDGE_SEED_MOCK_JOB").is_some() {
            insert_mock_job(&mut jobs);
        }

        Self {
            scheduler: WorkerScheduler::new(config.max_workers),
            egress_policy: EgressPolicy {
                profile: config.egress_profile.clone(),
                socks_addr: config.socks_addr,
                enforce_socks_reachable: config.enforce_egress_policy,
                cache_encryption_required: config.require_cache_encryption,
            },
            config,
            jobs: Arc::new(Mutex::new(jobs)),
            worker,
        }
    }

    pub fn start_job(&self, source: &str) -> Result<JobSnapshot, String> {
        let sanitized = sanitize_magnet_for_tor(source)?;
        let id = new_job_id();
        let dir = self.config.cache_dir.join(&id);
        create_private_dir(&dir).map_err(|error| {
            format!("failed to create job cache dir {}: {error}", dir.display())
        })?;
        write_private_file(&dir.join("source.magnet"), &sanitized.magnet)
            .map_err(|error| format!("failed to write sanitized magnet: {error}"))?;

        let now = now_secs();
        let mut job = Job {
            id: id.clone(),
            info_hash: sanitized.info_hash.clone(),
            sanitized_magnet: sanitized.magnet.clone(),
            download_source: sanitized.download_source.clone(),
            web_seed_base: sanitized.web_seed_base.clone(),
            state: JobState::Queued,
            dropped_udp_trackers: sanitized.dropped_udp_trackers,
            dropped_unsupported_sources: sanitized.dropped_unsupported_sources,
            tor_compatible_sources: sanitized.tor_compatible_sources,
            video_path: None,
            error: None,
            log: Vec::new(),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            created_at: now,
            expires_at: now.saturating_add(self.config.job_ttl.as_secs()),
            torrent_metadata: None,
            browser_peers: HashMap::new(),
            worker_ids: Vec::new(),
            next_browser_shadow_sequence: 0,
            sse_clients: Vec::new(),
        };
        job.log(format!(
            "queued {}; dropped {} udp tracker(s), {} unsupported source(s)",
            sanitized.info_hash,
            sanitized.dropped_udp_trackers,
            sanitized.dropped_unsupported_sources
        ));

        let cancel_flag = job.cancel_flag.clone();

        {
            let mut jobs = self.jobs.lock().expect("job mutex poisoned");
            jobs.insert(id.clone(), job);
        }

        let mut launched = 0usize;
        let mut last_capacity_error = None;
        for replica_index in 0..self.config.shadow_peers_per_job {
            let worker_dir = dir.join(format!("worker-{replica_index}"));
            create_private_dir(&worker_dir).map_err(|error| {
                format!(
                    "failed to create worker cache dir {}: {error}",
                    worker_dir.display()
                )
            })?;
            let worker_lease = match self.scheduler.reserve(
                &id,
                None,
                worker_dir.clone(),
                &self.egress_policy.profile,
                self.worker.backend(),
            ) {
                Ok(lease) => lease,
                Err(error) => {
                    last_capacity_error = Some(error);
                    break;
                }
            };
            let worker_id = worker_lease.worker_id().to_string();
            self.update(&id, |job| {
                job.worker_ids.push(worker_id.clone());
            });
            if !self.config.disable_exit_ip_probe {
                spawn_exit_ip_probe(
                    worker_lease.clone(),
                    self.config.socks_addr,
                    self.config.exit_ip_refresh,
                    cancel_flag.clone(),
                );
            }
            let manager = self.clone();
            let worker = Arc::clone(&self.worker);
            let worker_job = WorkerJob {
                id: id.clone(),
                worker_id,
                replica_index,
                info_hash: sanitized.info_hash.clone(),
                source: sanitized.download_source.clone(),
                web_seed_base: sanitized.web_seed_base.clone(),
                cache_dir: worker_dir,
                cancel_flag: cancel_flag.clone(),
            };
            launched += 1;
            thread::spawn(move || run_worker_job(manager, worker, worker_lease, worker_job));
        }

        if launched == 0 {
            self.update(&id, |job| {
                if let Ok(_) = job.state.transition(JobState::Failed) {
                    let message = match last_capacity_error {
                        Some(SchedulerError::AtCapacity { active, max }) => {
                            format!("worker scheduler at capacity: {active}/{max} active")
                        }
                        Some(SchedulerError::UnknownWorker(worker_id)) => {
                            format!("worker scheduler could not find {worker_id}")
                        }
                        None => "worker scheduler did not launch any workers".to_string(),
                    };
                    job.error = Some(message.clone());
                    job.log(message);
                }
            });
            return self
                .snapshot(&id)
                .ok_or_else(|| "job was not recorded".to_string());
        }

        if launched < self.config.shadow_peers_per_job {
            self.update(&id, |job| {
                job.log(format!(
                    "launched {launched}/{} requested shadow peer worker(s)",
                    self.config.shadow_peers_per_job
                ));
            });
        }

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

    pub fn cancel_job(&self, id: &str) -> Result<JobSnapshot, JobManagerError> {
        self.update(id, |job| {
            if let Err(_) = job.state.transition(JobState::Canceled) {
                return Err(JobManagerError::Conflict(format!(
                    "cannot cancel job in {} state",
                    job.state.as_str()
                )));
            }

            job.cancel_flag.store(true, Ordering::Relaxed);
            job.error = None;
            job.log("job canceled");
            Ok(job.snapshot())
        })
        .ok_or(JobManagerError::NotFound)?
    }

    pub fn metadata(&self, id: &str) -> Option<JobMetadata> {
        let jobs = self.jobs.lock().expect("job mutex poisoned");
        jobs.get(id).map(Job::metadata)
    }

    pub fn piece_availability(&self, id: &str) -> Option<PieceAvailability> {
        let jobs = self.jobs.lock().expect("job mutex poisoned");
        jobs.get(id).map(Job::piece_availability)
    }

    pub fn worker_status(&self) -> SchedulerSnapshot {
        self.scheduler.snapshot()
    }

    pub fn worker_health_check(
        &self,
        worker_id: &str,
    ) -> Result<SchedulerSnapshot, JobManagerError> {
        self.scheduler
            .record_command(worker_id, WorkerCommandKind::HealthCheck, None)
            .map_err(JobManagerError::from_scheduler_error)?;
        Ok(self.scheduler.snapshot())
    }

    pub fn worker_cleanup(&self, worker_id: &str) -> Result<SchedulerSnapshot, JobManagerError> {
        self.scheduler
            .record_command(worker_id, WorkerCommandKind::Cleanup, None)
            .map_err(JobManagerError::from_scheduler_error)?;
        Ok(self.scheduler.snapshot())
    }

    pub fn worker_set_priority(
        &self,
        worker_id: &str,
        priority: i32,
    ) -> Result<SchedulerSnapshot, JobManagerError> {
        self.scheduler
            .record_command(
                worker_id,
                WorkerCommandKind::SetPriority,
                Some(priority.to_string()),
            )
            .map_err(JobManagerError::from_scheduler_error)?;
        Ok(self.scheduler.snapshot())
    }

    pub fn egress_status(&self) -> EgressStatus {
        self.egress_policy.status()
    }

    pub fn register_browser_peer(
        &self,
        id: &str,
        peer_id: &str,
    ) -> Result<BrowserPeerRegistration, JobManagerError> {
        let peer_id = validate_peer_id(peer_id)?;
        let now = now_secs();
        let mut launch: Option<(WorkerLease, WorkerJob)> = None;

        let registration = {
            let mut jobs = self.jobs.lock().expect("job mutex poisoned");
            let job = jobs.get_mut(id).ok_or(JobManagerError::NotFound)?;
            if job.state.is_terminal() {
                return Err(JobManagerError::Conflict(format!(
                    "cannot register browser peer for job in {} state",
                    job.state.as_str()
                )));
            }

            if job.browser_peers.contains_key(&peer_id) {
                if let Some(peer) = job.browser_peers.get_mut(&peer_id) {
                    peer.last_seen_at = now;
                }
                job.browser_peer_registration(
                    &peer_id,
                    self.config.advanced_browser_peer_mode,
                    false,
                    self.config.max_browser_shadow_peers_per_job,
                )
            } else if !self.config.advanced_browser_peer_mode {
                job.browser_peers.insert(
                    peer_id.clone(),
                    BrowserPeerRecord {
                        pieces: HashSet::new(),
                        last_seen_at: now,
                        shadow_worker_id: None,
                    },
                );
                job.log(format!("registered browser peer {peer_id}"));
                job.browser_peer_registration(
                    &peer_id,
                    self.config.advanced_browser_peer_mode,
                    true,
                    self.config.max_browser_shadow_peers_per_job,
                )
            } else {
                let browser_shadow_peer_count = job.browser_shadow_peer_count();
                if browser_shadow_peer_count >= self.config.max_browser_shadow_peers_per_job {
                    return Err(JobManagerError::Conflict(format!(
                        "browser shadow peer capacity exhausted for job: {}/{} allocated",
                        browser_shadow_peer_count, self.config.max_browser_shadow_peers_per_job
                    )));
                }

                let sequence = job.next_browser_shadow_sequence;
                let worker_dir = self
                    .config
                    .cache_dir
                    .join(&job.id)
                    .join(format!("browser-peer-{sequence}"));
                create_private_dir(&worker_dir).map_err(|error| {
                    JobManagerError::Conflict(format!(
                        "failed to create browser worker cache dir {}: {error}",
                        worker_dir.display()
                    ))
                })?;
                let worker_lease = self
                    .scheduler
                    .reserve(
                        &job.id,
                        Some(peer_id.clone()),
                        worker_dir.clone(),
                        &self.egress_policy.profile,
                        self.worker.backend(),
                    )
                    .map_err(JobManagerError::from_scheduler_error)?;
                let worker_id = worker_lease.worker_id().to_string();
                let worker_job = WorkerJob {
                    id: job.id.clone(),
                    worker_id: worker_id.clone(),
                    replica_index: self.config.shadow_peers_per_job + sequence,
                    info_hash: job.info_hash.clone(),
                    source: job.download_source.clone(),
                    web_seed_base: job.web_seed_base.clone(),
                    cache_dir: worker_dir,
                    cancel_flag: job.cancel_flag.clone(),
                };

                job.next_browser_shadow_sequence += 1;
                job.browser_peers.insert(
                    peer_id.clone(),
                    BrowserPeerRecord {
                        pieces: HashSet::new(),
                        last_seen_at: now,
                        shadow_worker_id: Some(worker_id.clone()),
                    },
                );
                job.worker_ids.push(worker_id.clone());
                job.log(format!(
                    "registered browser peer {peer_id}; launched browser shadow worker {worker_id}"
                ));
                launch = Some((worker_lease, worker_job));

                job.browser_peer_registration(
                    &peer_id,
                    self.config.advanced_browser_peer_mode,
                    true,
                    self.config.max_browser_shadow_peers_per_job,
                )
            }
        };

        if let Some((worker_lease, worker_job)) = launch {
            let manager = self.clone();
            let worker = Arc::clone(&self.worker);
            thread::spawn(move || run_worker_job(manager, worker, worker_lease, worker_job));
        }

        Ok(registration)
    }

    pub fn record_browser_have(
        &self,
        id: &str,
        peer_id: &str,
        pieces: &[u32],
    ) -> Result<PieceAvailability, JobManagerError> {
        let peer_id = validate_peer_id(peer_id)?;
        if pieces.is_empty() {
            return Err(JobManagerError::InvalidInput(
                "pieces must not be empty".to_string(),
            ));
        }
        if pieces.len() > MAX_HAVE_PIECES_PER_REPORT {
            return Err(JobManagerError::InvalidInput(format!(
                "pieces must contain at most {MAX_HAVE_PIECES_PER_REPORT} entries"
            )));
        }

        let now = now_secs();
        self.update(id, |job| {
            if self.config.advanced_browser_peer_mode && !job.browser_peers.contains_key(&peer_id) {
                return Err(JobManagerError::Conflict(
                    "browser peer must be registered before reporting pieces".to_string(),
                ));
            }

            let res = job.record_browser_have(&peer_id, pieces, now);
            if res.is_ok() {
                if let Some(peer_data) = job.browser_peers.get(&peer_id) {
                    let mut pieces_vec: Vec<u32> = peer_data.pieces.iter().cloned().collect();
                    pieces_vec.sort_unstable();
                    let event = SwarmEvent::PeerUpdate {
                        peer_id: peer_id.clone(),
                        pieces: pieces_vec,
                    };
                    Self::broadcast_event_internal(job, event);
                }
            }
            res
        })
        .ok_or(JobManagerError::NotFound)?
    }

    pub fn browser_peer_registered(
        &self,
        id: &str,
        peer_id: &str,
    ) -> Result<bool, JobManagerError> {
        let peer_id = validate_peer_id(peer_id)?;
        let jobs = self.jobs.lock().expect("job mutex poisoned");
        let job = jobs.get(id).ok_or(JobManagerError::NotFound)?;
        Ok(job.browser_peers.contains_key(&peer_id))
    }

    pub fn reap_expired(&self) -> usize {
        let now = now_secs();
        let mut jobs = self.jobs.lock().expect("job mutex poisoned");
        let mut reaped = 0;

        for job in jobs.values_mut() {
            if !job.state.is_terminal() && now >= job.expires_at {
                if job.state.transition(JobState::Expired).is_ok() {
                    job.cancel_flag.store(true, Ordering::Relaxed);
                    job.log("expired by TTL reaper");
                    let cache_dir = self.config.cache_dir.join(&job.id);
                    if let Err(e) = std::fs::remove_dir_all(&cache_dir) {
                        job.log(format!("failed to remove cache dir: {e}"));
                    }
                    reaped += 1;
                }
            }
        }
        reaped
    }

    pub fn add_sse_client(
        &self,
        id: &str,
        peer_id: &str,
        tx: tokio::sync::mpsc::Sender<SwarmEvent>,
    ) -> Option<Vec<SwarmEvent>> {
        self.update(id, |job| {
            let mut init_events = Vec::new();
            for (p_id, peer_data) in &job.browser_peers {
                if p_id != peer_id {
                    let mut pieces: Vec<u32> = peer_data.pieces.iter().cloned().collect();
                    pieces.sort_unstable();
                    init_events.push(SwarmEvent::PeerUpdate {
                        peer_id: p_id.clone(),
                        pieces,
                    });
                }
            }
            job.sse_clients.retain(|c| c.peer_id != peer_id);
            job.sse_clients.push(SseClient {
                peer_id: peer_id.to_string(),
                tx,
            });
            init_events
        })
    }

    pub fn remove_sse_client(&self, id: &str, peer_id: &str) {
        self.update(id, |job| {
            job.sse_clients.retain(|c| c.peer_id != peer_id);
            if let Some(peer) = job.browser_peers.get(peer_id) {
                if peer.shadow_worker_id.is_some() {
                    if let Some(peer) = job.browser_peers.get_mut(peer_id) {
                        peer.pieces.clear();
                        peer.last_seen_at = now_secs();
                    }
                } else {
                    job.browser_peers.remove(peer_id);
                }
            }
            job.log(format!("browser peer {peer_id} disconnected"));
            Self::broadcast_event_internal(
                job,
                SwarmEvent::PeerLeft {
                    peer_id: peer_id.to_string(),
                },
            );
        });
    }

    pub fn broadcast_event(&self, id: &str, event: SwarmEvent) {
        self.update(id, |job| {
            Self::broadcast_event_internal(job, event);
        });
    }

    fn broadcast_event_internal(job: &mut Job, event: SwarmEvent) {
        job.sse_clients
            .retain(|client| match client.tx.try_send(event.clone()) {
                Ok(_) => true,
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                    eprintln!("SSE client channel full: {}", client.peer_id);
                    true
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => false,
            });
    }

    fn update<F, R>(&self, id: &str, update: F) -> Option<R>
    where
        F: FnOnce(&mut Job) -> R,
    {
        let mut jobs = self.jobs.lock().expect("job mutex poisoned");
        let job = jobs.get_mut(id)?;
        let old_state = job.state;
        let res = update(job);
        let new_state = job.state;
        if old_state != new_state {
            Self::broadcast_event_internal(
                job,
                SwarmEvent::StateChanged {
                    state: new_state.as_str().to_string(),
                },
            );
        }
        Some(res)
    }
}

#[derive(Clone, Debug)]
struct Job {
    id: String,
    info_hash: String,
    sanitized_magnet: String,
    download_source: String,
    web_seed_base: Option<String>,
    state: JobState,
    dropped_udp_trackers: usize,
    dropped_unsupported_sources: usize,
    tor_compatible_sources: usize,
    video_path: Option<PathBuf>,
    error: Option<String>,
    log: Vec<String>,
    cancel_flag: Arc<AtomicBool>,
    created_at: u64,
    expires_at: u64,
    torrent_metadata: Option<JobTorrentMetadata>,
    browser_peers: HashMap<String, BrowserPeerRecord>,
    worker_ids: Vec<String>,
    next_browser_shadow_sequence: usize,
    sse_clients: Vec<SseClient>,
}

impl Job {
    fn log(&mut self, message: impl Into<String>) {
        self.log.push(scrub_event(message.into()));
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
                .map(|_| format!("/media/{}/stream", self.id)),
            error: self.error.clone(),
            log: self.log.clone(),
            created_at: self.created_at,
            expires_at: self.expires_at,
            worker_ids: self.worker_ids.clone(),
        }
    }

    fn metadata(&self) -> JobMetadata {
        JobMetadata {
            id: self.id.clone(),
            info_hash: self.info_hash.clone(),
            state: self.state.as_str().to_string(),
            sanitized_magnet: self.sanitized_magnet.clone(),
            dropped_udp_trackers: self.dropped_udp_trackers,
            dropped_unsupported_sources: self.dropped_unsupported_sources,
            tor_compatible_sources: self.tor_compatible_sources,
            torrent_metadata_available: self.torrent_metadata.is_some(),
            torrent_metadata: self.torrent_metadata.clone(),
        }
    }

    fn piece_availability(&self) -> PieceAvailability {
        let piece_count = self
            .torrent_metadata
            .as_ref()
            .map_or(0, |metadata| metadata.piece_hashes.len());
        let worker_verified = self.video_path.is_some()
            && self.state == JobState::Ready
            && !crate::bridge::torrent::has_active_session(&self.id);
        let mut pieces = Vec::with_capacity(piece_count);
        for index in 0..piece_count {
            let piece_index = index as u32;
            let browser_peer_count = self
                .browser_peers
                .values()
                .filter(|peer| peer.pieces.contains(&piece_index))
                .count();
            pieces.push(PieceAvailabilityEntry {
                piece_index,
                verified_by_worker: worker_verified,
                browser_peer_count,
            });
        }

        PieceAvailability {
            job_id: self.id.clone(),
            state: self.state.as_str().to_string(),
            piece_map_available: self.torrent_metadata.is_some(),
            verified_media_available: worker_verified,
            media_path: self
                .video_path
                .as_ref()
                .map(|_| format!("/media/{}/stream", self.id)),
            browser_peer_count: self.browser_peers.len(),
            pieces,
        }
    }

    fn browser_shadow_peer_count(&self) -> usize {
        self.browser_peers
            .values()
            .filter(|peer| peer.shadow_worker_id.is_some())
            .count()
    }

    fn browser_peer_registration(
        &self,
        peer_id: &str,
        advanced_mode: bool,
        created: bool,
        max_browser_shadow_peers_per_job: usize,
    ) -> BrowserPeerRegistration {
        let shadow_worker_id = self
            .browser_peers
            .get(peer_id)
            .and_then(|peer| peer.shadow_worker_id.clone());
        let allocation_state = if shadow_worker_id.is_some() {
            "allocated"
        } else {
            "not_allocated"
        };

        BrowserPeerRegistration {
            job_id: self.id.clone(),
            peer_id: peer_id.to_string(),
            advanced_mode,
            allocation_state: allocation_state.to_string(),
            shadow_worker_id,
            browser_shadow_peer_count: self.browser_shadow_peer_count(),
            max_browser_shadow_peers_per_job,
            created,
        }
    }

    fn record_browser_have(
        &mut self,
        peer_id: &str,
        pieces: &[u32],
        now: u64,
    ) -> Result<PieceAvailability, JobManagerError> {
        if self.state.is_terminal() {
            return Err(JobManagerError::Conflict(format!(
                "cannot report pieces for job in {} state",
                self.state.as_str()
            )));
        }

        let Some(metadata) = &self.torrent_metadata else {
            return Err(JobManagerError::Conflict(
                "torrent metadata is not available yet".to_string(),
            ));
        };
        let piece_count = metadata.piece_hashes.len();
        for piece in pieces {
            if (*piece as usize) >= piece_count {
                return Err(JobManagerError::InvalidInput(format!(
                    "piece {piece} is out of range for {piece_count} piece(s)"
                )));
            }
        }

        let peer = self
            .browser_peers
            .entry(peer_id.to_string())
            .or_insert_with(BrowserPeerRecord::default);
        peer.last_seen_at = now;
        for piece in pieces {
            peer.pieces.insert(*piece);
        }
        self.log(format!(
            "browser peer reported {} verified piece(s)",
            pieces.len()
        ));
        Ok(self.piece_availability())
    }
}

#[derive(Clone, Debug, Default)]
struct BrowserPeerRecord {
    pieces: HashSet<u32>,
    last_seen_at: u64,
    shadow_worker_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BrowserPeerRegistration {
    pub job_id: String,
    pub peer_id: String,
    pub advanced_mode: bool,
    pub allocation_state: String,
    pub shadow_worker_id: Option<String>,
    pub browser_shadow_peer_count: usize,
    pub max_browser_shadow_peers_per_job: usize,
    #[serde(skip)]
    pub created: bool,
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
    pub created_at: u64,
    pub expires_at: u64,
    pub worker_ids: Vec<String>,
}

impl JobSnapshot {
    pub fn is_ready(&self) -> bool {
        self.state == "ready"
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct JobTorrentMetadata {
    pub name: String,
    pub piece_length: u32,
    pub piece_hashes: Vec<String>,
    pub files: Vec<crate::bridge::worker::FileInfo>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct JobMetadata {
    pub id: String,
    pub info_hash: String,
    pub state: String,
    pub sanitized_magnet: String,
    pub dropped_udp_trackers: usize,
    pub dropped_unsupported_sources: usize,
    pub tor_compatible_sources: usize,
    pub torrent_metadata_available: bool,
    #[serde(flatten)]
    pub torrent_metadata: Option<JobTorrentMetadata>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PieceAvailability {
    pub job_id: String,
    pub state: String,
    pub piece_map_available: bool,
    pub verified_media_available: bool,
    pub media_path: Option<String>,
    pub browser_peer_count: usize,
    pub pieces: Vec<PieceAvailabilityEntry>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PieceAvailabilityEntry {
    pub piece_index: u32,
    pub verified_by_worker: bool,
    pub browser_peer_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum JobManagerError {
    NotFound,
    InvalidInput(String),
    Conflict(String),
}

impl JobManagerError {
    fn from_scheduler_error(error: SchedulerError) -> Self {
        match error {
            SchedulerError::AtCapacity { active, max } => Self::Conflict(format!(
                "worker scheduler at capacity: {active}/{max} active"
            )),
            SchedulerError::UnknownWorker(_worker_id) => Self::NotFound,
        }
    }
}

fn validate_peer_id(peer_id: &str) -> Result<String, JobManagerError> {
    let peer_id = peer_id.trim();
    if peer_id.is_empty() {
        return Err(JobManagerError::InvalidInput(
            "peerId must not be empty".to_string(),
        ));
    }
    if peer_id.len() > MAX_PEER_ID_BYTES {
        return Err(JobManagerError::InvalidInput(format!(
            "peerId must be at most {MAX_PEER_ID_BYTES} bytes"
        )));
    }
    Ok(peer_id.to_string())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn spawn_exit_ip_probe(
    lease: crate::bridge::scheduler::WorkerLease,
    socks_addr: std::net::SocketAddr,
    refresh: std::time::Duration,
    cancel_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(_) => return,
        };
        runtime.block_on(async move {
            loop {
                if cancel_flag.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                match crate::bridge::exit_ip::probe_exit_ip(socks_addr).await {
                    Ok(info) => lease.set_exit_ip(info),
                    Err(error) => println!("exit-ip probe failed: {error}"),
                }
                tokio::time::sleep(refresh).await;
            }
        });
    });
}

fn run_worker_job(
    manager: JobManager,
    worker: Arc<dyn ShadowPeerWorker>,
    worker_lease: super::scheduler::WorkerLease,
    worker_job: WorkerJob,
) {
    let id = worker_job.id.clone();
    let worker_id = worker_job.worker_id.clone();
    let replica_index = worker_job.replica_index;
    let should_run = manager
        .update(&id, |job| {
            if job.state.is_terminal() {
                job.log(format!(
                    "skipping {} start because job is {}",
                    worker.name(),
                    job.state.as_str()
                ));
                return false;
            }

            if job.state == JobState::Queued {
                if let Err(_) = job.state.transition(JobState::AcquiringMetadata) {
                    job.log(format!(
                        "skipping {} start because job state transition to acquiring_metadata failed",
                        worker.name()
                    ));
                    return false;
                }
                if let Err(_) = job.state.transition(JobState::Downloading) {
                    job.log(format!(
                        "skipping {} start because job state transition to downloading failed",
                        worker.name()
                    ));
                    return false;
                }
            }
            job.log(format!(
                "starting {} replica {} as {} through {} egress",
                worker.name(),
                replica_index,
                worker_lease.worker_id(),
                manager.egress_policy.profile
            ));
            true
        })
        .unwrap_or(false);

    if !should_run {
        worker_lease.mark_stopped();
        return;
    }

    if let Err(error) = manager.egress_policy.check_before_worker_start() {
        worker_lease.mark_failed(error.clone());
        manager.update(&id, |job| {
            if let Ok(_) = job.state.transition(JobState::Failed) {
                job.error = Some(error);
                job.log("worker failed closed before start");
            }
        });
        return;
    }

    worker_lease.mark_running();
    worker_lease.heartbeat();
    worker_lease.progress("worker accepted job");

    match worker.run(worker_job) {
        Ok(output) => {
            manager.update(&id, |job| {
                if job.state.is_terminal() {
                    job.log(format!(
                        "ignored {} result after job became {}",
                        worker.name(),
                        job.state.as_str()
                    ));
                    return;
                }

                if output.metadata.is_some() {
                    if job.torrent_metadata.is_none() {
                        job.torrent_metadata = output.metadata;
                    }
                    worker_lease.metadata_acquired();
                }

                match output.video_path {
                    Some(path) => {
                        worker_lease.file_ready(path.display().to_string());
                        worker_lease.piece_verified("media file selected");
                        if job.video_path.is_none() {
                            job.video_path = Some(path);
                        }
                        if job.state == JobState::Ready {
                            job.log(format!("additional worker {worker_id} ready"));
                        } else if let Ok(_) = job.state.transition(JobState::Ready) {
                            job.log(format!("download complete; media ready from {worker_id}"));
                        }
                        worker_lease.mark_ready();
                    }
                    None => {
                        if job.state == JobState::Ready {
                            job.log(format!("additional worker {worker_id} found no video file"));
                        } else if let Ok(_) = job.state.transition(JobState::Failed) {
                            job.error = Some(
                                "download completed but no playable video file was found"
                                    .to_string(),
                            );
                            job.log("no video file found");
                        }
                        worker_lease.mark_failed("no playable video file was found");
                    }
                }
            });
        }
        Err(error) => {
            worker_lease.mark_failed(error.clone());
            manager.update(&id, |job| {
                if job.state.is_terminal() {
                    job.log(format!(
                        "ignored {} failure after job became {}",
                        worker.name(),
                        job.state.as_str()
                    ));
                    return;
                }

                if job.state == JobState::Ready {
                    job.log(format!("worker {worker_id} failed after job was ready"));
                } else if let Ok(_) = job.state.transition(JobState::Failed) {
                    job.error = Some(error);
                    job.log("shadow peer worker failed");
                }
            });
        }
    }
}

#[derive(Clone, Serialize, Debug)]
#[serde(tag = "type", content = "data")]
#[serde(rename_all = "camelCase")]
pub(crate) enum SwarmEvent {
    StateChanged {
        state: String,
    },
    PeerUpdate {
        #[serde(rename = "peerId")]
        peer_id: String,
        pieces: Vec<u32>,
    },
    PeerLeft {
        #[serde(rename = "peerId")]
        peer_id: String,
    },
    Signal {
        sender: String,
        target: String,
        signal: serde_json::Value,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct SseClient {
    pub(crate) peer_id: String,
    pub(crate) tx: tokio::sync::mpsc::Sender<SwarmEvent>,
}

fn new_job_id() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let counter = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{now:x}-{counter:x}")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::time::Duration;

    use crate::bridge::worker::{FileInfo, WorkerOutput};

    use super::*;

    const TEST_MAGNET: &str = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&tr=udp%3A%2F%2Ftracker.example%3A1337&tr=https%3A%2F%2Ftracker.example%2Fannounce";

    #[derive(Debug)]
    struct BlockingWorker {
        started: Mutex<mpsc::Sender<()>>,
        release: Mutex<mpsc::Receiver<()>>,
    }

    impl ShadowPeerWorker for BlockingWorker {
        fn name(&self) -> &'static str {
            "blocking-test-worker"
        }

        fn backend(&self) -> &'static str {
            "test-blocking"
        }

        fn run(&self, job: WorkerJob) -> Result<WorkerOutput, String> {
            self.started.lock().unwrap().send(()).unwrap();

            // Loop over release so we can check cancel_flag
            loop {
                if job.cancel_flag.load(Ordering::Relaxed) {
                    return Err("canceled".to_string());
                }
                match self
                    .release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_millis(50))
                {
                    Ok(_) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }

            Ok(WorkerOutput {
                video_path: Some(job.cache_dir.join("movie.mp4")),
                metadata: None,
            })
        }
    }

    #[derive(Clone, Debug)]
    struct ImmediateWorker;

    impl ShadowPeerWorker for ImmediateWorker {
        fn name(&self) -> &'static str {
            "immediate-test-worker"
        }

        fn backend(&self) -> &'static str {
            "test-immediate"
        }

        fn run(&self, job: WorkerJob) -> Result<WorkerOutput, String> {
            Ok(WorkerOutput {
                video_path: Some(job.cache_dir.join("movie.mp4")),
                metadata: None,
            })
        }
    }

    #[derive(Clone, Debug)]
    struct MetadataWorker;

    impl ShadowPeerWorker for MetadataWorker {
        fn name(&self) -> &'static str {
            "metadata-test-worker"
        }

        fn backend(&self) -> &'static str {
            "test-metadata"
        }

        fn run(&self, job: WorkerJob) -> Result<WorkerOutput, String> {
            Ok(WorkerOutput {
                video_path: Some(job.cache_dir.join("movie.mp4")),
                metadata: Some(JobTorrentMetadata {
                    name: "movie".to_string(),
                    piece_length: 4,
                    piece_hashes: vec![
                        "0000000000000000000000000000000000000000".to_string(),
                        "1111111111111111111111111111111111111111".to_string(),
                        "2222222222222222222222222222222222222222".to_string(),
                    ],
                    files: vec![FileInfo {
                        path: "movie.mp4".to_string(),
                        length: 10,
                    }],
                }),
            })
        }
    }

    #[test]
    fn cancel_job_transitions_active_job_and_ignores_late_worker_success() {
        let (started_tx, started_rx) = mpsc::channel();
        let (_release_tx, release_rx) = mpsc::channel();
        let manager = JobManager::with_worker(
            test_config(),
            Arc::new(BlockingWorker {
                started: Mutex::new(started_tx),
                release: Mutex::new(release_rx),
            }),
        );

        let job = manager.start_job(TEST_MAGNET).unwrap();
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("worker should start");

        let canceled = manager.cancel_job(&job.id).unwrap();
        assert_eq!(canceled.state, "canceled");
        assert!(canceled.media_path.is_none());

        // Wait for worker to exit due to cancel_flag
        // release_tx is no longer needed since it checks the flag
        for _ in 0..20 {
            if manager
                .snapshot(&job.id)
                .unwrap()
                .log
                .iter()
                .any(|line| line.contains("ignored blocking-test-worker result"))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let snapshot = manager.snapshot(&job.id).unwrap();
        assert_eq!(snapshot.state, "canceled");
        assert!(snapshot.media_path.is_none());
    }

    #[test]
    fn metadata_exposes_the_sanitized_source_and_keeps_udp_tracker() {
        let manager = JobManager::with_worker(test_config(), Arc::new(ImmediateWorker));

        let job = manager.start_job(TEST_MAGNET).unwrap();
        let metadata = manager.metadata(&job.id).unwrap();

        assert_eq!(
            metadata.info_hash,
            "btih:0123456789abcdef0123456789abcdef01234567"
        );
        assert_eq!(metadata.dropped_udp_trackers, 0);
        assert_eq!(metadata.tor_compatible_sources, 2);
        assert!(
            metadata
                .sanitized_magnet
                .contains("https%3A%2F%2Ftracker.example")
        );
        assert!(metadata.sanitized_magnet.contains("udp%3A"));
        assert!(!metadata.torrent_metadata_available);
    }

    #[test]
    fn unknown_and_terminal_job_cancel_errors_are_distinct() {
        let manager = JobManager::with_worker(test_config(), Arc::new(ImmediateWorker));

        assert!(matches!(
            manager.cancel_job("missing"),
            Err(JobManagerError::NotFound)
        ));

        let job = manager.start_job(TEST_MAGNET).unwrap();
        for _ in 0..20 {
            if manager.snapshot(&job.id).unwrap().state == "ready" {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let error = manager.cancel_job(&job.id).unwrap_err();
        assert!(matches!(error, JobManagerError::Conflict(_)));
    }

    #[test]
    fn browser_have_reports_update_piece_availability() {
        let manager = JobManager::with_worker(test_config(), Arc::new(MetadataWorker));
        let job = manager.start_job(TEST_MAGNET).unwrap();
        wait_for_ready(&manager, &job.id);

        let availability = manager
            .record_browser_have(&job.id, "peerA", &[0, 2, 2])
            .unwrap();

        assert!(availability.piece_map_available);
        assert!(availability.verified_media_available);
        assert_eq!(availability.browser_peer_count, 1);
        assert_eq!(availability.pieces.len(), 3);
        assert!(
            availability
                .pieces
                .iter()
                .all(|piece| piece.verified_by_worker)
        );
        assert_eq!(availability.pieces[0].browser_peer_count, 1);
        assert_eq!(availability.pieces[1].browser_peer_count, 0);
        assert_eq!(availability.pieces[2].browser_peer_count, 1);

        let availability = manager.record_browser_have(&job.id, "peerB", &[2]).unwrap();
        assert_eq!(availability.browser_peer_count, 2);
        assert_eq!(availability.pieces[2].browser_peer_count, 2);
    }

    #[test]
    fn browser_have_reports_require_metadata_and_valid_piece_indices() {
        let manager = JobManager::with_worker(test_config(), Arc::new(ImmediateWorker));
        let job = manager.start_job(TEST_MAGNET).unwrap();
        wait_for_ready(&manager, &job.id);

        assert!(matches!(
            manager.record_browser_have(&job.id, "peerA", &[0]),
            Err(JobManagerError::Conflict(_))
        ));

        let manager = JobManager::with_worker(test_config(), Arc::new(MetadataWorker));
        let job = manager.start_job(TEST_MAGNET).unwrap();
        wait_for_ready(&manager, &job.id);

        assert!(matches!(
            manager.record_browser_have(&job.id, "", &[0]),
            Err(JobManagerError::InvalidInput(_))
        ));
        assert!(matches!(
            manager.record_browser_have(&job.id, "peerA", &[]),
            Err(JobManagerError::InvalidInput(_))
        ));
        assert!(matches!(
            manager.record_browser_have(&job.id, "peerA", &[3]),
            Err(JobManagerError::InvalidInput(_))
        ));
    }

    #[test]
    fn normal_mode_registers_browser_peer_without_launching_worker() {
        let manager = JobManager::with_worker(test_config(), Arc::new(ImmediateWorker));

        let job = manager.start_job(TEST_MAGNET).unwrap();
        wait_for_worker_count(&manager, 1);

        let registration = manager.register_browser_peer(&job.id, "peer-a").unwrap();

        assert!(registration.created);
        assert!(!registration.advanced_mode);
        assert_eq!(registration.allocation_state, "not_allocated");
        assert_eq!(registration.shadow_worker_id, None);
        assert_eq!(registration.browser_shadow_peer_count, 0);
        assert_eq!(manager.worker_status().workers.len(), 1);
    }

    #[test]
    fn advanced_mode_registers_peer_and_launches_one_shadow_worker() {
        let manager = JobManager::with_worker(advanced_config(2, 1), Arc::new(ImmediateWorker));

        let job = manager.start_job(TEST_MAGNET).unwrap();
        wait_for_worker_count(&manager, 1);

        let registration = manager.register_browser_peer(&job.id, "peer-a").unwrap();
        wait_for_worker_count(&manager, 2);

        assert!(registration.created);
        assert!(registration.advanced_mode);
        assert_eq!(registration.allocation_state, "allocated");
        assert_eq!(registration.browser_shadow_peer_count, 1);
        let serialized = serde_json::to_value(&registration).unwrap();
        assert_eq!(
            serialized.get("jobId").and_then(|value| value.as_str()),
            Some(job.id.as_str())
        );
        assert_eq!(
            serialized.get("peerId").and_then(|value| value.as_str()),
            Some("peer-a")
        );
        assert_eq!(
            serialized
                .get("allocationState")
                .and_then(|value| value.as_str()),
            Some("allocated")
        );
        assert!(serialized.get("created").is_none());
        let shadow_worker_id = registration.shadow_worker_id.unwrap();

        let workers = manager.worker_status().workers;
        let baseline = workers
            .iter()
            .find(|worker| worker.peer_id.is_none())
            .expect("baseline worker should have null peerId");
        assert_eq!(baseline.job_id, job.id);
        let browser_shadow = workers
            .iter()
            .find(|worker| worker.worker_id == shadow_worker_id)
            .expect("browser shadow worker should be present");
        assert_eq!(browser_shadow.peer_id.as_deref(), Some("peer-a"));
    }

    #[test]
    fn advanced_mode_reregistering_peer_is_idempotent() {
        let manager = JobManager::with_worker(advanced_config(2, 1), Arc::new(ImmediateWorker));

        let job = manager.start_job(TEST_MAGNET).unwrap();
        wait_for_worker_count(&manager, 1);

        let first = manager.register_browser_peer(&job.id, "peer-a").unwrap();
        let second = manager.register_browser_peer(&job.id, "peer-a").unwrap();

        assert!(first.created);
        assert!(!second.created);
        assert_eq!(first.shadow_worker_id, second.shadow_worker_id);
        assert_eq!(second.browser_shadow_peer_count, 1);
        assert_eq!(manager.worker_status().workers.len(), 2);
    }

    #[test]
    fn advanced_mode_allocates_distinct_workers_until_browser_cap() {
        let manager = JobManager::with_worker(advanced_config(3, 2), Arc::new(ImmediateWorker));

        let job = manager.start_job(TEST_MAGNET).unwrap();
        wait_for_worker_count(&manager, 1);

        let first = manager.register_browser_peer(&job.id, "peer-a").unwrap();
        let second = manager.register_browser_peer(&job.id, "peer-b").unwrap();

        assert_ne!(first.shadow_worker_id, second.shadow_worker_id);
        assert_eq!(second.browser_shadow_peer_count, 2);
        wait_for_worker_count(&manager, 3);

        let peer_ids = manager
            .worker_status()
            .workers
            .into_iter()
            .filter_map(|worker| worker.peer_id)
            .collect::<HashSet<_>>();
        assert_eq!(peer_ids.len(), 2);
        assert!(peer_ids.contains("peer-a"));
        assert!(peer_ids.contains("peer-b"));
    }

    #[test]
    fn advanced_mode_browser_cap_exhaustion_does_not_create_worker() {
        let manager = JobManager::with_worker(advanced_config(2, 1), Arc::new(ImmediateWorker));

        let job = manager.start_job(TEST_MAGNET).unwrap();
        wait_for_worker_count(&manager, 1);
        manager.register_browser_peer(&job.id, "peer-a").unwrap();
        wait_for_worker_count(&manager, 2);

        let error = manager
            .register_browser_peer(&job.id, "peer-b")
            .unwrap_err();

        assert!(matches!(error, JobManagerError::Conflict(_)));
        assert_eq!(manager.worker_status().workers.len(), 2);
        assert!(matches!(
            manager.record_browser_have(&job.id, "peer-b", &[0]),
            Err(JobManagerError::Conflict(_))
        ));
    }

    #[test]
    fn advanced_mode_browser_have_requires_registered_peer() {
        let manager = JobManager::with_worker(advanced_config(2, 1), Arc::new(MetadataWorker));
        let job = manager.start_job(TEST_MAGNET).unwrap();
        wait_for_ready(&manager, &job.id);

        assert!(matches!(
            manager.record_browser_have(&job.id, "peer-a", &[0]),
            Err(JobManagerError::Conflict(_))
        ));

        manager.register_browser_peer(&job.id, "peer-a").unwrap();
        let availability = manager
            .record_browser_have(&job.id, "peer-a", &[0])
            .unwrap();
        assert_eq!(availability.browser_peer_count, 1);
        assert_eq!(availability.pieces[0].browser_peer_count, 1);
    }

    #[test]
    fn scheduler_marks_new_jobs_failed_when_at_capacity() {
        let (started_tx, started_rx) = mpsc::channel();
        let (_release_tx, release_rx) = mpsc::channel();
        let manager = JobManager::with_worker(
            test_config(),
            Arc::new(BlockingWorker {
                started: Mutex::new(started_tx),
                release: Mutex::new(release_rx),
            }),
        );

        let first = manager.start_job(TEST_MAGNET).unwrap();
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("first worker should start");

        let second = manager.start_job(TEST_MAGNET).unwrap();
        assert_eq!(second.state, "failed");
        assert!(
            second
                .error
                .as_deref()
                .is_some_and(|error| error.contains("worker scheduler at capacity"))
        );

        let workers = manager.worker_status();
        assert_eq!(workers.max_workers, 1);
        assert_eq!(workers.active_workers, 1);
        assert_eq!(workers.workers[0].job_id, first.id);

        manager.cancel_job(&first.id).unwrap();
    }

    #[test]
    fn egress_policy_failure_fails_job_before_worker_run() {
        let mut config = test_config();
        config.socks_addr = "127.0.0.1:9".parse().unwrap();
        config.enforce_egress_policy = true;
        let manager = JobManager::with_worker(config, Arc::new(ImmediateWorker));

        let job = manager.start_job(TEST_MAGNET).unwrap();
        wait_for_state(&manager, &job.id, "failed");

        let snapshot = manager.snapshot(&job.id).unwrap();
        assert_eq!(snapshot.state, "failed");
        assert!(
            snapshot
                .error
                .as_deref()
                .is_some_and(|error| error.contains("SOCKS listener"))
        );
    }

    #[test]
    fn practical_mode_launches_multiple_shadow_peers_for_one_job() {
        let mut config = test_config();
        config.max_workers = 2;
        config.shadow_peers_per_job = 2;
        let manager = JobManager::with_worker(config, Arc::new(ImmediateWorker));

        let job = manager.start_job(TEST_MAGNET).unwrap();
        wait_for_ready(&manager, &job.id);
        wait_for_worker_count(&manager, 2);

        let snapshot = manager.snapshot(&job.id).unwrap();
        assert_eq!(snapshot.worker_ids.len(), 2);
        assert_eq!(snapshot.state, "ready");

        wait_for_all_workers_ready(&manager);
        let workers = manager.worker_status();
        assert_eq!(workers.max_workers, 2);
        assert_eq!(workers.workers.len(), 2);
        assert!(workers.workers.iter().all(|worker| worker.job_id == job.id));
        assert!(
            workers
                .workers
                .iter()
                .all(|worker| worker.state == crate::bridge::scheduler::WorkerState::Ready)
        );
    }

    #[test]
    fn worker_control_commands_are_recorded() {
        let manager = JobManager::with_worker(test_config(), Arc::new(ImmediateWorker));

        let job = manager.start_job(TEST_MAGNET).unwrap();
        wait_for_worker_count(&manager, 1);
        let worker_id = manager.worker_status().workers[0].worker_id.clone();

        let workers = manager.worker_set_priority(&worker_id, 9).unwrap();
        assert_eq!(workers.workers[0].priority, 9);
        assert_eq!(workers.workers[0].commands.len(), 1);

        let workers = manager.worker_health_check(&worker_id).unwrap();
        assert_eq!(workers.workers[0].commands.len(), 2);

        let _ = manager.cancel_job(&job.id);
    }

    fn wait_for_ready(manager: &JobManager, id: &str) {
        wait_for_state(manager, id, "ready");
    }

    fn wait_for_state(manager: &JobManager, id: &str, expected: &str) {
        for _ in 0..20 {
            if manager.snapshot(id).unwrap().state == expected {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("job {id} did not become {expected}");
    }

    fn wait_for_worker_count(manager: &JobManager, expected: usize) {
        for _ in 0..20 {
            if manager.worker_status().workers.len() == expected {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("worker count did not become {expected}");
    }

    fn wait_for_all_workers_ready(manager: &JobManager) {
        for _ in 0..20 {
            let workers = manager.worker_status().workers;
            if !workers.is_empty()
                && workers
                    .iter()
                    .all(|worker| worker.state == crate::bridge::scheduler::WorkerState::Ready)
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("all workers did not become ready");
    }

    fn test_config() -> BridgeConfig {
        BridgeConfig {
            bind: "127.0.0.1:0".parse().unwrap(),
            cache_dir: PathBuf::from("target/test-cache/job-manager"),
            socks_addr: "127.0.0.1:9050".parse().unwrap(),
            arti_bin: "arti".to_string(),
            job_timeout: Duration::from_secs(1),
            allow_remote_bind: false,
            skip_arti_start: true,
            auth_token: None,
            job_ttl: Duration::from_secs(24 * 60 * 60),
            auth_token_ttl: Duration::from_secs(60 * 60),
            rate_limit_per_minute: 10,
            max_workers: 1,
            shadow_peers_per_job: 1,
            max_browser_shadow_peers_per_job: 0,
            worker_backend: "librqbit".to_string(),
            qbittorrent_url: None,
            qbittorrent_username: None,
            qbittorrent_password: None,
            egress_profile: "tor-socks".to_string(),
            enforce_egress_policy: false,
            turn_health_addr: None,
            require_turn: false,
            turn_secret: None,
            turn_uris: vec![],
            advanced_browser_peer_mode: false,
            require_cache_encryption: false,
            trust_forwarded_for: false,
            exit_ip_refresh: Duration::from_secs(300),
            disable_exit_ip_probe: false,
        }
    }

    fn advanced_config(
        max_workers: usize,
        max_browser_shadow_peers_per_job: usize,
    ) -> BridgeConfig {
        let mut config = test_config();
        config.max_workers = max_workers;
        config.shadow_peers_per_job = 1;
        config.max_browser_shadow_peers_per_job = max_browser_shadow_peers_per_job;
        config.advanced_browser_peer_mode = true;
        config
    }

    #[test]
    fn test_sse_signaling_endpoints() {
        let config = test_config();
        let manager = JobManager::new(config);

        // Start a job
        let snapshot = manager.start_job(TEST_MAGNET).unwrap();
        let id = snapshot.id;

        let (tx, mut rx) = tokio::sync::mpsc::channel(10);

        // Add SSE client
        let init_peers = manager.add_sse_client(&id, "peer-1", tx).unwrap();
        assert!(init_peers.is_empty(), "Initial peer list should be empty");

        // Now register another client with pieces
        // In order to report pieces, we need torrent metadata available. Let's set it.
        manager.update(&id, |job| {
            job.torrent_metadata = Some(JobTorrentMetadata {
                name: "test".to_string(),
                piece_hashes: vec!["a".to_string(), "b".to_string()],
                files: vec![],
                piece_length: 1024,
            });
        });

        // Peer-2 reports pieces, which should trigger a PeerUpdate event to Peer-1
        manager.record_browser_have(&id, "peer-2", &[0]).unwrap();

        let mut peer_update_event = None;
        for _ in 0..20 {
            if let Ok(event) = rx.try_recv() {
                match event {
                    SwarmEvent::PeerUpdate { peer_id, pieces } => {
                        peer_update_event = Some((peer_id, pieces));
                        break;
                    }
                    SwarmEvent::StateChanged { .. } => {
                        // Ignore state changed events from the background worker thread
                    }
                    other => panic!("unexpected event, got {:?}", other),
                }
            } else {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        let (peer_id, pieces) = peer_update_event.expect("Expected PeerUpdate event");
        assert_eq!(peer_id, "peer-2");
        assert_eq!(pieces, vec![0]);

        // Clean up peer-2 / SSE clients
        manager.remove_sse_client(&id, "peer-2");

        let mut peer_left_event = None;
        for _ in 0..20 {
            if let Ok(event) = rx.try_recv() {
                match event {
                    SwarmEvent::PeerLeft { peer_id } => {
                        peer_left_event = Some(peer_id);
                        break;
                    }
                    SwarmEvent::StateChanged { .. } => {
                        // Ignore state changed events
                    }
                    other => panic!("unexpected event, got {:?}", other),
                }
            } else {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        let peer_id = peer_left_event.expect("Expected PeerLeft event");
        assert_eq!(peer_id, "peer-2");
    }
}
