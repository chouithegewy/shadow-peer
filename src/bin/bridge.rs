use std::env;
use std::process;

use wasm_router::bridge::{
    BridgeConfig, command_available, ensure_arti_proxy, run_http_server, sanitize_magnet_for_tor,
};

fn main() {
    if let Err(error) = run() {
        eprintln!("bridge: {error}");
        process::exit(1);
    }
}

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

fn check_command(command: &str) -> Result<(), String> {
    if command_available(command) {
        Ok(())
    } else {
        Err(format!(
            "{command} was not found on PATH. Install it or set the matching *_BIN environment variable."
        ))
    }
}
