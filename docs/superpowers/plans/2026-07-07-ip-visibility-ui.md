# IP Visibility in the ShadowPeer UI — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Surface the four network identities of a ShadowPeer session (client IP as the coordinator sees it, per-worker Tor exit IP, WebRTC swarm peers, and what the swarm sees of this browser) in the web UI.

**Architecture:** Add a shared `client_ip` helper that both the new `/api/whoami` route and the existing rate limiter use (fixing behind-proxy bucketing); a per-worker `exit_ip` probe module that periodically queries `check.torproject.org` through the SOCKS proxy and stores the result on the worker record; and a "Network" panel in `index.html` that reads `/api/whoami`, the job snapshot's per-worker exit IPs, and local `RTCPeerConnection.getStats()`.

**Tech Stack:** Rust (axum, reqwest with socks feature, serde, tokio), vanilla JS/WebRTC in `index.html`. No new crates (offline sandbox — reqwest is already a dependency).

## Global Constraints

- No new crates may be added (offline sandbox). Reuse `reqwest`, `serde`, `axum`, `tokio`, and the crate's own `overlay` modules only.
- Build/test the coordinator with the feature flag: `cargo build --features bridge-bin` and `cargo test --features bridge-bin`.
- All new config is env-driven via the existing helpers in `src/bridge/config.rs` (`env_flag`, `env_u64`). Flags default OFF; the exit-IP probe defaults ON with a 5-minute (300s) interval.
- Forwarded headers are only trusted when `BRIDGE_TRUST_FORWARDED_FOR` is set; otherwise always use the socket address. When trusted, resolution order is: **`X-Real-IP` → rightmost `X-Forwarded-For` entry → socket**. Only proxy-controlled values are used: with a single appending reverse proxy the *leftmost* XFF entry is client-controlled (spoofable), so the helper uses `X-Real-IP` (set by the proxy) first and, failing that, the rightmost XFF entry (the value the proxy appended). Malformed/absent → next source, ending at the socket address.
- Probe failures are non-fatal: never fail a job or request because an exit-IP lookup failed.
- Money/secret-free: the panel must never display another browser peer's real IP — only `srflx`/`relay` candidate addresses.

---

### Task 1: `client_ip` shared helper + `trust_forwarded_for` config

**Files:**
- Create: `src/bridge/client_ip.rs`
- Modify: `src/bridge/mod.rs` (add `pub(crate) mod client_ip;`)
- Modify: `src/bridge/config.rs` (add `trust_forwarded_for` field + parse + test config helpers)

**Interfaces:**
- Produces: `client_ip(headers: &axum::http::HeaderMap, socket: std::net::SocketAddr, trust_forwarded: bool) -> (std::net::IpAddr, ClientIpSource)`; `enum ClientIpSource { XForwardedFor, XRealIp, Socket }` with `fn as_str(&self) -> &'static str`.
- Produces: `BridgeConfig.trust_forwarded_for: bool`.

- [ ] **Step 1: Add the config field and parsing.**

In `src/bridge/config.rs`, add to `struct BridgeConfig` (after `require_cache_encryption`):
```rust
    pub trust_forwarded_for: bool,
```
In `from_env()`'s returned struct literal (after `require_cache_encryption: env_flag(...)`):
```rust
            trust_forwarded_for: env_flag("BRIDGE_TRUST_FORWARDED_FOR"),
```
Add the same field to BOTH test config literals in `config.rs` (`rejects_remote_bind_without_explicit_override` and `valid_config`), each as:
```rust
            trust_forwarded_for: false,
```

- [ ] **Step 2: Write the failing test for the helper.**

