shadow-peer architecture.

Final Architecture

Public swarm plane:
  Shadow torrent peers
    -> Whonix/Tor -> VPN exit
    -> UDP trackers / DHT / BitTorrent peers

Private browser swarm:
  Browsers
    -> TURN-only WebRTC DataChannels
    -> verified piece exchange
    -> no public trackers, no UDP, no raw peer IP exposure

Coordinator:
  auth, signaling, torrent metadata, piece maps, job control

Browsers are peers in your private swarm, not the public BitTorrent swarm. Each browser can optionally be represented in the public swarm by a server-side shadow peer.

Core Rule

Never let browsers announce to public trackers. The public swarm only sees VPN/egress/shadow peers.

Implementation Plan

1. Coordinator
    - Rust axum/tokio service.
    - Handles magnet intake, auth, job state, WebRTC signaling, piece ownership maps.
    - Stores torrent metadata, piece hashes, file layout, client overlay IDs.
    - Does not perform public swarm traffic.

2. Shadow Peer Worker
    - Runs isolated torrent sessions.
    - Use libtorrent-rasterbar/qBittorrent first; custom libtorrent adapter later.
    - Each shadow peer has:
        - unique peer ID
        - isolated network namespace or VM
        - VPN-bound route
        - kill switch
        - dedicated cache directory

    - Advanced mode: one shadow peer per browser.
    - Practical mode: one or more shadow peers per torrent/job.

3. Network Chain
    - Performance profile:

   shadow peer -> P2P VPN -> public swarm
    - Harder privacy profile:

   shadow peer in Whonix -> Tor -> OpenVPN/TCP -> VPN exit -> public swarm

   The Whonix version is valid, but expect slow and fragile streaming behavior.

4. Private Browser Swarm
    - Use WebRTC RTCDataChannel.
    - Force relay-only ICE:

   new RTCPeerConnection({
     iceTransportPolicy: 'relay',
     iceServers: [{ urls: ['turns:turn.example.com:443?transport=tcp'], username, credential }]
   });
    - No public STUN.
    - Short-lived TURN credentials.
    - Browsers exchange only verified torrent pieces.

5. Piece Protocol
    - Browser messages:
        - bitfield
        - have
        - want
        - request(piece, offset, length)
        - block
        - cancel

    - Every received piece is hash-verified locally.
    - Store verified pieces in OPFS/IndexedDB.
    - Bad pieces ban/score the sender.

6. Playback
    - Start with HTTP range/HLS fallback.
    - Add MSE playback from verified browser pieces.
    - Remux/transcode server-side when files are not browser-friendly.
    - Do not assume arbitrary magnet video is playable as-is.

7. Security Hardening
    - Torrent workers cannot reach the internet except through VPN/Tor chain.
    - Browser overlay cannot access public tracker data.
    - TURN logs minimized.
    - ICE candidates scrubbed from logs.
    - Cache encrypted or ephemeral.
    - Per-job TTL cleanup.
    - Rate limits and auth required.

Main Pitfalls

- Whonix + Tor + VPN will be much slower than direct VPN egress.
- TURN-only WebRTC protects clients, but relay bandwidth becomes your cost.
- Per-client shadow peers are expensive and may look like duplicate swarm identities.
- Browser codec support will be a major source of failures.
- WebTransport is better for browser-server streaming, not browser-browser swarm behavior.
- Debugging ICE, TURN, piece scheduling, and torrent priority together will be nontrivial.

Recommended Build Order

1. One shadow peer downloads through VPN.
2. Browser streams from server via HTTP range.
3. Add verified piece cache in browser.
4. Add TURN-only WebRTC private piece exchange.
5. Add shadow-peer-per-job.
6. Add optional shadow-peer-per-browser.
7. Add Whonix/Tor->VPN profile as hardened mode.

Best final form:

Browsers = private verified-piece swarm
Shadow peers = public swarm representatives
VPN/Whonix = egress privacy boundary
Coordinator = control and signaling
