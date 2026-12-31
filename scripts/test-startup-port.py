"""Checks that Talon still starts when another program keeps taking its port (developer test, Windows).

Talon finds a free port, then starts its backend on it. Another program can take the port in between.
Usage: python scripts/test-startup-port.py [folder with Talon.exe]    Uses throwaway data only.
"""
import socket
import sys
import tempfile
import threading
import time
from pathlib import Path

import benchmark

PORT = 18787  # what a test copy tries first
done = threading.Event()


def take_and_release():
    while not done.wait(0.03):
        try:
            with socket.socket() as s:
                s.bind(("127.0.0.1", PORT))
                s.listen()
                time.sleep(0.03)
        except OSError:
            pass  # Talon has it


with tempfile.TemporaryDirectory(prefix="talon-port-", ignore_cleanup_errors=True) as work:
    work = Path(work)
    app = benchmark.stage(sys.argv[1] if len(sys.argv) > 1 else None, work)
    threading.Thread(target=take_and_release, daemon=True).start()
    ports = []
    try:
        for _ in range(25):
            with benchmark.Talon(app, work / "test") as talon:
                talon.connect()
                talon.page.wait("!!document.querySelector('#dbmHomeDashboard > div')")
                ports.append(talon.url.rsplit(":", 1)[1])
    finally:
        done.set()
print(f"All {len(ports)} starts worked. {sum(p != str(PORT) for p in ports)} had to use another port.")