Create `src/bridge/client_ip.rs`:
```rust
use std::net::{IpAddr, SocketAddr};

use axum::http::HeaderMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClientIpSource {
    XForwardedFor,
    XRealIp,
    Socket,
}

impl ClientIpSource {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            ClientIpSource::XForwardedFor => "x-forwarded-for",
            ClientIpSource::XRealIp => "x-real-ip",
            ClientIpSource::Socket => "socket",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (k, v) in pairs {
            map.insert(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                v.parse().unwrap(),
            );
        }
        map
    }

    fn socket() -> SocketAddr {
        "127.0.0.1:5000".parse().unwrap()
    }

    #[test]
    fn untrusted_always_uses_socket() {
        let h = headers(&[("x-forwarded-for", "203.0.113.7")]);
        let (ip, source) = client_ip(&h, socket(), false);
        assert_eq!(ip, "127.0.0.1".parse::<IpAddr>().unwrap());
        assert_eq!(source, ClientIpSource::Socket);
    }

    #[test]
    fn trusted_uses_leftmost_forwarded_for() {
        let h = headers(&[("x-forwarded-for", "203.0.113.7, 10.0.0.1")]);
        let (ip, source) = client_ip(&h, socket(), true);
        assert_eq!(ip, "203.0.113.7".parse::<IpAddr>().unwrap());
        assert_eq!(source, ClientIpSource::XForwardedFor);
    }

    #[test]
    fn trusted_falls_back_to_x_real_ip() {
        let h = headers(&[("x-real-ip", "198.51.100.9")]);
        let (ip, source) = client_ip(&h, socket(), true);
        assert_eq!(ip, "198.51.100.9".parse::<IpAddr>().unwrap());
        assert_eq!(source, ClientIpSource::XRealIp);
    }

    #[test]
    fn trusted_malformed_forwarded_for_falls_back_to_socket() {
        let h = headers(&[("x-forwarded-for", "not-an-ip")]);
        let (ip, source) = client_ip(&h, socket(), true);
        assert_eq!(ip, "127.0.0.1".parse::<IpAddr>().unwrap());
        assert_eq!(source, ClientIpSource::Socket);
    }
}
```

- [ ] **Step 3: Run the test to verify it fails.**

Run: `cargo test --features bridge-bin --lib bridge::client_ip`
Expected: FAIL — `cannot find function 'client_ip'`.

- [ ] **Step 4: Implement the helper.**

Add above the `#[cfg(test)]` module in `src/bridge/client_ip.rs`:
```rust
/// Resolve the real client IP. When `trust_forwarded` is set (bridge is behind a
/// known reverse proxy), prefer the leftmost `X-Forwarded-For` entry, then
/// `X-Real-IP`; otherwise, and on any parse failure, use the socket address.
pub(crate) fn client_ip(
    headers: &HeaderMap,
    socket: SocketAddr,
    trust_forwarded: bool,
) -> (IpAddr, ClientIpSource) {
    if trust_forwarded {
        if let Some(ip) = headers
            .get("x-forwarded-for")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next())
            .map(str::trim)
            .and_then(|value| value.parse::<IpAddr>().ok())
        {
            return (ip, ClientIpSource::XForwardedFor);
        }
        if let Some(ip) = headers
            .get("x-real-ip")
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .and_then(|value| value.parse::<IpAddr>().ok())
        {
            return (ip, ClientIpSource::XRealIp);
        }
    }
    (socket.ip(), ClientIpSource::Socket)
}
```
Add `pub(crate) mod client_ip;` to `src/bridge/mod.rs`.

- [ ] **Step 5: Run the tests to verify they pass.**

Run: `cargo test --features bridge-bin --lib bridge::client_ip`
Expected: PASS (4 tests). Also run `cargo test --features bridge-bin --lib bridge::config` — Expected: PASS (config literals still compile).

- [ ] **Step 6: Commit.**

```bash
git add src/bridge/client_ip.rs src/bridge/mod.rs src/bridge/config.rs
git commit -m "feat(http): add client_ip helper honoring trusted X-Forwarded-For"
```

---

### Task 2: `/api/whoami` route + reroute rate limiter through `client_ip`

**Files:**
- Modify: `src/bridge/http.rs` (AppState, route table, `create_job`, `mint_auth_token`, new handler)
- Test: `src/bridge/http.rs` (`#[cfg(test)]` module)

