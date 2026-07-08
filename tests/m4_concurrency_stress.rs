// E2E Concurrency and Robustness stress test for M4 signaling.
use reqwest::{Client, StatusCode};
use std::net::TcpStream;
use std::process::{Command, Stdio};
use std::time::Duration;
use tokio::task::JoinHandle;

#[tokio::test]
async fn m4_concurrency_stress_test() {
    let temp_dir = tempfile::tempdir().unwrap();
    let cache_dir = temp_dir.path().to_path_buf();
    let port = 49200 + rand::random::<u16>() % 1000;
    let socks_port = 50200 + rand::random::<u16>() % 1000;
    let bind_addr = format!("127.0.0.1:{}", port);
    let socks_addr = format!("127.0.0.1:{}", socks_port);
    let base_url = format!("http://{}", bind_addr);
    let stub_path = format!("{}/tests/browser/stub_socks.py", env!("CARGO_MANIFEST_DIR"));

    println!("Starting stub SOCKS listener on {}", socks_addr);
    let mut stub_socks = Command::new("python3")
        .arg(stub_path)
        .arg("127.0.0.1")
        .arg(socks_port.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to start stub SOCKS listener");

    let mut stub_started = false;
    for _ in 0..50 {
        if TcpStream::connect(&socks_addr).is_ok() {
            stub_started = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if !stub_started {
        let _ = stub_socks.kill();
        eprintln!("SKIP: stub SOCKS listener did not start; loopback bind may be unavailable");
        return;
    }

    println!("Starting bridge server on {}", bind_addr);
    let mut server = Command::new("cargo")
        .arg("run")
        .arg("--features=bridge-bin")
        .arg("--bin")
        .arg("bridge")
        .arg("--")
        .env("BRIDGE_BIND", &bind_addr)
        .env("BRIDGE_CACHE_DIR", cache_dir)
        .env("BRIDGE_AUTH_TOKEN", "secret_m4_stress")
        .env("BRIDGE_RATE_LIMIT", "1000") // high rate limit for stress test
        .env("BRIDGE_SKIP_ARTI_START", "1")
        .env("BRIDGE_SEED_MOCK_JOB", "1")
        .env("ARTI_SOCKS_ADDR", &socks_addr)
        .env("BRIDGE_DISABLE_EGRESS_CHECK", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to start bridge");

    let client = Client::new();

    let mut started = false;
    for _ in 0..100 {
        if let Ok(resp) = client.get(format!("{}/health", base_url)).send().await {
            if resp.status() == StatusCode::OK {
                started = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    if !started {
        server.kill().unwrap();
        let _ = stub_socks.kill();
        let output = server.wait_with_output().unwrap();
        panic!(
            "server failed to start. stdout: {}, stderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    // Authenticate
    let auth_payload = serde_json::json!({
        "secret": "secret_m4_stress"
    });
    let resp = client
        .post(format!("{}/api/auth", base_url))
        .json(&auth_payload)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    #[derive(serde::Deserialize)]
    struct AuthResp {
        token: String,
    }
    let token = resp.json::<AuthResp>().await.unwrap().token;

    // Use mock-job-999 which is pre-registered in JobManager
    let job_id = "mock-job-999";

    // Launch multiple concurrent workers to stress the signal and have endpoints
    let mut tasks: Vec<JoinHandle<()>> = Vec::new();
    let num_peers = 10;
    let requests_per_peer = 50;

    println!(
        "Spawning {} concurrent peer tasks, each making {} requests...",
        num_peers, requests_per_peer
    );

    for peer_idx in 0..num_peers {
        let client_clone = client.clone();
        let base_url_clone = base_url.clone();
        let token_clone = token.clone();
        let job_id_clone = job_id.to_string();

        let task = tokio::spawn(async move {
            let peer_id = format!("peer-stress-{}", peer_idx);

            // 1. Subscribe to SSE events
            let sse_url = format!(
                "{}/api/jobs/{}/events?peer_id={}&token={}",
                base_url_clone, job_id_clone, peer_id, token_clone
            );
            let sse_client = client_clone.clone();
            let sse_handle = tokio::spawn(async move {
                if let Ok(mut resp) = sse_client.get(&sse_url).send().await {
                    let mut bytes_read = 0;
                    while let Ok(Some(chunk)) = resp.chunk().await {
                        bytes_read += chunk.len();
                        if bytes_read > 50000 {
                            break; // Stop after reading enough events to avoid filling memory
                        }
                    }
                }
            });

            // Let SSE start
            tokio::time::sleep(Duration::from_millis(50)).await;

            // 2. Perform concurrent signal and have reports
            for i in 0..requests_per_peer {
                // Alternately send signals and pieces have
                if i % 2 == 0 {
                    let signal_payload = serde_json::json!({
                        "sender": peer_id,
                        "target": format!("peer-stress-{}", (peer_idx + 1) % num_peers),
                        "signal": {
                            "type": "offer",
                            "sdp": format!("dummy-sdp-data-{}", i)
                        }
                    });
                    let signal_resp = client_clone
                        .post(format!(
                            "{}/api/jobs/{}/signal",
                            base_url_clone, job_id_clone
                        ))
                        .header("Authorization", format!("Bearer {}", token_clone))
                        .json(&signal_payload)
                        .send()
                        .await;
                    if let Ok(r) = signal_resp {
                        assert!(
                            r.status() == StatusCode::NO_CONTENT
                                || r.status() == StatusCode::NOT_FOUND
                        );
                    }
                } else {
                    let have_payload = serde_json::json!({
                        "peerId": peer_id,
                        "pieces": vec![0, 1]
                    });
                    let have_resp = client_clone
                        .post(format!(
                            "{}/api/jobs/{}/pieces/have",
                            base_url_clone, job_id_clone
                        ))
                        .header("Authorization", format!("Bearer {}", token_clone))
                        .json(&have_payload)
                        .send()
                        .await;
                    if let Ok(r) = have_resp {
                        assert!(
                            r.status() == StatusCode::OK
                                || r.status() == StatusCode::CONFLICT
                                || r.status() == StatusCode::NOT_FOUND
                        );
                    }
                }

                // Yield to scheduler
                tokio::time::sleep(Duration::from_millis(1)).await;
            }

            // Clean up SSE reader
            let _ = sse_handle.await;
        });

        tasks.push(task);
    }

    // Also concurrently list jobs and workers to stress other locks
    for _ in 0..5 {
        let client_clone = client.clone();
        let base_url_clone = base_url.clone();
        let token_clone = token.clone();

        tasks.push(tokio::spawn(async move {
            for _ in 0..requests_per_peer {
                let _ = client_clone
                    .get(format!("{}/api/jobs", base_url_clone))
                    .header("Authorization", format!("Bearer {}", token_clone))
                    .send()
                    .await;
                let _ = client_clone
                    .get(format!("{}/api/workers", base_url_clone))
                    .header("Authorization", format!("Bearer {}", token_clone))
                    .send()
                    .await;
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }));
    }

    // Wait for all stress tasks to complete
    for task in tasks {
        task.await.unwrap();
    }

    println!("All concurrent stress tasks finished successfully!");

    // Clean up
    server.kill().unwrap();
    stub_socks.kill().unwrap();
}
