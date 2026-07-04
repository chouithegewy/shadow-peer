#[cfg(not(target_arch = "wasm32"))]
use std::env;
#[cfg(not(target_arch = "wasm32"))]
use std::process;

#[cfg(not(target_arch = "wasm32"))]
use shadowpeer::bridge::{
    BridgeConfig, command_available, ensure_arti_proxy, run_http_server, sanitize_magnet_for_tor,
};

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    if let Err(error) = run() {
        eprintln!("bridge: {error}");
        process::exit(1);
    }
}

#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
fn run() -> Result<(), String> {
    let config = BridgeConfig::from_env()?;
    let mut args = env::args().skip(1);

    match args.next().as_deref() {
        Some("--check") => {
            config.validate()?;
            check_command(&config.arti_bin)?;
            println!("bridge check passed");
            Ok(())
        }
        Some("--sanitize-magnet") => {
            let magnet = args.next().ok_or_else(|| {
                "usage: cargo run --bin bridge -- --sanitize-magnet <magnet>".to_string()
            })?;
            let sanitized = sanitize_magnet_for_tor(&magnet)?;
            println!("{}", sanitized.magnet);
            Ok(())
        }
        Some(other) => Err(format!("unknown argument: {other}")),
        None => {
            config.validate()?;
            let _arti_child = ensure_arti_proxy(&config)?;
            run_http_server(config)
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn check_command(command: &str) -> Result<(), String> {
    if command_available(command) {
        Ok(())
    } else {
        Err(format!(
            "{command} was not found on PATH. Install it or set the matching *_BIN environment variable."
        ))
    }
}
