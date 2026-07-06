#!/usr/bin/env python3
"""Minimal stand-in for a SOCKS listener.

Accepts and immediately closes connections so the bridge's startup reachability check
(`can_connect`) passes offline. It is NOT a real proxy — any actual SOCKS handshake fails
fast — so it is only for booting the bridge in the offline browser-isolation test without a
live Tor/Arti egress. The layer-3 smoke test uses real Arti instead.
"""
import socket
import sys

host = sys.argv[1] if len(sys.argv) > 1 else "127.0.0.1"
port = int(sys.argv[2]) if len(sys.argv) > 2 else 19050

srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind((host, port))
srv.listen(64)
while True:
    try:
        conn, _ = srv.accept()
        conn.close()
    except Exception:
        break
