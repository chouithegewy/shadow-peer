//! Shadow-peer torrent mechanics: download selected video files through the SOCKS
//! egress with DHT/UPnP disabled, and locate the resulting playable file.

use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use librqbit::{AddTorrent, AddTorrentOptions, Session, SessionOptions};
use tokio::runtime::Builder as TokioRuntimeBuilder;
use tokio::time;

const VIDEO_EXTENSIONS: &[&str] = &["mp4", "webm", "m4v", "mov", "mkv", "ogv"];
const VIDEO_ONLY_REGEX: &str = r"(?i)\.(mp4|webm|m4v|mov|mkv|ogv)$";

pub(crate) fn download_with_rqbit(
    source: &str,
    dir: &Path,
    socks_addr: SocketAddr,
    timeout: Duration,
) -> Result<(), String> {
    let runtime = TokioRuntimeBuilder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("failed to create tokio runtime: {error}"))?;
    let source = source.to_string();
    let output_dir = dir.to_path_buf();
    let proxy_url = format!("socks5h://{socks_addr}");

    runtime.block_on(async move {
        let session_options = SessionOptions {
            disable_dht: true,
            disable_dht_persistence: true,
            listen_port_range: None,
            enable_upnp_port_forwarding: false,
            socks_proxy_url: Some(proxy_url),
            ..Default::default()
        };

        let session = Session::new_with_opts(output_dir.clone(), session_options)
            .await
            .map_err(|error| format!("failed to create rqbit session: {error:#}"))?;

        let torrent_options = AddTorrentOptions {
            only_files_regex: Some(VIDEO_ONLY_REGEX.to_string()),
            overwrite: true,
            output_folder: Some(output_dir.display().to_string()),
            ..Default::default()
        };

        let response = session
            .add_torrent(AddTorrent::from_url(&source), Some(torrent_options))
            .await
            .map_err(|error| format!("failed to add torrent: {error:#}"))?;

        let torrent = response
            .into_handle()
            .ok_or_else(|| "rqbit did not return a managed torrent handle".to_string())?;

        let result = time::timeout(timeout, async {
            torrent
                .wait_until_initialized()
                .await
                .map_err(|error| format!("torrent did not initialize: {error:#}"))?;
            torrent
                .wait_until_completed()
                .await
                .map_err(|error| format!("torrent did not complete: {error:#}"))
        })
        .await
        .map_err(|_| {
            format!(
                "torrent did not complete within {} seconds",
                timeout.as_secs()
            )
        })?;

        session.stop().await;
        result
    })
}

pub(crate) fn find_video_file(dir: &Path) -> Option<PathBuf> {
    let mut stack = vec![dir.to_path_buf()];

    while let Some(path) = stack.pop() {
        let entries = fs::read_dir(path).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if is_video_path(&path) {
                return Some(path);
            }
        }
    }

    None
}

fn is_video_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| {
            let extension = extension.to_ascii_lowercase();
            VIDEO_EXTENSIONS.contains(&extension.as_str())
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_video_extensions_case_insensitively() {
        assert!(is_video_path(Path::new("/x/movie.MP4")));
        assert!(is_video_path(Path::new("/x/clip.mkv")));
        assert!(!is_video_path(Path::new("/x/readme.txt")));
        assert!(!is_video_path(Path::new("/x/noext")));
    }
}
