"""Measure how fast Talon is and how much memory and CPU it uses (developer tool, Windows only).

Runs the real Talon.exe with throwaway data, browser files and port, on a hidden desktop. It never
touches your own databases, and can run while you use Talon. Needs Python 3.9+ and nothing else.

    python scripts/benchmark.py                       # the release builds in this repo
    python scripts/benchmark.py --app dist/Talon-v0.1.4-dev-windows-x64
    python scripts/benchmark.py --label "after tree rewrite"

It keeps the copy it measured last, and measures that again side by side with the new one. Whatever
else the PC is doing then slows both alike. Results are saved in dist/benchmarks.
"""
import argparse
import base64
import ctypes as C
import ctypes.wintypes as W
import json
import os
import platform
import random
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.parse
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
RESULTS = REPO / "dist" / "benchmarks"
GAMES = 3000

# name: (label, unit, smallest change worth reporting)
METRICS = {
    "window_ms": ("Window appears", "ms", 40),
    "first_paint_ms": ("Page first drawn", "ms", 40),
    "main_paint_ms": ("Home page drawn", "ms", 40),
    "first_run_ms": ("Home page drawn, first ever start", "ms", 150),
    "open_board_ms": ("Open a board", "ms", 10),
    "step_ms": ("Step one move (typical)", "ms", 1),
    "step_p95_ms": ("Step one move (slow case)", "ms", 3),
    "list_games_ms": ("List a 3,000-game file", "ms", 3),
    "db_lookup_ms": ("Opening lookup, small database", "ms", 1),
    "memory_mb": ("Memory while idle, everything", "MB", 10),
    "memory_talon_mb": ("  of which Talon's own programs", "MB", 2),
    "idle_cpu_pct": ("CPU while idle (100 = one core)", "%", 1),
    "close_ms": ("Close completely", "ms", 100),
    "size_mb": ("Programs and web files on disk", "MB", 0.3),
}

k32 = C.WinDLL("kernel32", use_last_error=True)
u32 = C.WinDLL("user32", use_last_error=True)
psapi = C.WinDLL("psapi", use_last_error=True)


class STARTUPINFO(C.Structure):
    _fields_ = [("cb", W.DWORD), ("r1", W.LPWSTR), ("desktop", W.LPWSTR), ("title", W.LPWSTR),
                ("n", W.DWORD * 8), ("show", W.WORD), ("cb2", W.WORD), ("r2", C.c_void_p),
                ("h", W.HANDLE * 3)]


class PROCESS_INFORMATION(C.Structure):
    _fields_ = [("process", W.HANDLE), ("thread", W.HANDLE), ("pid", W.DWORD), ("tid", W.DWORD)]


class JOB_LIMITS(C.Structure):
    _fields_ = [("t", C.c_int64 * 2), ("flags", W.DWORD), ("ws", C.c_size_t * 2), ("active", W.DWORD),
                ("affinity", C.c_size_t), ("prio", W.DWORD * 2), ("io", C.c_uint64 * 6),
                ("mem", C.c_size_t * 4)]


class JOB_ACCOUNTING(C.Structure):
    _fields_ = [("user", C.c_int64), ("kernel", C.c_int64), ("period", C.c_int64 * 2),
                ("counts", W.DWORD * 4)]


class JOB_PIDS(C.Structure):
    _fields_ = [("assigned", W.DWORD), ("count", W.DWORD), ("pids", C.c_size_t * 256)]


class MEMORY(C.Structure):  # PROCESS_MEMORY_COUNTERS_EX2
    _fields_ = [("cb", W.DWORD), ("faults", W.DWORD), ("n", C.c_size_t * 9),
                ("private_ws", C.c_size_t), ("shared", C.c_uint64)]


