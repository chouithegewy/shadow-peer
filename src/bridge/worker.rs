use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use super::torrent::{download_with_rqbit, find_video_file};

#[derive(Clone, Debug)]
pub(crate) struct WorkerJob {
    pub id: String,
    pub source: String,
    pub cache_dir: PathBuf,
}

#[derive(Clone, Debug)]
pub(crate) struct WorkerOutput {
    pub video_path: Option<PathBuf>,
}

pub(crate) trait ShadowPeerWorker: Send + Sync {
    fn name(&self) -> &'static str;
    fn run(&self, job: WorkerJob) -> Result<WorkerOutput, String>;
}

#[derive(Clone, Debug)]
pub(crate) struct RqbitWorker {
    socks_addr: SocketAddr,
    timeout: Duration,
}

impl RqbitWorker {
    pub fn new(socks_addr: SocketAddr, timeout: Duration) -> Self {
        Self {
            socks_addr,
            timeout,
        }
    }
}

impl ShadowPeerWorker for RqbitWorker {
    fn name(&self) -> &'static str {
        "rqbit-shadow-peer"
    }

    fn run(&self, job: WorkerJob) -> Result<WorkerOutput, String> {
        download_with_rqbit(&job.source, &job.cache_dir, self.socks_addr, self.timeout)
            .map_err(|error| format!("job {} failed: {error}", job.id))?;
        Ok(WorkerOutput {
            video_path: find_video_file(&job.cache_dir),
        })
    }
}
