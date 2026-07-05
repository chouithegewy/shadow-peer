#!/usr/bin/env python3
"""Minimal stand-in for a SOCKS listener on 127.0.0.1:9050.

Accepts and immediately closes connections so the bridge's startup reachability check
(`can_connect`) passes offline. It is NOT a real proxy — any actual SOCKS handshake fails
fast — so it is only for booting the bridge in the offline browser-isolation test without a
live Tor/Arti egress. The layer-3 smoke test uses real Arti instead.
"""
import socket

srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", 9050))
srv.listen(64)
while True:
    try:
        conn, _ = srv.accept()
        conn.close()
    except Exception:
        break