**Interfaces:**
- Consumes: `client_ip(&HeaderMap, SocketAddr, bool)`, `ClientIpSource` from Task 1.
- Produces: `GET /api/whoami` → JSON `{ "clientIp": String, "via": String }`. New `AppState.trust_forwarded_for: bool`.

- [ ] **Step 1: Thread the config flag into AppState.**

In `src/bridge/http.rs`, add to `struct AppState`:
```rust
    trust_forwarded_for: bool,
```
In `run_http_server_async`, in the `AppState { ... }` construction add:
```rust
        trust_forwarded_for: config.trust_forwarded_for,
```
Add the route in the router builder (next to `/api/jobs`):
```rust
        .route("/api/whoami", get(whoami))
```
Add `use super::client_ip::client_ip;` to the imports and `use axum::http::HeaderMap;` (HeaderMap is already imported).

- [ ] **Step 2: Write the failing test.**

Add to the `#[cfg(test)] mod tests` in `http.rs`:
```rust
    #[test]
    fn whoami_prefers_trusted_forwarded_for() {
        use axum::http::HeaderMap;
        use super::super::client_ip::{client_ip, ClientIpSource};

        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "203.0.113.7".parse().unwrap());
        let socket = "127.0.0.1:9".parse().unwrap();

        let (ip, source) = client_ip(&headers, socket, true);
        assert_eq!(ip.to_string(), "203.0.113.7");
        assert_eq!(source.as_str(), "x-forwarded-for");

        let (ip, source) = client_ip(&headers, socket, false);
        assert_eq!(ip.to_string(), "127.0.0.1");
        assert_eq!(source.as_str(), "socket");
    }
```

- [ ] **Step 3: Run the test to verify it fails.**

Run: `cargo test --features bridge-bin --lib bridge::http::tests::whoami_prefers_trusted_forwarded_for`
Expected: FAIL — unresolved import `client_ip` / handler not yet added (compile error).

- [ ] **Step 4: Implement the handler and reroute the limiter.**

Add the handler near `mint_auth_token` in `http.rs`:
```rust
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WhoamiResponse {
    client_ip: String,
    via: String,
}

async fn whoami(
    State(app_state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Json<WhoamiResponse> {
    let (ip, source) = client_ip(&headers, addr, app_state.trust_forwarded_for);
    Json(WhoamiResponse {
        client_ip: ip.to_string(),
        via: source.as_str().to_string(),
    })
}
```
Reroute the rate limiter in `create_job`: change its signature to also take `headers: HeaderMap` and replace `app_state.rate_limiter.check(addr.ip())` with:
```rust
    let (client, _source) = client_ip(&headers, addr, app_state.trust_forwarded_for);
    if let Err(retry_after) = app_state.rate_limiter.check(client) {
```
Add `headers: HeaderMap` as a parameter to `create_job` (after `ConnectInfo(addr)`). Do the same rerouting in `mint_auth_token`: add `ConnectInfo(addr): ConnectInfo<SocketAddr>` is already present — add `headers: HeaderMap` param and replace `app_state.rate_limiter.check(addr.ip())` with the `client_ip`-derived address exactly as above.

- [ ] **Step 5: Run tests to verify they pass.**

Run: `cargo test --features bridge-bin --lib bridge::http`
Expected: PASS (existing metrics test + new whoami test). Then `cargo build --features bridge-bin` — Expected: clean build.

- [ ] **Step 6: Commit.**

```bash
git add src/bridge/http.rs
git commit -m "feat(http): add /api/whoami and rate-limit by real client IP"
```

---

### Task 3: `exit_ip` probe module + config

**Files:**
- Create: `src/bridge/exit_ip.rs`
- Modify: `src/bridge/mod.rs` (add `pub(crate) mod exit_ip;`)
- Modify: `src/bridge/config.rs` (add `exit_ip_refresh: Duration`, `disable_exit_ip_probe: bool` + test literals)

