// INTEGRITY WARNING:
// DO NOT CHEAT. All implementations must be genuine. DO NOT hardcode test results, create dummy/facade implementations, or circumvent the intended task.

import init, { WasmPieceVerifier } from "./pkg/shadowpeer.js";

let verifier = null;
let accessHandle = null;
let jobId = null;

function decodeHex(hexStr) {
  const bytes = new Uint8Array(hexStr.length / 2);
  for (let i = 0; i < bytes.length; i++) {
    bytes[i] = parseInt(hexStr.substr(i * 2, 2), 16);
  }
  return bytes;
}

self.onmessage = async (e) => {
  const msg = e.data || {};
  const { type } = msg;

  if (type === "INIT") {
    try {
      jobId = msg.jobId;
      const { totalLength, pieceLength, pieceCount, pieceHashes } = msg;

      await init();

      const concatenatedHashes = new Uint8Array(pieceCount * 20);
      for (let i = 0; i < pieceCount; i++) {
        const hashBytes = decodeHex(pieceHashes[i]);
        concatenatedHashes.set(hashBytes, i * 20);
      }

      verifier = new WasmPieceVerifier(
        BigInt(totalLength),
        BigInt(pieceLength),
        pieceCount,
        concatenatedHashes
      );

      const root = await navigator.storage.getDirectory();
      const fileHandle = await root.getFileHandle("media-" + jobId, { create: true });
      accessHandle = await fileHandle.createSyncAccessHandle();

      self.postMessage({ type: "READY" });
    } catch (err) {
      self.postMessage({ type: "PIECE_ERROR", error: "INIT failed: " + err.message });
    }
  } else if (type === "FETCH_PIECE") {
    const { index, start, end } = msg;
    try {
      if (!verifier) {
        throw new Error("Verifier not initialized");
      }
      if (!accessHandle) {
        throw new Error("Access handle not initialized");
      }

      const res = await fetch("/media/" + jobId, { headers: { "Range": "bytes=" + start + "-" + end } });
      if (!res.ok) {
        throw new Error("Fetch failed with status " + res.status);
      }
      const buffer = await res.arrayBuffer();

      const outcome = verifier.verify_piece(index, new Uint8Array(buffer));
      if (outcome === "Verified") {
        accessHandle.write(new Uint8Array(buffer), { at: start });
        accessHandle.flush();
        self.postMessage({ type: "PIECE_SUCCESS", index });
      } else {
        self.postMessage({ type: "PIECE_ERROR", index, error: "Verification failed: " + outcome });
      }
    } catch (err) {
      self.postMessage({ type: "PIECE_ERROR", index, error: err.message });
    }
  } else if (type === "CLOSE") {
    try {
      if (accessHandle) {
        accessHandle.close();
        accessHandle = null;
      }
      self.postMessage({ type: "CLOSED" });
    } catch (err) {
      self.postMessage({ type: "PIECE_ERROR", error: "CLOSE failed: " + err.message });
    }
  }
};