for fn, res, args in [
    (k32.CreateJobObjectW, W.HANDLE, [C.c_void_p, W.LPCWSTR]),
    (k32.SetInformationJobObject, W.BOOL, [W.HANDLE, C.c_int, C.c_void_p, W.DWORD]),
    (k32.QueryInformationJobObject, W.BOOL, [W.HANDLE, C.c_int, C.c_void_p, W.DWORD, C.c_void_p]),
    (k32.AssignProcessToJobObject, W.BOOL, [W.HANDLE, W.HANDLE]),
    (k32.CreateProcessW, W.BOOL, [W.LPCWSTR, W.LPWSTR, C.c_void_p, C.c_void_p, W.BOOL, W.DWORD,
                                  C.c_void_p, W.LPCWSTR, C.c_void_p, C.c_void_p]),
    (k32.ResumeThread, W.DWORD, [W.HANDLE]),
    (k32.OpenProcess, W.HANDLE, [W.DWORD, W.BOOL, W.DWORD]),
    (k32.CloseHandle, W.BOOL, [W.HANDLE]),
    (k32.WaitForSingleObject, W.DWORD, [W.HANDLE, W.DWORD]),
    (k32.QueryFullProcessImageNameW, W.BOOL, [W.HANDLE, W.DWORD, W.LPWSTR, C.c_void_p]),
    (psapi.GetProcessMemoryInfo, W.BOOL, [W.HANDLE, C.c_void_p, W.DWORD]),
    (u32.CreateDesktopW, W.HANDLE, [W.LPCWSTR, C.c_void_p, C.c_void_p, W.DWORD, W.DWORD, C.c_void_p]),
    (u32.CloseDesktop, W.BOOL, [W.HANDLE]),
    (u32.GetWindowThreadProcessId, W.DWORD, [W.HWND, C.c_void_p]),
    (u32.GetWindowTextW, C.c_int, [W.HWND, W.LPWSTR, C.c_int]),
    (u32.GetClassNameW, C.c_int, [W.HWND, W.LPWSTR, C.c_int]),
    (u32.IsWindowVisible, W.BOOL, [W.HWND]),
    (u32.SendMessageTimeoutW, C.c_ssize_t, [W.HWND, W.UINT, C.c_size_t, C.c_void_p, W.UINT, W.UINT, C.c_void_p]),
    (u32.PostMessageW, W.BOOL, [W.HWND, W.UINT, C.c_size_t, C.c_ssize_t]),
]:
    fn.restype, fn.argtypes = res, args
ENUM = C.WINFUNCTYPE(W.BOOL, W.HWND, W.LPARAM)
u32.EnumDesktopWindows.argtypes = [W.HANDLE, ENUM, W.LPARAM]
u32.EnumChildWindows.argtypes = [W.HWND, ENUM, W.LPARAM]


def check(ok, what):
    if not ok:
        raise C.WinError(C.get_last_error(), what)
    return ok


def free_port():
    # Below the range Windows hands out by itself, so nothing takes it before Talon's page does.
    while True:
        port = random.randrange(20000, 40000)
        with socket.socket() as s:
            try:
                s.bind(("127.0.0.1", port))
                return port
            except OSError:
                pass


def get_json(url, timeout=5):
    with urllib.request.urlopen(url, timeout=timeout) as r:
        return json.load(r)


