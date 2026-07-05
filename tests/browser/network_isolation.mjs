// Layer 2 — browser network-isolation check via the Chrome DevTools Protocol.
//
// Dependency-free: uses node's built-in `fetch` and global `WebSocket` (node >= 22).
// Drives the ShadowPeer player page, submits a magnet through the page's own client code,
// and asserts the *browser* only ever talks to the bridge's own origin — never to any
// public tracker, WebSocket tracker, or webseed host named inside the magnet. That is the
// "browsers never announce to the public swarm / never expose their IP" guarantee, checked
// at runtime rather than only at intake.
//
// Usage: node network_isolation.mjs <bridgeBaseUrl> <cdpPort> <magnet>

const [baseUrl, cdpPort, magnet] = process.argv.slice(2);
if (!baseUrl || !cdpPort || !magnet) {
  console.error("usage: node network_isolation.mjs <bridgeBaseUrl> <cdpPort> <magnet>");
  process.exit(2);
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// Watchdog: never hang the CI/orchestrator if CDP wedges.
const watchdog = setTimeout(() => {
  console.error("FAIL: timed out driving the browser");
  process.exit(3);
}, 25_000);

// Public-swarm hosts named inside the WebTorrent magnets; the browser must contact none.
const FORBIDDEN_HOSTS = [
  "webtorrent.io", "openwebtorrent.com", "btorrent.xyz", "fastcast.nz",
  "opentrackr.org", "coppersurfer.tk", "leechers-paradise.org", "empire-js.us",
  "explodie.org",
];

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

function connectCdp(wsUrl) {
  const ws = new WebSocket(wsUrl);
  let nextId = 1;
  const pending = new Map();
  const requestUrls = [];
  ws.addEventListener("message", (ev) => {
    const msg = JSON.parse(ev.data);
    if (msg.id && pending.has(msg.id)) {
      const { resolve, reject } = pending.get(msg.id);
      pending.delete(msg.id);
      msg.error ? reject(new Error(msg.error.message)) : resolve(msg.result);
    } else if (msg.method === "Network.requestWillBeSent") {
      requestUrls.push(msg.params.request.url);
    }
  });
  const ready = new Promise((res, rej) => {
    ws.addEventListener("open", res);
    ws.addEventListener("error", () => rej(new Error("CDP websocket error")));
  });
  const send = (method, params = {}) =>
    new Promise((resolve, reject) => {
      const id = nextId++;
      pending.set(id, { resolve, reject });
      ws.send(JSON.stringify({ id, method, params }));
    });
  return { ready, send, requestUrls, close: () => ws.close() };
}

const page = await findPageTarget();
const cdp = connectCdp(page.webSocketDebuggerUrl);
await cdp.ready;
await cdp.send("Network.enable");
await cdp.send("Page.enable");
await cdp.send("Page.navigate", { url: `${baseUrl}/` });
await sleep(1500); // initial document + subresource load

// Start a real job through the page's own submit handler.
await cdp.send("Runtime.evaluate", {
  expression: `(() => {
    document.querySelector('#magnet').value = ${JSON.stringify(magnet)};
    document.querySelector('#job-form').requestSubmit();
  })()`,
});
await sleep(3500); // capture POST /api/jobs + a couple of poll cycles

const origin = new URL(baseUrl).origin;
const captured = cdp.requestUrls;
const isLocalScheme = (u) => u.startsWith("data:") || u.startsWith("about:") || u.startsWith("blob:");
const external = captured.filter((u) => {
  if (isLocalScheme(u)) return false;
  try {
    return new URL(u).origin !== origin;
  } catch {
    return true;
  }
});
const forbidden = captured.filter((u) => FORBIDDEN_HOSTS.some((h) => u.includes(h)));
const hitApi = captured.some((u) => u.startsWith(`${origin}/api/jobs`));

console.log(`captured ${captured.length} browser request(s):`);
for (const u of captured) console.log("   ", u);

clearTimeout(watchdog);
cdp.close();

let failed = false;
if (external.length) {
  console.error("FAIL: browser made cross-origin request(s):", external);
  failed = true;
}
if (forbidden.length) {
  console.error("FAIL: browser contacted public-swarm host(s):", forbidden);
  failed = true;
}
if (!hitApi) {
  // Guards against a false pass where the client code never ran, so nothing was proven.
  console.error("FAIL: no /api/jobs request captured — the client path did not execute");
  failed = true;
}

if (failed) process.exit(1);
console.log("PASS: browser stayed on the bridge origin; zero public-swarm contact.");
process.exit(0);