**Interfaces:**
- Produces: `#[derive(Clone, Debug, Serialize)] struct ExitIpInfo { exit_ip: String, is_tor: bool, checked_at: u64 }` (camelCase serde).
- Produces: `async fn probe_exit_ip(socks_addr: std::net::SocketAddr) -> Result<ExitIpInfo, String>`.
- Produces: `fn parse_check_response(body: &str, now: u64) -> Result<ExitIpInfo, String>`.
- Produces: `BridgeConfig.exit_ip_refresh: Duration`, `BridgeConfig.disable_exit_ip_probe: bool`.

- [ ] **Step 1: Add config fields.**

In `src/bridge/config.rs` `struct BridgeConfig` add:
```rust
    pub exit_ip_refresh: Duration,
    pub disable_exit_ip_probe: bool,
```
In `from_env()`:
```rust
            exit_ip_refresh: Duration::from_secs(env_u64("BRIDGE_EXIT_IP_REFRESH_SECS", 300)?),
            disable_exit_ip_probe: env_flag("BRIDGE_DISABLE_EXIT_IP_PROBE"),
```
Add to both test config literals:
```rust
            exit_ip_refresh: Duration::from_secs(300),
            disable_exit_ip_probe: false,
```

- [ ] **Step 2: Write the failing parse test.**

Create `src/bridge/exit_ip.rs`:
```rust
use std::net::SocketAddr;
use std::time::Duration;

use serde::Serialize;

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExitIpInfo {
    pub exit_ip: String,
    pub is_tor: bool,
    pub checked_at: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tor_check_response() {
        let body = r#"{"IsTor":true,"IP":"185.220.101.4"}"#;
        let info = parse_check_response(body, 1_700_000_000).unwrap();
        assert_eq!(info.exit_ip, "185.220.101.4");
        assert!(info.is_tor);
        assert_eq!(info.checked_at, 1_700_000_000);
    }

    #[test]
    fn parses_non_tor_response() {
        let body = r#"{"IsTor":false,"IP":"203.0.113.9"}"#;
        let info = parse_check_response(body, 1).unwrap();
        assert!(!info.is_tor);
        assert_eq!(info.exit_ip, "203.0.113.9");
    }

    #[test]
    fn rejects_malformed_body() {
        assert!(parse_check_response("not json", 1).is_err());
        assert!(parse_check_response("{}", 1).is_err());
    }

    #[test]
    fn serializes_camel_case() {
        let info = ExitIpInfo {
            exit_ip: "1.2.3.4".to_string(),
            is_tor: true,
            checked_at: 5,
        };
        let value = serde_json::to_value(&info).unwrap();
        assert_eq!(value.get("exitIp").unwrap(), "1.2.3.4");
        assert_eq!(value.get("isTor").unwrap(), true);
        assert_eq!(value.get("checkedAt").unwrap(), 5);
    }
}
```

- [ ] **Step 3: Run the test to verify it fails.**

Run: `cargo test --features bridge-bin --lib bridge::exit_ip`
Expected: FAIL — `cannot find function 'parse_check_response'`.

- [ ] **Step 4: Implement parse + probe.**

Add above the test module in `src/bridge/exit_ip.rs`:
```rust
#[derive(serde::Deserialize)]
struct CheckResponse {
    #[serde(rename = "IsTor")]
    is_tor: bool,
    #[serde(rename = "IP")]
    ip: String,
}

pub(crate) fn parse_check_response(body: &str, now: u64) -> Result<ExitIpInfo, String> {
    let parsed: CheckResponse = serde_json::from_str(body)
        .map_err(|error| format!("invalid check.torproject.org response: {error}"))?;
    if parsed.ip.is_empty() {
        return Err("check.torproject.org response had empty IP".to_string());
    }
    Ok(ExitIpInfo {
        exit_ip: parsed.ip,
        is_tor: parsed.is_tor,
        checked_at: now,
    })
}

/// Query check.torproject.org through the SOCKS proxy to learn the exit IP the
/// current circuit presents. Best-effort — the returned exit approximates the
/// worker's, since Tor multiplexes circuits per stream.
pub(crate) async fn probe_exit_ip(socks_addr: SocketAddr) -> Result<ExitIpInfo, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .proxy(
            reqwest::Proxy::all(format!("socks5h://{socks_addr}"))
                .map_err(|error| format!("failed to configure SOCKS proxy: {error}"))?,
        )
        .build()
        .map_err(|error| format!("failed to build exit-ip client: {error}"))?;

    let body = client
        .get("https://check.torproject.org/api/ip")
        .send()
        .await
        .map_err(|error| format!("exit-ip probe request failed: {error}"))?
        .error_for_status()
        .map_err(|error| format!("exit-ip probe returned error: {error}"))?
        .text()
        .await
        .map_err(|error| format!("failed to read exit-ip response: {error}"))?;

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    parse_check_response(&body, now)
}
```
Add `pub(crate) mod exit_ip;` to `src/bridge/mod.rs`.