class Page:
    """The few DevTools calls needed here, over a minimal WebSocket client."""

    def __init__(self, url):
        u = urllib.parse.urlparse(url)
        self.sock = socket.create_connection((u.hostname, u.port), timeout=20)
        key = base64.b64encode(os.urandom(16)).decode()
        self.sock.sendall((f"GET {u.path} HTTP/1.1\r\nHost: {u.netloc}\r\nUpgrade: websocket\r\n"
                           f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n"
                           "Sec-WebSocket-Version: 13\r\n\r\n").encode())
        self.file = self.sock.makefile("rb")
        if b" 101 " not in self.file.readline():
            raise RuntimeError("Could not connect to Talon's page")
        while self.file.readline().strip():
            pass
        self.id = 0

    def _send(self, text):
        data, mask = text.encode(), os.urandom(4)
        n = len(data)
        head = bytes([0x81])
        head += bytes([0x80 | n]) if n < 126 else (
            bytes([0xFE]) + n.to_bytes(2, "big") if n < 65536 else bytes([0xFF]) + n.to_bytes(8, "big"))
        self.sock.sendall(head + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(data)))

    def _recv(self):
        out = b""
        while True:
            a, b = self.file.read(2)
            n = b & 127
            if n > 125:
                n = int.from_bytes(self.file.read(2 if n == 126 else 8), "big")
            data = self.file.read(n)
            if a & 15 in (0, 1):
                out += data
                if a & 128:
                    return json.loads(out)
            elif a & 15 == 8:
                raise RuntimeError("Talon's page closed")

    def call(self, method, **params):
        self.id += 1
        self._send(json.dumps({"id": self.id, "method": method, "params": params}))
        while True:
            m = self._recv()
            if m.get("id") == self.id:
                if "error" in m:
                    raise RuntimeError(f"{method}: {m['error']['message']}")
                return m["result"]

    def js(self, code):
        r = self.call("Runtime.evaluate", expression=code, awaitPromise=True, returnByValue=True)
        if "exceptionDetails" in r:
            e = r["exceptionDetails"]
            raise RuntimeError(e.get("exception", {}).get("description") or e["text"])
        return r["result"].get("value")

    def wait(self, code, timeout=10):
        end = time.time() + timeout
        while time.time() < end:
            value = self.js(code)
            if value:
                return value
            time.sleep(0.01)
        raise TimeoutError(f"Talon never reached: {code}")

    def click_square(self, square):
        x, y = self.js(f"(()=>{{const r=document.querySelector('#board .square[data-square={square}]')"
                       ".getBoundingClientRect();return [r.x+r.width/2,r.y+r.height/2]})()")
        self.call("Input.dispatchMouseEvent", type="mouseMoved", x=x, y=y)
        for kind in ("mousePressed", "mouseReleased"):
            self.call("Input.dispatchMouseEvent", type=kind, x=x, y=y, button="left", clickCount=1)


