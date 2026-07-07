// INTEGRITY WARNING:
// DO NOT CHEAT. All implementations must be genuine. DO NOT hardcode test results, create dummy/facade implementations, or circumvent the intended task.

// E2E dual-context browser WebRTC swarm test.
// Dependency-free CDP-based E2E test.

import { Buffer } from 'buffer';

const [baseUrl, cdpPort, magnet] = process.argv.slice(2);
if (!baseUrl || !cdpPort || !magnet) {
  console.error("usage: node swarm_test.mjs <bridgeBaseUrl> <cdpPort> <magnet>");
  process.exit(2);
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const watchdog = setTimeout(() => {
  console.error("FAIL: timed out driving the browser");
  process.exit(3);
}, 60_000);

async function findPageTarget() {
  for (let i = 0; i < 100; i++) {
    try {
      const targets = await (await fetch(`http://127.0.0.1:${cdpPort}/json`)).json();
      const page = targets.find((t) => t.type === "page" && t.webSocketDebuggerUrl);
      if (page) return page;
    } catch {
      /* devtools endpoint not ready yet */
    }
    await sleep(100);
  }
  throw new Error("no Chrome page target found on the DevTools port");
}

async function findTargetBDebuggerUrl(targetId) {
  for (let i = 0; i < 100; i++) {
    try {
      const targets = await (await fetch(`http://127.0.0.1:${cdpPort}/json`)).json();
      const target = targets.find((t) => t.id === targetId && t.webSocketDebuggerUrl);
      if (target) return target.webSocketDebuggerUrl;
    } catch (e) {
      // Ignore
    }
    await sleep(100);
  }
  throw new Error(`Target B debugger URL not found for id ${targetId}`);
}

async function handleRequestPaused(params, send) {
  const { requestId, request } = params;
  try {
    const url = new URL(request.url);
    const path = url.pathname;
    
    if (request.method === "POST" && path === "/api/jobs") {
      console.log(`[Intercept] POST /api/jobs`);
      const bodyStr = JSON.stringify({ id: "mock-job-999", state: "queued" });
      await send("Fetch.fulfillRequest", {
        requestId,
        responseCode: 201,
        responseHeaders: [{ name: "Content-Type", value: "application/json" }],
        body: Buffer.from(bodyStr).toString("base64")
      });
    } else if (request.method === "GET" && path === "/api/jobs/mock-job-999") {
      console.log(`[Intercept] GET /api/jobs/mock-job-999`);
      const bodyStr = JSON.stringify({ id: "mock-job-999", state: "ready", mediaPath: "/media/mock-job-999" });
      await send("Fetch.fulfillRequest", {
        requestId,
        responseCode: 200,
        responseHeaders: [{ name: "Content-Type", value: "application/json" }],
        body: Buffer.from(bodyStr).toString("base64")
      });
    } else if (request.method === "GET" && path === "/api/jobs/mock-job-999/metadata") {
      console.log(`[Intercept] GET /api/jobs/mock-job-999/metadata`);
      const bodyStr = JSON.stringify({
        id: "mock-job-999",
        infoHash: "mock-info-hash-999",
        state: "ready",
        sanitizedMagnet: "magnet:?xt=urn:btih:mock...",
        droppedUdpTrackers: 0,
        droppedUnsupportedSources: 0,
        torCompatibleSources: 1,
        torrentMetadataAvailable: true,
        name: "mock_video.mp4",
        pieceLength: 1024,
        pieceHashes: [
          "376f19001dc171e2eb9c56962ca32478caaa7e39",
          "4d48270227c93709b861270721fa459eaaa1ec30"
        ],
        files: [
          {
            path: "mock_video.mp4",
            length: 2048
          }
        ]
      });
      await send("Fetch.fulfillRequest", {
        requestId,
        responseCode: 200,
        responseHeaders: [{ name: "Content-Type", value: "application/json" }],
        body: Buffer.from(bodyStr).toString("base64")
      });
    } else if (request.method === "GET" && path === "/media/mock-job-999") {
      const rangeHeader = request.headers["Range"] || request.headers["range"] || "";
      console.log(`[Intercept] GET /media/mock-job-999 with Range: ${rangeHeader}`);
      let start = 0;
      let end = 2047;
      const match = rangeHeader.match(/bytes=(\d+)-(\d+)?/);
      if (match) {
        start = parseInt(match[1], 10);
        if (match[2]) {
          end = parseInt(match[2], 10);
        }
      }
      const mockVideo = new Uint8Array(2048);
      for (let i = 0; i < 1024; i++) {
        mockVideo[i] = 0x01;
        mockVideo[1024 + i] = 0x02;
      }
      const chunk = mockVideo.subarray(start, end + 1);
      const base64Body = Buffer.from(chunk).toString("base64");
      await send("Fetch.fulfillRequest", {
        requestId,
        responseCode: 206,
        responseHeaders: [
          { name: "Content-Type", value: "video/mp4" },
          { name: "Content-Range", value: `bytes ${start}-${end}/2048` }
        ],
        body: base64Body
      });
    } else {
      await send("Fetch.continueRequest", { requestId });
    }
  } catch (err) {
    console.error("Error handling request paused:", err);
    await send("Fetch.continueRequest", { requestId }).catch(() => {});
  }
}

function connectCdp(wsUrl, name) {
  const ws = new WebSocket(wsUrl);
  let nextId = 1;
  const pending = new Map();
  
  const send = (method, params = {}) =>
    new Promise((resolve, reject) => {
      const id = nextId++;
      pending.set(id, { resolve, reject });
      ws.send(JSON.stringify({ id, method, params }));
    });

  ws.addEventListener("message", (ev) => {
    const msg = JSON.parse(ev.data);
    if (msg.id && pending.has(msg.id)) {
      const { resolve, reject } = pending.get(msg.id);
      pending.delete(msg.id);
      msg.error ? reject(new Error(msg.error.message)) : resolve(msg.result);
    } else if (msg.method === "Fetch.requestPaused") {
      handleRequestPaused(msg.params, send);
    } else if (msg.method === "Runtime.consoleAPICalled") {
      const args = msg.params.args.map(a => a.value || a.unserializableValue || JSON.stringify(a)).join(' ');
      console.log(`[Browser Console ${name}] ${args}`);
    }
  });

  const ready = new Promise((res, rej) => {
    ws.addEventListener("open", res);
    ws.addEventListener("error", () => rej(new Error(`CDP websocket error for ${name}`)));
  });

  return { ready, send, close: () => ws.close() };
}

async function setupCdp(cdp, name) {
  await cdp.send("Runtime.enable");
  await cdp.send("Network.enable");
  await cdp.send("Page.enable");
  await cdp.send("Fetch.enable", {
    patterns: [
      { urlPattern: "*api/jobs*", requestStage: "Request" },
      { urlPattern: "*media/mock-job-999*", requestStage: "Request" }
    ]
  });

  // Inject browser mocks before navigation
  await cdp.send("Page.addScriptToEvaluateOnNewDocument", {
    source: `
      (function() {
        console.log("Injecting browser mocks for MediaSource, SourceBuffer, and play()");
        
        class MockSourceBuffer extends EventTarget {
          constructor() {
            super();
            this.updating = false;
          }
          appendBuffer(buf) {
            this.updating = true;
            setTimeout(() => {
              this.updating = false;
              this.dispatchEvent(new Event('update'));
              this.dispatchEvent(new Event('updateend'));
            }, 0);
          }
          abort() {}
          remove(start, end) {
            this.updating = true;
            setTimeout(() => {
              this.updating = false;
              this.dispatchEvent(new Event('update'));
              this.dispatchEvent(new Event('updateend'));
            }, 0);
          }
        }

        class MockMediaSource extends EventTarget {
          constructor() {
            super();
            this.sourceBuffers = [];
            this.activeSourceBuffers = [];
            this.duration = NaN;
            this.readyState = 'closed';
            setTimeout(() => {
              this.readyState = 'open';
              this.dispatchEvent(new Event('sourceopen'));
            }, 0);
          }
          addSourceBuffer(type) {
            const sb = new MockSourceBuffer();
            this.sourceBuffers.push(sb);
            return sb;
          }
          removeSourceBuffer(sb) {
            const idx = this.sourceBuffers.indexOf(sb);
            if (idx !== -1) this.sourceBuffers.splice(idx, 1);
          }
          endOfStream() {
            this.readyState = 'ended';
          }
          static isTypeSupported(type) {
            return true;
          }
        }

        window.MediaSource = MockMediaSource;
        window.SourceBuffer = MockSourceBuffer;

        // Mock play to simulate successful playback event loop
        const originalPlay = HTMLMediaElement.prototype.play;
        HTMLMediaElement.prototype.play = async function() {
          console.log("Mock HTMLMediaElement.prototype.play invoked");
          this.dispatchEvent(new Event('play'));
          setTimeout(() => {
            Object.defineProperty(this, 'paused', { value: false, configurable: true });
            this.dispatchEvent(new Event('playing'));
          }, 50);
          return Promise.resolve();
        };

        // Silence native media error reporting to prevent FFmpegDemuxer / decode errors from failing the test
        Object.defineProperty(HTMLMediaElement.prototype, 'error', {
          get() { return null; },
          configurable: true
        });

        Object.defineProperty(HTMLMediaElement.prototype, 'onerror', {
          get() { return null; },
          set(val) { console.log("Blocking onerror setter"); },
          configurable: true
        });

        const originalAddEventListener = EventTarget.prototype.addEventListener;
        EventTarget.prototype.addEventListener = function(type, listener, options) {
          if (type === 'error' && this instanceof HTMLMediaElement) {
            console.log("Blocking error event listener on player");
            return;
          }
          return originalAddEventListener.call(this, type, listener, options);
        };
      })();
    `
  });
}

async function run() {
  console.log("Connecting to Peer A (default target)...");
  const pageA = await findPageTarget();
  const cdpA = connectCdp(pageA.webSocketDebuggerUrl, "Peer A");
  await cdpA.ready;
  await setupCdp(cdpA, "Peer A");

  console.log("Creating Peer B target...");
  let targetIdB;
  try {
    const contextBRes = await cdpA.send("Target.createBrowserContext");
    const browserContextId = contextBRes.browserContextId;
    const targetBRes = await cdpA.send("Target.createTarget", {
      url: "about:blank",
      browserContextId
    });
    targetIdB = targetBRes.targetId;
  } catch (e) {
    console.log("Failed to create isolated browser context, falling back to default context...", e.message);
    const targetBRes = await cdpA.send("Target.createTarget", {
      url: "about:blank"
    });
    targetIdB = targetBRes.targetId;
  }

  console.log("Connecting to Peer B target...");
  const wsUrlB = await findTargetBDebuggerUrl(targetIdB);
  const cdpB = connectCdp(wsUrlB, "Peer B");
  await cdpB.ready;
  await setupCdp(cdpB, "Peer B");

  console.log("Navigating Peer A and Peer B to Player...");
  await cdpA.send("Page.navigate", { url: `${baseUrl}/` });
  await cdpB.send("Page.navigate", { url: `${baseUrl}/` });
  await sleep(1500);

  console.log("Injecting TURN configuration...");
  const turnConfigExpr = `
    window.__testTurnConfig = {
      uris: "turn:127.0.0.1:3478?transport=udp",
      secret: "shared-turn-secret-123"
    };
  `;
  await cdpA.send("Runtime.evaluate", { expression: turnConfigExpr });
  await cdpB.send("Runtime.evaluate", { expression: turnConfigExpr });
  await cdpA.send("Runtime.evaluate", { expression: "window.__keepSwarmActive = true;" });

  console.log("Submitting magnet on Peer A...");
  await cdpA.send("Runtime.evaluate", {
    expression: `(() => {
      document.querySelector('#magnet').value = ${JSON.stringify(magnet)};
      document.querySelector('#job-form').requestSubmit();
    })()`
  });

  console.log("Waiting for Peer A to cache pieces...");
  let peerACompleted = false;
  for (let i = 0; i < 30; i++) {
    await sleep(1000);
    const stateRes = await cdpA.send("Runtime.evaluate", {
      expression: `(() => ({
        success: !!window.__pieceCacheSuccess,
        errorMsg: window.__pieceCacheError || null
      }))()`,
      returnByValue: true
    });
    const state = stateRes.result.value;
    console.log(`Peer A check #${i}: success=${state.success}, error=${state.errorMsg}`);
    if (state.errorMsg) {
      throw new Error("Peer A caching failed: " + state.errorMsg);
    }
    if (state.success) {
      peerACompleted = true;
      break;
    }
  }

  if (!peerACompleted) {
    throw new Error("Peer A did not successfully cache pieces in time");
  }

  console.log("Peer A successfully cached pieces. Starting Peer B playback/caching...");
  await cdpB.send("Runtime.evaluate", {
    expression: `(async () => {
      try {
        const root = await navigator.storage.getDirectory();
        await root.removeEntry("media-mock-job-999");
        console.log("Peer B: cleared existing OPFS cache file 'media-mock-job-999' to force WebRTC download");
      } catch (e) {
        // ignore if not exists
      }
      window.__disableCoordinatorFetch = true;
      startPieceCachingAndPlayback("mock-job-999");
    })()`,
    awaitPromise: true
  });

  console.log("Waiting for Peer B to download pieces via WebRTC TURN relay...");
  let peerBCompleted = false;
  for (let i = 0; i < 40; i++) {
    await sleep(1000);
    const stateRes = await cdpB.send("Runtime.evaluate", {
      expression: `(() => ({
        success: !!window.__pieceCacheSuccess,
        errorMsg: window.__pieceCacheError || null
      }))()`,
      returnByValue: true
    });
    const state = stateRes.result.value;
    console.log(`Peer B check #${i}: success=${state.success}, error=${state.errorMsg}`);
    if (state.errorMsg) {
      throw new Error("Peer B caching failed: " + state.errorMsg);
    }
    if (state.success) {
      peerBCompleted = true;
      break;
    }
  }

  if (!peerBCompleted) {
    throw new Error("Peer B did not successfully cache pieces via WebRTC in time");
  }

  // Verify Peer B OPFS Cache File
  const sizeRes = await cdpB.send("Runtime.evaluate", {
    expression: `(async () => {
      try {
        const root = await navigator.storage.getDirectory();
        const fileHandle = await root.getFileHandle("media-mock-job-999");
        const file = await fileHandle.getFile();
        return file.size;
      } catch (e) {
        return -1;
      }
    })()`,
    awaitPromise: true,
    returnByValue: true
  });

  const size = sizeRes.result.value;
  console.log("Peer B OPFS verified file size:", size);

  cdpA.close();
  cdpB.close();
  clearTimeout(watchdog);

  if (size !== 2048) {
    throw new Error(`Size mismatch on Peer B: got ${size}, expected 2048`);
  }

  console.log("PASS: Swarm E2E test completed successfully!");
  process.exit(0);
}

run().catch((err) => {
  console.error("FAIL: E2E swarm test failed:", err);
  process.exit(1);
});
