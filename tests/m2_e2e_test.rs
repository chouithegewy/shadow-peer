use reqwest::{Client, StatusCode};
use std::net::TcpStream;
use std::process::{Command, Stdio};
use std::time::Duration;

#[tokio::test]
async fn m2_e2e_test() {
    let temp_dir = tempfile::tempdir().unwrap();
    let cache_dir = temp_dir.path().to_path_buf();
    let port = 49100 + rand::random::<u16>() % 1000;
    let socks_port = 50100 + rand::random::<u16>() % 1000;
    let bind_addr = format!("127.0.0.1:{}", port);
    let socks_addr = format!("127.0.0.1:{}", socks_port);
    let base_url = format!("http://{}", bind_addr);
    let stub_path = format!("{}/tests/browser/stub_socks.py", env!("CARGO_MANIFEST_DIR"));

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

    let mut server = Command::new("cargo")
        .arg("run")
        .arg("--features=bridge-bin")
        .arg("--bin")
        .arg("bridge")
        .arg("--")
        .env("BRIDGE_BIND", &bind_addr)
        .env("BRIDGE_CACHE_DIR", cache_dir)
        .env("BRIDGE_AUTH_TOKEN", "secret123")
        .env("BRIDGE_RATE_LIMIT", "2")
        .env("BRIDGE_JOB_TTL_SECS", "2") // Expire quickly
        .env("BRIDGE_SKIP_ARTI_START", "1") // We don't need arti actually running to just queue jobs
        .env("ARTI_SOCKS_ADDR", &socks_addr)
        .env("BRIDGE_DISABLE_EGRESS_CHECK", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to start bridge");

    let client = Client::new();

    let mut started = false;
    for _ in 0..100 {
        // Wait up to 10 seconds for `cargo run` to build and start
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

    // 1. Verify unauthenticated requests are rejected
    let resp = client
        .get(format!("{}/api/jobs", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // 2. Obtain token
    let auth_payload = serde_json::json!({
        "secret": "secret123"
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

    // 3. Use token to access jobs
    let resp = client
        .get(format!("{}/api/jobs", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let magnet = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=test&tr=http%3A%2F%2Ftracker.com";

    // Request 1
    let resp = client
        .post(format!("{}/api/jobs", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .body(magnet)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    #[derive(serde::Deserialize)]
    struct JobResp {
        id: String,
    }
    let job_id = resp.json::<JobResp>().await.unwrap().id;

    // Request 2
    let magnet2 = "magnet:?xt=urn:btih:1111111111111111111111111111111111111111&dn=test2&tr=http%3A%2F%2Ftracker.com";
    let resp = client
        .post(format!("{}/api/jobs", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .body(magnet2)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    // Request 3 (Should be rate limited)
    let resp = client
        .post(format!("{}/api/jobs", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .body(magnet)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);

    // Cancel job
    let resp = client
        .delete(format!("{}/api/jobs/{}", base_url, job_id))
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Shutdown
    server.kill().unwrap();
    stub_socks.kill().unwrap();
}