class Talon:
    """One running copy, on a desktop nobody sees. Leaving the block ends everything it started."""

    def __init__(self, app, work, extra_env=None):
        self.app, self.work = Path(app), Path(work)
        self.debug_port = free_port()
        keep = {k: v for k, v in os.environ.items()
                if not k.upper().startswith(("TALON_", "VAST_", "STOCKFISH", "LC0", "MYWORK", "CHESS_CLOUD",
                                             "BRIDGE_", "WEBVIEW2_", "CONTAINER_ID"))}
        keep.update(
            TALON_TEST_DIR=str(self.work), TALON_DATA_DIR=str(self.work / "data"),
            LOCALAPPDATA=str(self.work / "local"),
            WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=
            f"--remote-debugging-port={self.debug_port} --disable-features=CalculateNativeWinOcclusion",
            **(extra_env or {}))
        self.env = C.create_unicode_buffer("".join(f"{k}={v}\0" for k, v in sorted(keep.items())) + "\0")

    def __enter__(self):
        self.page = None
        self.job = self.desktop = self.process = None
        try:
            name = f"TalonBenchmark{os.getpid()}"
            self.desktop = check(u32.CreateDesktopW(name, None, None, 0, 0x10000000, None), "hidden desktop")
            self.job = check(k32.CreateJobObjectW(None, None), "job")
            limits = JOB_LIMITS(flags=0x2000)  # end every process in the job when this script ends
            check(k32.SetInformationJobObject(self.job, 9, C.byref(limits), C.sizeof(limits)), "job limits")
            si, pi = STARTUPINFO(desktop=name), PROCESS_INFORMATION()
            si.cb = C.sizeof(si)
            exe = str(self.app / "Talon.exe")
            self.started = time.time()
            # Suspended until it is in the job, with a Unicode environment.
            check(k32.CreateProcessW(exe, None, None, None, False, 0x4 | 0x400, self.env, str(self.app),
                                     C.byref(si), C.byref(pi)), exe)
            self.process, self.pid = pi.process, pi.pid
            check(k32.AssignProcessToJobObject(self.job, pi.process), "job")
            k32.ResumeThread(pi.thread)
            k32.CloseHandle(pi.thread)
            return self
        except BaseException:
            self.__exit__()
            raise

    def __exit__(self, *_):
        if self.page:
            self.page.sock.close()
        if self.job:
            # Wait for the browser processes too. A Talon started while they end can hang.
            k32.TerminateJobObject(self.job, 1)
            deadline = time.time() + 10
            while self.pids() and time.time() < deadline:
                time.sleep(0.02)
            k32.CloseHandle(self.job)
        if self.process:
            k32.WaitForSingleObject(self.process, 5000)
            k32.CloseHandle(self.process)
        if self.desktop:
            u32.CloseDesktop(self.desktop)

    def windows(self):
        found = []

        def visit(hwnd, _):
            if u32.IsWindowVisible(hwnd):
                pid, title, cls = W.DWORD(), C.create_unicode_buffer(200), C.create_unicode_buffer(200)
                u32.GetWindowThreadProcessId(hwnd, C.byref(pid))
                u32.GetWindowTextW(hwnd, title, 200)
                u32.GetClassNameW(hwnd, cls, 200)
                found.append((hwnd, pid.value, title.value, cls.value))
            return True

        u32.EnumDesktopWindows(self.desktop, ENUM(visit), 0)
        return found

    def error_message(self):
        """The text of an error box Talon is showing, if any."""
        for hwnd, pid, title, cls in self.windows():
            if pid == self.pid and cls == "#32770":
                parts = [title]

                def visit(child, _):
                    text = C.create_unicode_buffer(1000)
                    u32.SendMessageTimeoutW(child, 0xD, 1000, text, 2, 500, None)
                    parts.append(text.value)
                    return True

                u32.EnumChildWindows(hwnd, ENUM(visit), 0)
                return " | ".join(p for p in parts if p)
        return None

    def main_window(self):
        return next((w[0] for w in self.windows() if w[1] in self.pids() and w[2].startswith("Talon")), None)

    def connect(self, timeout=30):
        """Waits for the window and the page. Returns when the window appeared, in ms."""
        shown = target = None
        while time.time() < self.started + timeout:
            # Talon can start itself again if its browser processes die. The new copy is in the job too.
            if not self.pids():
                raise RuntimeError("Talon closed while starting")
            if error := self.error_message():
                raise RuntimeError(f"Talon showed an error: {error}")
            if not shown and self.main_window():
                shown = (time.time() - self.started) * 1000
            if shown and not target:
                try:
                    target = next((t for t in get_json(f"http://127.0.0.1:{self.debug_port}/json/list", 1)
                                   if t["type"] == "page" and t["url"].startswith("http://127.0.0.1")), None)
                except OSError:
                    pass
            if target:
                self.url = target["url"].rstrip("/")
                self.page = Page(target["webSocketDebuggerUrl"])
                return shown
            time.sleep(0.005)
        try:
            pages = [t["url"] for t in get_json(f"http://127.0.0.1:{self.debug_port}/json/list", 2)]
        except OSError as e:
            pages = e
        raise TimeoutError(f"Talon did not start. Windows: {[w[2:] for w in self.windows()]}. Pages: {pages}")

    def pids(self):
        info = JOB_PIDS()
        k32.QueryInformationJobObject(self.job, 3, C.byref(info), C.sizeof(info), None)
        return list(info.pids[:info.count])

    def cpu_seconds(self):
        info = JOB_ACCOUNTING()
        check(k32.QueryInformationJobObject(self.job, 1, C.byref(info), C.sizeof(info), None), "cpu")
        return (info.user + info.kernel) / 1e7

    def memory(self):
        """Private memory in MB, as Task Manager counts it: (everything, Talon's own programs)."""
        total = own = 0
        for pid in self.pids():
            h = k32.OpenProcess(0x1000, False, pid)
            if not h:
                continue
            m, path, n = MEMORY(), C.create_unicode_buffer(600), W.DWORD(600)
            m.cb = C.sizeof(m)
            check(psapi.GetProcessMemoryInfo(h, C.byref(m), m.cb), "memory (needs Windows 10 22H2 or newer)")
            k32.QueryFullProcessImageNameW(h, 0, path, C.byref(n))
            k32.CloseHandle(h)
            total += m.private_ws
            if Path(path.value).parent == self.app:
                own += m.private_ws
        return total / 1e6, own / 1e6

    def close(self):
        """Closes the window as a person would. Returns how long everything took to end, in ms."""
        t = time.time()
        check(u32.PostMessageW(self.main_window(), 0x10, 0, 0), "close")
        while self.pids():
            if time.time() > t + 20:
                raise TimeoutError("Talon did not close within 20 seconds")
            time.sleep(0.01)
        return (time.time() - t) * 1000


