#[cfg(target_arch = "wasm32")]
use js_sys::Date;
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::prelude::*;
#[cfg(target_arch = "wasm32")]
use wasm_bindgen_futures::JsFuture;
#[cfg(target_arch = "wasm32")]
use web_sys::{Request, RequestInit, RequestMode, window};

#[cfg(target_arch = "wasm32")]
pub mod wasm;

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
pub async fn race_endpoints() -> Result<String, JsValue> {
    let endpoints = vec![
        "https://github.io",
        "https://vercel.app",
        "https://netlify.app",
    ];

    let mut futures = Vec::new();

    for url in endpoints {
        futures.push(Box::pin(ping_endpoint(url)));
    }

    // Wait for the single fastest endpoint to resolve
    let (fastest_url, latency) = futures_util::future::select_all(futures).await.0?;

    web_sys::console::log_1(&JsValue::from_str(&format!(
        "Winner: {} at {}ms",
        fastest_url, latency
    )));
    Ok(fastest_url)
}

#[cfg(target_arch = "wasm32")]
async fn ping_endpoint(url: &'static str) -> Result<(String, f64), JsValue> {
    let opts = RequestInit::new();
    opts.set_method("HEAD"); // Tiny payload size
    opts.set_mode(RequestMode::Cors);

    let request = Request::new_with_str_and_init(url, &opts)?;
    let window = window().unwrap();

    let start_time = Date::now();
    // Execute the fetch promise
    let _response_value = JsFuture::from(window.fetch_with_request(&request)).await?;
    let end_time = Date::now();

    let latency = end_time - start_time;
    Ok((url.to_string(), latency))
}

#[cfg(not(target_arch = "wasm32"))]
pub mod bridge;

/// ShadowPeer private-swarm overlay core: piece protocol, verification, sender
/// scoring, job state machine, and TURN credential minting. Pure logic, no external
/// dependencies, so it compiles for both the native bridge and a future wasm client.
pub mod overlay;