- [ ] **Step 5: Run tests to verify they pass.**

Run: `cargo test --features bridge-bin --lib bridge::exit_ip`
Expected: PASS (4 tests). Then `cargo test --features bridge-bin --lib bridge::config` — Expected: PASS.

- [ ] **Step 6: Commit.**

```bash
git add src/bridge/exit_ip.rs src/bridge/mod.rs src/bridge/config.rs
git commit -m "feat(egress): add per-circuit Tor exit-IP probe module"
```

---

### Task 4: Store exit IP on the worker record + snapshot

**Files:**
- Modify: `src/bridge/scheduler.rs` (`WorkerRecord`, `WorkerSnapshot`, new setter, `WorkerLease` method, test)

**Interfaces:**
- Consumes: `ExitIpInfo` from Task 3.
- Produces: `WorkerScheduler::set_exit_ip(&self, worker_id: &str, info: ExitIpInfo)`; `WorkerLease::set_exit_ip(&self, info: ExitIpInfo)`; `WorkerSnapshot.exit_ip: Option<ExitIpInfo>` (serialized as `exitIp`).

- [ ] **Step 1: Write the failing test.**

Add to `scheduler.rs` `#[cfg(test)] mod tests`:
```rust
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
```

- [ ] **Step 2: Run the test to verify it fails.**

Run: `cargo test --features bridge-bin --lib bridge::scheduler::tests::records_exit_ip_on_worker`
Expected: FAIL — no method `set_exit_ip`.

- [ ] **Step 3: Implement storage.**

In `scheduler.rs`:
- Add `use crate::bridge::exit_ip::ExitIpInfo;` at the top.
- Add field to `struct WorkerRecord`: `exit_ip: Option<ExitIpInfo>,`
- In `reserve`, initialize the new record with `exit_ip: None,`.
- Add field to `struct WorkerSnapshot`: `pub exit_ip: Option<ExitIpInfo>,`
- In `WorkerRecord::snapshot`, add `exit_ip: self.exit_ip.clone(),`.
- Add a scheduler method (after `record_command`):
```rust
    pub(crate) fn set_exit_ip(&self, worker_id: &str, info: ExitIpInfo) {
        let mut state = self.inner.lock().expect("scheduler mutex poisoned");
        if let Some(worker) = state.workers.get_mut(worker_id) {
            worker.exit_ip = Some(info);
        }
    }
```
- Add a `WorkerLease` method (in `impl WorkerLease`):
```rust
    pub(crate) fn set_exit_ip(&self, info: crate::bridge::exit_ip::ExitIpInfo) {
        self.scheduler.set_exit_ip(&self.worker_id, info);
    }
```

- [ ] **Step 4: Run tests to verify they pass.**

Run: `cargo test --features bridge-bin --lib bridge::scheduler`
Expected: PASS (existing 3 tests + new test).

- [ ] **Step 5: Commit.**

```bash
git add src/bridge/scheduler.rs
git commit -m "feat(scheduler): store per-worker exit IP in the snapshot"
```

---

### Task 5: Spawn the periodic probe when a worker launches

**Files:**
- Modify: `src/bridge/job.rs` (worker launch loop in `start_job`)