LINES = [
    "e4 e5 Nf3 Nc6 Bb5 a6 Ba4 Nf6 O-O Be7 Re1 b5 Bb3 d6 c3 O-O h3 Nb8 d4 Nbd7",
    "e4 c5 Nf3 d6 d4 cxd4 Nxd4 Nf6 Nc3 a6 Be2 e5 Nb3 Be7 O-O O-O Be3 Be6",
    "d4 d5 c4 e6 Nc3 Nf6 Bg5 Be7 e3 O-O Nf3 h6 Bh4 b6 cxd5 Nxd5 Bxe7 Qxe7",
    "d4 Nf6 c4 g6 Nc3 Bg7 e4 d6 Nf3 O-O Be2 e5 O-O Nc6 d5 Ne7",
    "e4 e6 d4 d5 Nc3 Nf6 Bg5 Be7 e5 Nfd7 Bxe7 Qxe7 f4 O-O Nf3 c5",
    "e4 c6 d4 d5 Nc3 dxe4 Nxe4 Bf5 Ng3 Bg6 h4 h6 Nf3 Nd7 h5 Bh7",
    "c4 e5 Nc3 Nf6 Nf3 Nc6 g3 d5 cxd5 Nxd5 Bg2 Nb6 O-O Be7",
]
BOARD_MOVES = "e2e4 e7e5 g1f3 b8c6 f1b5 a7a6 b5a4 g8f6 d2d3 d7d6".split()
START = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1"
AFTER_E4 = "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq - 0 1"


def made_up_games(count):
    out = []
    for i in range(count):
        moves = LINES[i % len(LINES)].split()
        text = " ".join(f"{n // 2 + 1}. {m}" if n % 2 == 0 else m for n, m in enumerate(moves))
        result = ("1-0", "0-1", "1/2-1/2")[i % 3]
        out.append(f'[Event "Benchmark {i % 40}"]\n[Site "Test"]\n[Date "{2000 + i % 25}.{i % 12 + 1:02}.01"]\n'
                   f'[Round "{i}"]\n[White "White{i % 700}, A"]\n[Black "Black{i % 900}, B"]\n'
                   f'[Result "{result}"]\n[WhiteElo "{2400 + i % 300}"]\n[BlackElo "{2400 + i % 250}"]\n\n'
                   f"{text} {result}\n")
    return "\n".join(out)


def stage(app, work):
    """Copies the programs, so a build running meanwhile cannot change them."""
    out = work / "app"
    out.mkdir()
    if app:
        source = Path(app).resolve()
        files = {n: source / n for n in ("Talon.exe", "chess-cloud-bridge.exe", "chess-cloud-cli.exe")}
        web = source / "web"
    else:
        files = {"Talon.exe": REPO / "crates/chess-cloud-desktop/target/release/chess-cloud.exe",
                 "chess-cloud-bridge.exe": REPO / "target/release/chess-cloud-bridge.exe",
                 "chess-cloud-cli.exe": REPO / "target/release/chess-cloud.exe"}
        web = REPO / "web"
    for name, path in files.items():
        if not path.is_file():
            sys.exit(f"Missing {path}. Build the release programs first, or pass --app.")
        shutil.copy2(path, out / name)
    shutil.copytree(web, out / "web")
    return out


def measure_start(app, work):
    with Talon(app, work) as t:
        window = t.connect()
        paints = t.page.wait("""new Promise(done => {
            const fcp = performance.getEntriesByName('first-contentful-paint')[0];
            const ready = document.querySelector('#dbmHomeDashboard > div');
            if (!fcp || !ready) return done(null);
            new PerformanceObserver(l => done([fcp, l.getEntries().at(-1)]
                .map(e => performance.timeOrigin + e.startTime)))
              .observe({ type: 'largest-contentful-paint', buffered: true });
            setTimeout(() => done(null), 500);
        })""")
        first, main = (p - t.started * 1000 for p in paints)
        return {"window_ms": window, "first_paint_ms": first, "main_paint_ms": main}, t.close()


