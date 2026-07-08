use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::bridge::exit_ip::ExitIpInfo;

#[derive(Clone, Debug)]
pub(crate) struct WorkerScheduler {
    inner: Arc<Mutex<SchedulerState>>,
}

#[derive(Clone, Debug)]
struct SchedulerState {
    max_workers: usize,
    next_worker_id: u64,
    next_event_id: u64,
    next_command_id: u64,
    workers: HashMap<String, WorkerRecord>,
}

#[derive(Clone, Debug)]
struct WorkerRecord {
    worker_id: String,
    job_id: String,
    peer_id: Option<String>,
    state: WorkerState,
    capacity: usize,
    cache_path: PathBuf,
    egress_profile: String,
    backend: String,
    priority: i32,
    created_at: u64,
    last_heartbeat_at: u64,
    events: Vec<WorkerEventRecord>,
    commands: Vec<WorkerCommandRecord>,
    exit_ip: Option<ExitIpInfo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkerState {
    Starting,
    Running,
    Ready,
    Failed,
    Stopped,
}

impl WorkerState {
    fn is_active(self) -> bool {
        matches!(self, WorkerState::Starting | WorkerState::Running)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct WorkerLease {
    scheduler: WorkerScheduler,
    worker_id: String,
}

impl WorkerScheduler {
    pub(crate) fn new(max_workers: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(SchedulerState {
                max_workers: max_workers.max(1),
                next_worker_id: 0,
                next_event_id: 0,
                next_command_id: 0,
                workers: HashMap::new(),
            })),
        }
    }

    pub(crate) fn reserve(
        &self,
        job_id: &str,
        peer_id: Option<String>,
        cache_path: PathBuf,
        egress_profile: &str,
        backend: &str,
    ) -> Result<WorkerLease, SchedulerError> {
        let mut state = self.inner.lock().expect("scheduler mutex poisoned");
        let active = state
            .workers
            .values()
            .filter(|worker| worker.state.is_active())
            .count();
        if active >= state.max_workers {
            return Err(SchedulerError::AtCapacity {
                active,
                max: state.max_workers,
            });
        }

        let worker_id = format!("worker-{:x}", state.next_worker_id);
        state.next_worker_id += 1;
        let now = now_secs();
        let mut worker = WorkerRecord {
            worker_id: worker_id.clone(),
            job_id: job_id.to_string(),
            peer_id,
            state: WorkerState::Starting,
            capacity: 1,
            cache_path,
            egress_profile: egress_profile.to_string(),
            backend: backend.to_string(),
            priority: 0,
            created_at: now,
            last_heartbeat_at: now,
            events: Vec::new(),
            commands: Vec::new(),
            exit_ip: None,
        };
        let event_id = state.next_event_id;
        state.next_event_id += 1;
        worker.record_event(event_id, WorkerEventKind::Started, now, None);
        state.workers.insert(worker_id.clone(), worker);

        Ok(WorkerLease {
            scheduler: self.clone(),
            worker_id,
        })
    }

    pub(crate) fn snapshot(&self) -> SchedulerSnapshot {
        let state = self.inner.lock().expect("scheduler mutex poisoned");
        let active_workers = state
            .workers
            .values()
            .filter(|worker| worker.state.is_active())
            .count();
        let mut workers = state
            .workers
            .values()
            .map(WorkerRecord::snapshot)
            .collect::<Vec<_>>();
        workers.sort_by(|left, right| left.worker_id.cmp(&right.worker_id));

        SchedulerSnapshot {
            max_workers: state.max_workers,
            active_workers,
            available_workers: state.max_workers.saturating_sub(active_workers),
            workers,
        }
    }

    pub(crate) fn record_command(
        &self,
        worker_id: &str,
        command: WorkerCommandKind,
        detail: Option<String>,
    ) -> Result<(), SchedulerError> {
        let mut state = self.inner.lock().expect("scheduler mutex poisoned");
        let command_id = state.next_command_id;
        state.next_command_id += 1;
        let worker = state
            .workers
            .get_mut(worker_id)
            .ok_or_else(|| SchedulerError::UnknownWorker(worker_id.to_string()))?;
        let now = now_secs();
        if let WorkerCommandKind::SetPriority = command {
            if let Some(detail) = detail.as_deref() {
                if let Ok(priority) = detail.parse::<i32>() {
                    worker.priority = priority;
                }
            }
        }
        worker.commands.push(WorkerCommandRecord {
            command_id,
            command,
            detail,
            issued_at: now,
        });
        worker.last_heartbeat_at = now;
        Ok(())
    }

