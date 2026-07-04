//! Tor/Arti SOCKS egress management.
//!
//! Shadow-peer traffic must leave only through the configured egress. For the MVP that
//! egress is a local Arti SOCKS listener; this module reuses an existing listener or
//! starts one, failing closed if neither is possible.

use std::env;
use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use super::config::BridgeConfig;

pub fn command_available(command: &str) -> bool {
    let path = Path::new(command);
    if path.components().count() > 1 {
        return is_executable_file(path);
    }

    let Some(paths) = env::var_os("PATH") else {
        return false;
    };

    env::split_paths(&paths).any(|dir| is_executable_file(&dir.join(command)))
}

pub fn ensure_arti_proxy(config: &BridgeConfig) -> Result<Option<Child>, String> {
    if can_connect(config.socks_addr) {
        return Ok(None);
    }

    if config.skip_arti_start {
        return Err(format!(
            "Tor SOCKS listener is not reachable at {} and BRIDGE_SKIP_ARTI_START=1 is set",
            config.socks_addr
        ));
    }

    if !command_available(&config.arti_bin) {
        return Err(format!(
            "Tor SOCKS listener is not reachable at {} and {} was not found on PATH",
            config.socks_addr, config.arti_bin
        ));
    }

    let arti_home = config.cache_dir.join("arti-home");
    fs::create_dir_all(&arti_home).map_err(|error| {
        format!(
            "failed to create Arti runtime directory {}: {error}",
            arti_home.display()
        )
    })?;

    let mut child = Command::new(&config.arti_bin)
        .arg("proxy")
        .arg("--disable-fs-permission-checks")
        .arg("-o")
        .arg(format!("proxy.socks_listen=\"{}\"", config.socks_addr))
        .env("HOME", &arti_home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|error| format!("failed to start {}: {error}", config.arti_bin))?;

    for _ in 0..60 {
        if can_connect(config.socks_addr) {
            return Ok(Some(child));
        }
        thread::sleep(Duration::from_millis(500));
    }

    let _ = child.kill();
    Err(format!(
        "{} started but did not open SOCKS listener {} within 30 seconds",
        config.arti_bin, config.socks_addr
    ))
}

fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

pub(crate) fn can_connect(addr: SocketAddr) -> bool {
    TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}