**Interfaces:**
- Consumes: `WorkerLease::set_exit_ip`, `exit_ip::probe_exit_ip`, `config.socks_addr`, `config.exit_ip_refresh`, `config.disable_exit_ip_probe`, the job `cancel_flag`.

- [ ] **Step 1: Add the probe-spawning helper.**

In `src/bridge/job.rs`, add a free function (near `run_worker_job`):
```rust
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
```
Note: `WorkerLease` is `Clone`; the worker loop must clone the lease before moving the original into `run_worker_job`.

- [ ] **Step 2: Wire it into the launch loop.**

In `start_job`, inside the `for replica_index` loop, AFTER `let worker_id = worker_lease.worker_id().to_string();` and BEFORE the `thread::spawn(move || run_worker_job(...))` line, insert:
```rust
            if !self.config.disable_exit_ip_probe {
                spawn_exit_ip_probe(
                    worker_lease.clone(),
                    self.config.socks_addr,
                    self.config.exit_ip_refresh,
                    cancel_flag.clone(),
                );
            }
```
`worker_lease` is moved into `run_worker_job` on the next line, so the `.clone()` above must come first (it does).

- [ ] **Step 3: Build and run the job tests.**

Run: `cargo build --features bridge-bin`
Expected: clean build.
Run: `cargo test --features bridge-bin --lib bridge::job`
Expected: PASS (existing job tests unaffected — probe is a fire-and-forget thread that no test asserts on; with a live SOCKS proxy absent it just logs failures).

- [ ] **Step 4: Commit.**

```bash
git add src/bridge/job.rs
git commit -m "feat(job): probe each shadow worker's Tor exit IP periodically"
```

---

### Task 6: "Network" panel in the UI

**Files:**
- Modify: `index.html` (add DOM section under `#details`, add JS to populate it)

**Interfaces:**
- Consumes: `GET /api/whoami` → `{ clientIp, via }`; the job snapshot's `workers[].exitIp` (via `worker_status` embedded in the job snapshot / `/api/workers`); local `RTCPeerConnection` objects in the existing `connections` map.

- [ ] **Step 1: Add the panel markup.**

In `index.html`, inside the `<section id="details">` block (after the existing rows, around line 200), add:
```html
        <div class="network-panel">
          <h3>Network</h3>
          <div class="net-row"><span>You → coordinator</span><strong id="net-client-ip">unknown</strong></div>
          <div class="net-row"><span>Shadow peer(s) → swarm</span><strong id="net-exit-ips">unknown</strong></div>
          <div class="net-row"><span>Browser swarm</span><strong id="net-swarm-peers">none</strong></div>
          <div class="net-row"><span>Swarm sees you as</span><strong id="net-self-candidates">unknown</strong></div>
        </div>
```

- [ ] **Step 2: Populate client IP.**

In the `<script>`, add a function and call it on load (near where `authenticatedFetch` is defined):
```javascript
        async function refreshClientIp() {
          try {
            const res = await authenticatedFetch('/api/whoami');
            if (!res.ok) return;
            const data = await res.json();
            document.getElementById('net-client-ip').textContent =
              `${data.clientIp} (via ${data.via})`;
          } catch (_) { /* leave 'unknown' */ }
        }
        refreshClientIp();
```

- [ ] **Step 3: Populate shadow exit IPs from `/api/workers`.**

The `JobSnapshot` does NOT embed worker data (it only has `workerIds: string[]`). Exit IPs come from `GET /api/workers`, which returns the `SchedulerSnapshot` shape `{ maxWorkers, activeWorkers, availableWorkers, workers: [{ workerId, jobId, exitIp: { exitIp, isTor, checkedAt } | null, ... }] }`. Add:
```javascript
        async function refreshExitIps(jobId) {
          try {
            const res = await authenticatedFetch('/api/workers');
            if (!res.ok) return;
            const snapshot = await res.json();
            const workers = (snapshot.workers || []).filter(
              (w) => !jobId || w.jobId === jobId);
            const parts = workers.map((w) => {
              if (!w.exitIp) return `${w.workerId}: unknown`;
              const tor = w.exitIp.isTor ? 'Tor ✓' : 'Tor ✗';
              return `${w.workerId}: ${w.exitIp.exitIp} (${tor})`;
            });
            document.getElementById('net-exit-ips').textContent =
              parts.length ? parts.join('; ') : 'unknown';
          } catch (_) { /* leave 'unknown' */ }
        }
```
Call `refreshExitIps(activeJobId)` from the same polling loop that refreshes the job snapshot (near line 283), passing the current `activeJobId` (or no argument to show all workers when no job is selected).