    pub(crate) fn set_exit_ip(&self, worker_id: &str, info: ExitIpInfo) {
        let mut state = self.inner.lock().expect("scheduler mutex poisoned");
        if let Some(worker) = state.workers.get_mut(worker_id) {
            worker.exit_ip = Some(info);
        }
    }

    fn mark(
        &self,
        worker_id: &str,
        worker_state: WorkerState,
        event: WorkerEventKind,
        detail: Option<String>,
    ) {
        let mut state = self.inner.lock().expect("scheduler mutex poisoned");
        let event_id = state.next_event_id;
        state.next_event_id += 1;
        if let Some(worker) = state.workers.get_mut(worker_id) {
            let now = now_secs();
            worker.state = worker_state;
            worker.last_heartbeat_at = now;
            worker.record_event(event_id, event, now, detail);
        }
    }

    fn event(&self, worker_id: &str, event: WorkerEventKind, detail: Option<String>) {
        let mut state = self.inner.lock().expect("scheduler mutex poisoned");
        let event_id = state.next_event_id;
        state.next_event_id += 1;
        if let Some(worker) = state.workers.get_mut(worker_id) {
            let now = now_secs();
            worker.last_heartbeat_at = now;
            worker.record_event(event_id, event, now, detail);
        }
    }
}

impl WorkerLease {
    pub(crate) fn worker_id(&self) -> &str {
        &self.worker_id
    }

    pub(crate) fn mark_running(&self) {
        self.scheduler.mark(
            &self.worker_id,
            WorkerState::Running,
            WorkerEventKind::HealthCheck,
            None,
        );
    }

    pub(crate) fn mark_ready(&self) {
        self.scheduler.mark(
            &self.worker_id,
            WorkerState::Ready,
            WorkerEventKind::WorkerReady,
            None,
        );
    }

    pub(crate) fn mark_failed(&self, error: impl Into<String>) {
        self.scheduler.mark(
            &self.worker_id,
            WorkerState::Failed,
            WorkerEventKind::Failed,
            Some(error.into()),
        );
    }

    pub(crate) fn mark_stopped(&self) {
        self.scheduler.mark(
            &self.worker_id,
            WorkerState::Stopped,
            WorkerEventKind::Stopped,
            None,
        );
    }

    pub(crate) fn heartbeat(&self) {
        self.scheduler
            .event(&self.worker_id, WorkerEventKind::HealthCheck, None);
    }

    pub(crate) fn metadata_acquired(&self) {
        self.scheduler
            .event(&self.worker_id, WorkerEventKind::MetadataAcquired, None);
    }

    pub(crate) fn progress(&self, detail: impl Into<String>) {
        self.scheduler.event(
            &self.worker_id,
            WorkerEventKind::Progress,
            Some(detail.into()),
        );
    }

    pub(crate) fn piece_verified(&self, detail: impl Into<String>) {
        self.scheduler.event(
            &self.worker_id,
            WorkerEventKind::PieceVerified,
            Some(detail.into()),
        );
    }

    pub(crate) fn file_ready(&self, detail: impl Into<String>) {
        self.scheduler.event(
            &self.worker_id,
            WorkerEventKind::FileReady,
            Some(detail.into()),
        );
    }

    pub(crate) fn set_exit_ip(&self, info: crate::bridge::exit_ip::ExitIpInfo) {
        self.scheduler.set_exit_ip(&self.worker_id, info);
    }
}

impl WorkerRecord {
    fn record_event(
        &mut self,
        event_id: u64,
        event: WorkerEventKind,
        at: u64,
        detail: Option<String>,
    ) {
        self.events.push(WorkerEventRecord {
            event_id,
            event,
            detail,
            at,
        });
        if self.events.len() > 40 {
            self.events.remove(0);
        }
    }