def measure_use(app, work):
    out = {}
    with Talon(app, work) as t:
        t.connect()
        p = t.page
        p.wait("!!document.querySelector('#dbmHomeDashboard > div')")
        time.sleep(3)  # let startup work finish
        cpu, begin = t.cpu_seconds(), time.time()
        time.sleep(3)
        out["idle_cpu_pct"] = (t.cpu_seconds() - cpu) / (time.time() - begin) * 100
        out["memory_mb"], out["memory_talon_mb"] = t.memory()

        fetch = """(async () => { const all = [];
            for (let i = 0; i < 9; i++) { const t = performance.now();
              for (const u of %s) { const r = await fetch(u); if (!r.ok) throw Error(r.status + ' ' + u);
                await r.arrayBuffer(); }
              all.push((performance.now() - t) / %d); }
            return all })()"""
        out["list_games_ms"] = statistics.median(p.js(fetch % (json.dumps(
            ["/api/mywork/games?path=bench.pgn"]), 1)))
        # Categories are left out, so games from any version's classifier are found.
        urls = ["/api/db/lookup?" + urllib.parse.urlencode({"fen": f, "limit": 50}) for f in (START, AFTER_E4)]
        out["db_lookup_ms"] = statistics.median(p.js(fetch % (json.dumps(urls), len(urls))))

        out["open_board_ms"] = p.js("""new Promise(done => { const t = performance.now();
            document.getElementById('dbmOpenBoardBtn').click();
            requestAnimationFrame(() => requestAnimationFrame(() => done(performance.now() - t))) })""")
        p.wait("document.querySelectorAll('#board .square').length === 64")
        time.sleep(0.5)
        for move in BOARD_MOVES:
            p.click_square(move[:2])
            p.click_square(move[2:])
        p.wait("!!document.querySelector('#board .square[data-square=d6]')")
        # Time spent on script and layout per key press, without waiting for the screen to refresh.
        steps = p.js("""(async () => { const all = [];
            document.activeElement?.blur();
            for (let round = 0; round < 6; round++) for (const key of ['ArrowLeft', 'ArrowRight'])
              for (let i = 0; i < %d; i++) {
                const before = document.getElementById('board').innerHTML, t = performance.now();
                document.body.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
                document.body.offsetHeight;
                const ms = performance.now() - t;
                await new Promise(r => requestAnimationFrame(() => setTimeout(r)));
                if (document.getElementById('board').innerHTML === before) throw Error('A move was not shown');
                all.push(ms);
              }
            return all })()""" % len(BOARD_MOVES))
        out["step_ms"] = statistics.median(steps)
        out["step_p95_ms"] = sorted(steps)[int(len(steps) * 0.95)]
    return out


def prepare(app, work, allow_old):
    """Stages a copy and makes its library. Returns a function that adds one round of measurements."""
    work.mkdir()
    app = stage(app, work)
    if not allow_old and b"TALON_TEST_DIR" not in (app / "Talon.exe").read_bytes():
        sys.exit("This Talon cannot keep its test data and port separate, so it could disturb a Talon you "
                 "have open. Close Talon and pass --allow-old to measure it anyway.")
    library = work / "library"
    games = library / "data" / "MyWork" / "bench.pgn"
    games.parent.mkdir(parents=True)
    games.write_text(made_up_games(GAMES), encoding="utf-8")
    made = subprocess.run([app / "chess-cloud-cli.exe", "db", "import-pgn", games, "--out", library / "data/db"],
                          capture_output=True, text=True)
    if made.returncode or not (library / "data/db/meta.json").is_file():
        sys.exit("Could not make the test database:\n" + made.stdout + made.stderr)
    size = sum(f.stat().st_size for f in app.rglob("*") if f.is_file()) / 1e6
    values = {k: [] for k in METRICS}
    values["size_mb"].append(size)

    def measure(kind, number):
        if kind == "first":
            values["first_run_ms"].append(measure_start(app, work / f"empty{number}")[0]["main_paint_ms"])
        elif kind == "warm-up":  # fills the browser cache; not counted
            measure_start(app, library)
        elif kind == "start":
            start, close = measure_start(app, library)
            for k, v in {**start, "close_ms": close}.items():
                values[k].append(v)
        else:
            for k, v in measure_use(app, library).items():
                values[k].append(v)
    return app, values, measure