- [ ] **Step 4: Populate swarm peers + self candidates from WebRTC.**

Add a function that reads the existing `connections` map (peerId → RTCPeerConnection) and each connection's stats:
```javascript
        async function refreshSwarmView() {
          const peerIds = Array.from(connections.keys());
          document.getElementById('net-swarm-peers').textContent =
            peerIds.length ? peerIds.map((id) => {
              const pc = connections.get(id);
              return `${id} (${pc.connectionState})`;
            }).join(', ') : 'none';

          const seen = new Set();
          for (const pc of connections.values()) {
            let stats;
            try { stats = await pc.getStats(); } catch (_) { continue; }
            stats.forEach((report) => {
              if (report.type === 'local-candidate' &&
                  (report.candidateType === 'srflx' || report.candidateType === 'relay')) {
                seen.add(`${report.candidateType}:${report.address || report.ip}`);
              }
            });
          }
          document.getElementById('net-self-candidates').textContent =
            seen.size ? Array.from(seen).join(', ') : 'unknown';
        }
        setInterval(refreshSwarmView, 5000);
```
Ensure `connections` is in scope (it is defined near line 343 as `const connections = new Map()`); if it is block-scoped inside a function, hoist the `refreshSwarmView` call to the same scope or expose the map.

- [ ] **Step 5: Manual end-to-end verification.**

The bridge serves `index.html` directly, so no rebuild of wasm is needed for HTML/JS changes. Start the bridge locally and drive it:
```bash
BRIDGE_TRUST_FORWARDED_FOR=1 cargo run --features bridge-bin --bin bridge
```
Then use the `/run` skill (or a browser) to load `http://127.0.0.1:8787/`, confirm:
- "You → coordinator" shows an IP and `via`.
- With a live job + SOCKS proxy, "Shadow peer(s)" shows an exit IP and Tor badge (or "unknown" if the probe hasn't completed / proxy absent — acceptable).
- "Browser swarm" / "Swarm sees you as" populate once a WebRTC peer connects (or read "none"/"unknown" gracefully).
Verify the page never throws in the console when sources are missing.

- [ ] **Step 6: Commit.**

```bash
git add index.html
git commit -m "feat(ui): add Network panel showing client, exit, and swarm IPs"
```

---

## Self-Review Notes

- **Spec coverage:** Component 1 (client IP + XFF + rate-limiter fix) → Tasks 1–2. Component 2 (per-worker periodic exit-IP probe, config vars, snapshot) → Tasks 3–5. Component 3 (Network panel, four groups, getStats srflx/relay) → Task 6. Config table (`BRIDGE_TRUST_FORWARDED_FOR`, `BRIDGE_EXIT_IP_REFRESH_SECS`, `BRIDGE_DISABLE_EXIT_IP_PROBE`) → Tasks 1 and 3. Testing section → per-task tests + Task 6 manual verification.
- **Type consistency:** `ExitIpInfo { exit_ip, is_tor, checked_at }` (serde camelCase → `exitIp`/`isTor`/`checkedAt`) is defined in Task 3 and consumed unchanged in Tasks 4–6. `client_ip(&HeaderMap, SocketAddr, bool) -> (IpAddr, ClientIpSource)` defined in Task 1, consumed in Task 2. `WorkerSnapshot.exit_ip` (→ `exitIp`) defined in Task 4, read in Task 6.
- **Snapshot shape resolved:** `JobSnapshot` carries only `workerIds`, so exit IPs are read from `GET /api/workers` (`SchedulerSnapshot`) and filtered by `jobId` (Task 6, Step 3).