    fn snapshot(&self) -> WorkerSnapshot {
        WorkerSnapshot {
            worker_id: self.worker_id.clone(),
            job_id: self.job_id.clone(),
            peer_id: self.peer_id.clone(),
            state: self.state,
            capacity: self.capacity,
            cache_path: self.cache_path.display().to_string(),
            egress_profile: self.egress_profile.clone(),
            backend: self.backend.clone(),
            priority: self.priority,
            created_at: self.created_at,
            last_heartbeat_at: self.last_heartbeat_at,
            events: self.events.clone(),
            commands: self.commands.clone(),
            exit_ip: self.exit_ip.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SchedulerError {
    AtCapacity { active: usize, max: usize },
    UnknownWorker(String),
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SchedulerSnapshot {
    pub max_workers: usize,
    pub active_workers: usize,
    pub available_workers: usize,
    pub workers: Vec<WorkerSnapshot>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkerSnapshot {
    pub worker_id: String,
    pub job_id: String,
    pub peer_id: Option<String>,
    pub state: WorkerState,
    pub capacity: usize,
    pub cache_path: String,
    pub egress_profile: String,
    pub backend: String,
    pub priority: i32,
    pub created_at: u64,
    pub last_heartbeat_at: u64,
    pub events: Vec<WorkerEventRecord>,
    pub commands: Vec<WorkerCommandRecord>,
    pub exit_ip: Option<ExitIpInfo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkerEventKind {
    Started,
    HealthCheck,
    Progress,
    MetadataAcquired,
    PieceVerified,
    FileReady,
    WorkerReady,
    Failed,
    Stopped,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkerEventRecord {
    pub event_id: u64,
    pub event: WorkerEventKind,
    pub detail: Option<String>,
    pub at: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkerCommandKind {
    HealthCheck,
    Cleanup,
    SetPriority,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkerCommandRecord {
    pub command_id: u64,
    pub command: WorkerCommandKind,
    pub detail: Option<String>,
    pub issued_at: u64,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduler_enforces_capacity() {
        let scheduler = WorkerScheduler::new(1);
        let first = scheduler
            .reserve(
                "job1",
                None,
                PathBuf::from("/tmp/job1"),
                "tor-socks",
                "librqbit",
            )
            .unwrap();
        let error = scheduler
            .reserve(
                "job2",
                None,
                PathBuf::from("/tmp/job2"),
                "tor-socks",
                "librqbit",
            )
            .unwrap_err();

        assert_eq!(error, SchedulerError::AtCapacity { active: 1, max: 1 });

        first.mark_ready();
        assert!(
            scheduler
                .reserve(
                    "job2",
                    None,
                    PathBuf::from("/tmp/job2"),
                    "tor-socks",
                    "librqbit",
                )
                .is_ok()
        );
    }

    #[test]
    fn snapshot_reports_worker_state() {
        let scheduler = WorkerScheduler::new(2);
        let lease = scheduler
            .reserve(
                "job1",
                None,
                PathBuf::from("/cache/job1"),
                "tor-socks",
                "librqbit",
            )
            .unwrap();
        lease.mark_running();

        let snapshot = scheduler.snapshot();
        assert_eq!(snapshot.max_workers, 2);
        assert_eq!(snapshot.active_workers, 1);
        assert_eq!(snapshot.available_workers, 1);
        assert_eq!(snapshot.workers[0].worker_id, lease.worker_id());
        assert_eq!(snapshot.workers[0].state, WorkerState::Running);
        assert_eq!(snapshot.workers[0].job_id, "job1");
        assert_eq!(snapshot.workers[0].peer_id, None);
        let serialized = serde_json::to_value(&snapshot.workers[0]).unwrap();
        assert!(serialized.get("peerId").unwrap().is_null());
        assert_eq!(snapshot.workers[0].backend, "librqbit");
        assert!(snapshot.workers[0].events.len() >= 2);
    }

    #[test]
    fn records_worker_commands() {
        let scheduler = WorkerScheduler::new(1);
        let lease = scheduler
            .reserve(
                "job1",
                Some("browser-peer-a".to_string()),
                PathBuf::from("/cache/job1"),
                "tor-socks",
                "librqbit",
            )
            .unwrap();

        scheduler
            .record_command(
                lease.worker_id(),
                WorkerCommandKind::SetPriority,
                Some("7".to_string()),
            )
            .unwrap();

        let snapshot = scheduler.snapshot();
        assert_eq!(
            snapshot.workers[0].peer_id.as_deref(),
            Some("browser-peer-a")
        );
        let serialized = serde_json::to_value(&snapshot.workers[0]).unwrap();
        assert_eq!(
            serialized.get("peerId").and_then(|value| value.as_str()),
            Some("browser-peer-a")
        );
        assert_eq!(snapshot.workers[0].priority, 7);
        assert_eq!(
            snapshot.workers[0].commands[0].command,
            WorkerCommandKind::SetPriority
        );
    }

    #[test]
    fn records_exit_ip_on_worker() {
        use crate::bridge::exit_ip::ExitIpInfo;
        let scheduler = WorkerScheduler::new(1);
        let lease = scheduler
            .reserve("job1", None, PathBuf::from("/cache/job1"), "tor-socks", "librqbit")
            .unwrap();

        lease.set_exit_ip(ExitIpInfo {
            exit_ip: "185.220.101.4".to_string(),
            is_tor: true,
            checked_at: 42,
        });

        let snapshot = scheduler.snapshot();
        let value = serde_json::to_value(&snapshot.workers[0]).unwrap();
        assert_eq!(value.get("exitIp").unwrap().get("exitIp").unwrap(), "185.220.101.4");
        assert_eq!(value.get("exitIp").unwrap().get("isTor").unwrap(), true);
    }
}