def changed(key, now, was):
    """True if nearly every new value lies on the same side of the old ones, by enough to matter."""
    a, b = statistics.median(now), statistics.median(was)
    same_way = sum((x > y) == (a > b) for x in now for y in was) / (len(now) * len(was))
    return abs(a - b) >= max(METRICS[key][2], b * 0.05) and same_way >= 0.9


def report(now, was, before_label):
    print(f"\n{'':37}{'now':>10}" + (f"{'before':>11}{'change':>11}" if was else ""))
    for key, (label, unit, _) in METRICS.items():
        value = statistics.median(now[key])
        line = f"{label:37}{value:>7.1f} {unit:2}"
        if was:
            old = statistics.median(was[key])
            line += f"{old:>8.1f} {unit:2}{value - old:>+11.1f}"
            if changed(key, now[key], was[key]):
                line += "  slower or bigger" if value > old else "  better"
        print(line)
    if was:
        print(f"\nBefore: {before_label}. Only changes larger than normal variation are named.")


def main():
    if sys.platform != "win32":
        sys.exit("This benchmark runs only on Windows.")
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--app", help="folder with Talon.exe (default: this repo's release builds)")
    ap.add_argument("--against", help="folder to compare with (default: the copy measured last)")
    ap.add_argument("--label", help="name for this copy")
    ap.add_argument("--rounds", type=int, default=5, help="starts to measure (default 5)")
    ap.add_argument("--allow-old", action="store_true", help=argparse.SUPPRESS)
    args = ap.parse_args()

    commit = subprocess.run(["git", "-C", str(REPO), "describe", "--always", "--dirty"],
                            capture_output=True, text=True).stdout.strip()
    label = args.label or (Path(args.app).name if args.app else commit)
    last = RESULTS / "last-app"
    against, before_label = args.against, args.against and Path(args.against).name
    if not against and (last / "Talon.exe").is_file():
        against, before_label = last, (last / "label.txt").read_text(encoding="utf-8")

    print("Measuring on a hidden desktop. This takes about a minute" + (" and a half." if against else "."))
    work = Path(tempfile.mkdtemp(prefix="talon-benchmark-"))
    try:
        app, now, measure = prepare(args.app, work / "now", args.allow_old)
        both = [measure]
        was = None
        if against:
            _, was, measure_before = prepare(against, work / "before", args.allow_old)
            both.append(measure_before)
        rounds = max(2, args.rounds)
        plan = ["first"] * 2 + ["warm-up"] + ["start"] * rounds + ["use"] * 3
        for number, kind in enumerate(plan):
            # Alternate which goes first, so neither always gets the warmer computer.
            for one in both if number % 2 else reversed(both):
                try:
                    one(kind, number)
                except TimeoutError as e:
                    # Rarely, WebView2 does not start after the step before was killed.
                    if kind == "first":
                        raise
                    print(f"Repeating a step: {e}")
                    one(kind, number)

        RESULTS.mkdir(parents=True, exist_ok=True)
        path = RESULTS / (time.strftime("%Y%m%d-%H%M%S") + ".json")
        path.write_text(json.dumps({
            "label": label, "time": time.strftime("%Y-%m-%d %H:%M:%S"), "pc": platform.node(),
            "commit": commit, "windows": platform.version(), "values": now,
            "before_label": before_label, "before_values": was}, indent=1), encoding="utf-8")
        shutil.rmtree(last, ignore_errors=True)
        shutil.copytree(app, last)
        (last / "label.txt").write_text(label, encoding="utf-8")
        report(now, was, before_label)
        print(f"Saved: {path}")
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
