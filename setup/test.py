"""Tests RelaySetup.exe on this PC without touching what is installed.   python setup/test.py <folder with relay.exe 0.3.0>

First: setup/build.ps1, setup/build.ps1 -Test, cargo build --release --bin fake-cli. Needs psutil and Node.js.
Relay's folder, port, registry keys, Start menu and secrets are the test's own. Not covered, because `relay` finds the
real Claude Code profiles by itself: adding Relay to Claude Code, and its own part of the uninstall.
"""
import hashlib, json, os, shutil, socket, subprocess, sys, tempfile, time, winreg
from pathlib import Path
import psutil

sys.stdout.reconfigure(encoding="utf-8")

HERE = Path(__file__).resolve().parent; REPO = HERE.parent; OLD = Path(sys.argv[1])
SETUP = HERE / "out/test/RelaySetup.exe"; NEW = REPO / "target/release"
CSC = r"C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"; ENTRY = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Relay"; RUN = r"Software\Microsoft\Windows\CurrentVersion\Run"
passed = failed = 0

def ok(what, is_so, more=""):
    global passed, failed
    if is_so: passed += 1
    else: failed += 1; print(f"  FAIL {what} {more}")

def until(what, f, seconds=30):
    end = time.time() + seconds
    while time.time() < end:
        try:
            if f(): return ok(what, True)
        except (OSError, psutil.Error): pass
        time.sleep(.1)
    ok(what, False, "(timeout)")

def value(key, name):
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, key) as k: return winreg.QueryValueEx(k, name)[0]
    except FileNotFoundError: return None

def tree_away(key):
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, key) as k: names = [winreg.EnumKey(k, i) for i in range(winreg.QueryInfoKey(k)[0])]
    except FileNotFoundError: return
    for n in names: tree_away(key + "\\" + n)
    winreg.DeleteKey(winreg.HKEY_CURRENT_USER, key)

def listening(port):
    for c in psutil.net_connections("tcp4"):
        if c.laddr.port == port and c.status == "LISTEN": return c.pid

def real():
    """What must be the same afterwards."""
    home = Path.home(); root = Path(os.environ["LOCALAPPDATA"]) / "Relay"; h = lambda f: hashlib.sha256(f.read_bytes()).hexdigest() if f.is_file() else None
    pid = listening(4791)
    return dict(service=(pid, psutil.Process(pid).create_time()) if pid else None, supervisors=sorted(p.pid for p in psutil.process_iter(["name", "exe"]) if p.info["name"] == "relayw.exe" and "relay-setup-test" not in (p.info["exe"] or "")),
                path=value("Environment", "Path"), run=value(RUN, "Relay"), entry=value(ENTRY, "UninstallString"), skills=[h(d / "skills/relay-provider/SKILL.md") for d in sorted(home.glob(".claude*"))],
                files={str(f.relative_to(root)): h(f) for d in (root / "bin", root / "providers") for f in d.rglob("*")}, routes=h(root / "routes.toml"), app=(root / "app").exists(),
                menu=(Path(os.environ["APPDATA"]) / "Microsoft/Windows/Start Menu/Programs/Relay.lnk").exists())

class Place:
    """A PC of its own, as far as Relay goes."""
    n = 0
    def __init__(self, name):
        print(name); Place.n += 1
        self.t = Path(tempfile.mkdtemp(prefix="relay-setup-test-")); self.root = self.t / "Relay"; self.bin = self.root / "bin"; self.app = self.root / "app"
        self.key = rf"Software\RelaySetupTest\{os.getpid()}-{Place.n}"; self.root.mkdir(); (self.t / "Start Menu").mkdir(); (self.t / "marker").mkdir()
        shutil.copy(TOOLS / "reg.exe", self.t)
        with socket.socket() as s: s.bind(("127.0.0.1", 0)); self.port = s.getsockname()[1]
        (self.root / "relay.toml").write_text(f"port = {self.port}\nnotify = false\n")
        self.env = {**os.environ, "RELAY_HOME": str(self.root), "RELAY_SETUP_TEST": str(self.t), "RELAY_SETUP_TEST_KEY": self.key, "RELAY_NO_TOAST": "1", "RELAY_SECRETS_FILE": str(self.t / "kept secrets.json")}
        self.env["PATH"] = str(self.t / "marker") + ";" + self.env["PATH"]
        for k in list(self.env):
            if k.startswith(("RELAY_AGENT", "CLAUDE")): del self.env[k]
    def __enter__(self): return self
    def __exit__(self, *a):
        if failed and a[0] is None and (self.root / "logs/setup.log").exists() and failed != self.before: print((self.root / "logs/setup.log").read_text(encoding="utf-8")[-3000:])
        for _ in range(3):
            for p in psutil.process_iter(["exe", "cmdline"]):
                if str(self.t).lower() in ((p.info["exe"] or "") + " ".join(p.info["cmdline"] or [])).lower() and p.pid != os.getpid():
                    try: p.kill()
                    except psutil.Error: pass
            time.sleep(.3)
        tree_away(self.key); shutil.rmtree(self.t, ignore_errors=True)
    before = 0

    def fakes(self):
        """A provider that only this test has."""
        f = str(REPO / "target/release/fake-cli.exe"); (self.root / "providers").mkdir(exist_ok=True)
        (self.root / "providers/one.toml").write_text(f"""name = "one"
run = ['{f}', "--format", "jsonl", "--stdin-jsonl", "{{args}}"]
prompt = "stdin-jsonl"
timeout_s = 120
[model]
args = ["--model", "{{model}}"]
default = "fake-default"
[output]
format = "jsonl"
done = "type=result"
text = "type=result:result"
session = "session_id"
error = "is_error"
[permissions]
max = "auto"
readonly = ["--mode", "readonly"]
ask = ["--mode", "ask"]
auto = ["--mode", "auto"]
[limits]
patterns = ["usage limit"]
""")
    def setup(self, *args, exe=SETUP, limit=200):
        start = time.time(); r = subprocess.run([str(exe), *(args or ["/silent"])], env=self.env, timeout=limit, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); self.took = time.time() - start; return r.returncode
    def relay(self, *args): return subprocess.run([str(self.bin / "relay.exe"), *args], env=self.env, capture_output=True, text=True, encoding="utf-8", timeout=60, stdin=subprocess.DEVNULL).stdout
    def script(self, src):
        """install.ps1, as someone who got Relay from GitHub."""
        d = self.t / "from"; shutil.rmtree(d, ignore_errors=True); d.mkdir()
        for f in ("relay.exe", "relayw.exe"): shutil.copy(src / f, d)
        shutil.copy(self.t / "reg.exe", d)
        out = self.t / "script.txt"
        with open(out, "w") as o: r = subprocess.run(["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(REPO / "install.ps1"), "-From", str(d), "-NoClaude"], env=self.env, stdin=subprocess.DEVNULL, stdout=o, stderr=o, timeout=200)
        ok("install.ps1 worked", r.returncode == 0, out.read_text(errors="replace")[-1500:])
    def service(self): return listening(self.port)
    def version(self, f="bin/relay.exe"): return subprocess.run(["powershell", "-NoProfile", "-Command", f"(Get-Item -LiteralPath '{self.root / f}').VersionInfo.FileVersion"], capture_output=True, text=True).stdout.strip()
    def log(self): return (self.root / "logs/setup.log").read_text(encoding="utf-8")
    def runs_new(self, before=None):
        until("the service is another one", lambda: self.service() not in (None, before))
        p = psutil.Process(self.service()); same = hashlib.sha256((self.bin / "relay.exe").read_bytes()).digest() == hashlib.sha256((NEW / "relay.exe").read_bytes()).digest()
        ok("the service is the new program", same and Path(p.exe()) == self.bin / "relay.exe", p.exe())
        ok("under the supervisor", p.parent() and Path(p.parent().exe()) == self.bin / "relayw.exe")
        ok("one supervisor", len([q for q in psutil.process_iter(["exe"]) if (q.info["exe"] or "").lower().startswith(str(self.bin / "relayw.exe").lower())]) == 1)
        path = p.environ()["PATH"]; ok("with the desktop's PATH", "marker" not in path and all(x.lower() in path.lower() for x in (value("Environment", "Path") or "").split(";") if x and "%" not in x), path[:200])
        until("in the log", lambda: "the new version runs" in self.log(), 5)
    def is_app(self, version="0.4.0"):
        ok("the version My Apps reads", self.version("app/Relay.exe") == "0.4.0"); ok("the small copy", (self.app / "RelaySetup.exe").stat().st_size < 1_000_000)
        ok("in the list of apps", value(self.key + "\\" + ENTRY, "DisplayVersion") == version and str(self.app) in value(self.key + "\\" + ENTRY, "QuietUninstallString")); ok("in the Start menu", (self.t / "Start Menu/Relay.lnk").exists())
        ok("on the test's PATH", str(self.bin).lower() in (value(self.key + r"\Environment", "Path") or "").lower()); ok("no files left over", not [f for f in self.app.iterdir() if f.name not in ("Relay.exe", "RelaySetup.exe")], list(self.app.iterdir()))

def case(name):
    def of(f):
        def go():
            if len(sys.argv) > 2 and not any(a in f.__name__ for a in sys.argv[2:]): return
            Place.before = failed
            with Place(name) as p: f(p)
        CASES.append(go); return go
    return of
CASES = []

@case("fresh install, twice, and the program that opens it")
def fresh(p):
    ok("installed", p.setup() == 0); print(f"  took {p.took:.1f} s"); p.is_app(); p.runs_new(); ok("starts with Windows", "relayw.exe" in (value(p.key + "\\" + RUN, "Relay") or ""))
    s = p.service(); ok("again", p.setup() == 0); p.is_app(); p.runs_new(s); s = p.service(); ok("and again", p.setup() == 0); p.runs_new(s)
    subprocess.Popen([str(p.app / "Relay.exe")], env=p.env); until("opens Relay in a terminal", lambda: [q for q in psutil.process_iter(["exe", "cmdline"]) if q.info["exe"] and Path(q.info["exe"]) == p.bin / "relay.exe" and len(q.info["cmdline"]) == 1])
    ok("and ends itself", not [q for q in psutil.process_iter(["exe"]) if q.info["exe"] and Path(q.info["exe"]) == p.app / "Relay.exe"])

@case("update over 0.3.0 from install.ps1 while a task runs, and a second update meanwhile")
def update(p):
    p.script(OLD); ok("0.3.0 runs", p.version() == "0.3.0" and p.service()); p.fakes(); old = p.service()
    d = p.root / "providers"; changed = (d / "claude.toml").read_text(encoding="utf-8").replace("concurrency", "# mine\nconcurrency", 1) if (d / "claude.toml").exists() else None
    if changed: (d / "claude.toml").write_text(changed, encoding="utf-8")
    apps = 'name = "claude-apps"\nextends = "claude"\ndescription = "mine"\n'; (d / "claude-apps.toml").write_text(apps); routes = (p.root / "routes.toml").read_text(encoding="utf-8").split("[route.apps]")[0] + '\n[route.apps]\nchain = ["claude-apps:some-model"]\n'; (p.root / "routes.toml").write_text(routes, encoding="utf-8")
    key = (p.root / "stdio.key").read_bytes(); shim = subprocess.Popen([str(p.bin / "relay.exe"), "stdio"], env=p.env, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL)
    said = p.relay("--json", "run", "-p", "one", "--mode", "auto", "--cwd", str(p.t), "HOLD:45 long"); task = json.loads(said)["task_id"]
    state = lambda: json.loads(p.relay("--json", "status", task))["state"]
    until("the task runs", lambda: state() == "running")
    ok("updated", p.setup() == 0); print(f"  took {p.took:.1f} s"); ok("in time", p.took < 40); p.is_app(); ok("the files are new", p.version() == "0.4.0"); ok("the old service goes on", p.service() == old); ok("so does the task", state() == "running")
    ok("the old service still knows its providers", "claude" in p.relay("providers"), p.relay("providers"))
    ok("a second update meanwhile", p.setup() == 0); ok("still the old service", p.service() == old); ok("one waits", len([q for q in psutil.process_iter(["exe"]) if (q.info["exe"] or "").lower().startswith(str(p.app / "RelaySetup.exe").lower())]) == 1)
    until("the task ends", lambda: state() == "done", 60); p.runs_new(old); ok("its answer is there", "HOLD:45" in p.relay("result", task), p.relay("result", task)); ok("the client's program lives", shim.poll() is None); shim.stdin.close()
    ok("the key is the same", (p.root / "stdio.key").read_bytes() == key); ok("claude-apps stays", (d / "claude-apps.toml").read_text() == apps); ok("the routes stay", (p.root / "routes.toml").read_text(encoding="utf-8") == routes)
    if changed: ok("the change in claude.toml stays", "# mine" in (d / "claude.toml").read_text(encoding="utf-8") or [f for f in d.rglob("*") if f.is_file() and "# mine" in f.read_text(encoding="utf-8", errors="replace")], [str(f) for f in d.rglob("*claude*")])
    ok("route apps is read", "claude-apps" in p.relay("--json", "apps"), p.relay("--json", "apps")[:300])

@case("provider files that nobody changed, and changed ones")
def providers(p):
    p.script(OLD); d = p.root / "providers"; same = lambda f, g: f.read_text(encoding="utf-8").splitlines() == g.read_text(encoding="utf-8").splitlines()
    for f in (d / "templates").glob("*.toml"):  # as on a PC that has their CLIs: without the two lines that say it waits
        if (REPO / "starters" / f.name).exists(): (d / f.name).write_text("".join(f.read_text(encoding="utf-8").splitlines(True)[2:]), encoding="utf-8")
    names = [f.name for f in d.glob("*.toml") if (REPO / "starters" / f.name).exists()]; ok("some to look at", "claude.toml" in names, names); print("  ", ", ".join(sorted(names)))
    ok("updated", p.setup() == 0); p.runs_new(); ok("untouched ones are today's", all(same(d / n, REPO / "starters" / n) for n in names), [n for n in names if not same(d / n, REPO / "starters" / n)])
    old = (REPO / "starters/shipped/v0.3.1-dev/claude.toml").read_text(encoding="utf-8"); (d / "claude.toml").write_text(old.replace("Claude Code with your Claude sign-in", "my own words", 1), encoding="utf-8")
    s = p.service(); ok("again", p.setup() == 0); p.runs_new(s); new = (d / "claude.toml").read_text(encoding="utf-8"); ok("the change stays", '"my own words"' in new); ok("and the new parts are there", "--strict-mcp-config" in new and "[caller]" in new, new[:600])
    ok("the file before is kept", list(d.glob("claude.toml.bak-*"))); ok("it loads", "my own words" in p.relay("providers"), p.relay("providers"))

@case("an update that fails")
def fails(p):
    p.script(OLD); files = {f: (p.bin / f).read_bytes() for f in ("relay.exe", "relayw.exe", "relay.cmd")}; s = p.service(); (p.t / "instead").mkdir(); shutil.copy(TOOLS / "fake.exe", p.t / "instead/relay.exe"); run = value(p.key + "\\" + RUN, "Relay")
    ok("says so", p.setup() == 1 and "no room on the disk" in p.log() and "still there" in p.log(), p.log()); ok("the old programs are back", all((p.bin / f).read_bytes() == b for f, b in files.items())); ok("the old service runs", p.service() == s); ok("nothing new", not p.app.exists() and value(p.key + "\\" + ENTRY, "DisplayVersion") is None and value(p.key + "\\" + RUN, "Relay") == run)
    ok("the old one works", "0.3.0" in p.relay("--version") and p.relay("restart") and p.service()); (p.t / "instead/relay.exe").write_bytes(b"not a program"); ok("one that can't start", p.setup() == 1 and "Nothing was changed" in p.log()); ok("changes nothing", (p.bin / "relay.exe").read_bytes() == files["relay.exe"])
    damaged = p.t / "damaged.exe"; b = bytearray(SETUP.read_bytes()); b[len(b) // 2] ^= 255; damaged.write_bytes(b); ok("a damaged download", p.setup(exe=damaged) == 1 and "damaged" in p.log(), p.log()[-300:])

@case("over the old Node.js runtime")
def node(p):
    d = p.root / "node/dist"; d.mkdir(parents=True); shutil.copy(HERE / "test/fakenode.js", d / "relay.js"); p.bin.mkdir(); n = shutil.which("node"); (p.bin / "relay.cmd").write_text(f'@"{n}" "{d / "relay.js"}" %*\r\n')
    (p.root / "secrets.json").write_text('{"relay/test": "s3cret"}'); subprocess.Popen(["conhost.exe", "--headless", n, str(d / "relay.js"), "relayw"], env=p.env); until("it runs", p.service); s = p.service()
    ok("updated", p.setup() == 0); p.is_app(); p.runs_new(s); ok("its files are gone", not (p.root / "node").exists()); ok("the secret moved", json.loads((p.t / "kept secrets.json").read_text()) == {"relay/test": "s3cret"}); ok("and is not in the log", "s3cret" not in p.log()); ok("no node is left", not [q for q in psutil.process_iter(["cmdline"]) if str(d) in " ".join(q.info["cmdline"] or [])])

@case("install.ps1 and setup on one PC, the versions equal")
def both(p):
    p.script(NEW); p.fakes(); s = p.service(); ok("setup over install.ps1", p.setup() == 0); p.is_app(); p.runs_new(s)
    s = p.service(); p.script(NEW); ok("install.ps1 over setup", p.service() not in (None, s)); p.is_app(); ok("one service", "one" in p.relay("providers")); s = p.service(); ok("setup again", p.setup() == 0); p.runs_new(s)

@case("a newer Relay from GitHub stays")
def newer(p):
    p.script(NEW); s = p.service(); (p.bin / "relayw.exe.x").touch(); f = p.bin / "relay.exe"; f.rename(p.bin / "relay.exe.old-9"); shutil.copy(r"C:\Windows\System32\where.exe", f); b = f.read_bytes(); ok("setup ends well", p.setup() == 0); ok("relay.exe stays", f.read_bytes() == b); ok("the service stays", p.service() == s); p.is_app(value(p.key + "\\" + ENTRY, "DisplayVersion")); ok("Windows shows the newer version", value(p.key + "\\" + ENTRY, "DisplayVersion").startswith("10.")); print("  shown:", value(p.key + "\\" + ENTRY, "DisplayVersion"))

@case("the port is taken by something else")
def port(p):
    with socket.socket() as s: s.bind(("127.0.0.1", p.port)); s.listen(); ok("says who has it", p.setup() == 1 and "python" in p.log() and "Nothing was changed" in p.log()); ok("changes nothing", not p.bin.exists() and not p.app.exists())

@case("choices from install.ps1 stay")
def choices(p):
    p.script(NEW); subprocess.run([str(p.t / "reg.exe"), "delete", "HKCU\\" + RUN, "/v", "Relay", "/f"], env=p.env, capture_output=True); ok("updated", p.setup() == 0); ok("not started with Windows", value(p.key + "\\" + RUN, "Relay") is None)

@case("the build for people, as far as it stays inside the test's folder")
def normal(p):
    """It would write the real registry and Start menu, so only what comes before that, and /finish, which writes neither."""
    people = HERE / "out/RelaySetup.exe"; log = lambda: p.log() if (p.root / "logs/setup.log").exists() else ""
    p.bin.write_text("no folder")  # `relay install` would stop here, before it writes anything outside
    damaged = p.t / "damaged.exe"; b = bytearray(people.read_bytes()); b[len(b) // 2] ^= 255; damaged.write_bytes(b); ok("a damaged download", p.setup(exe=damaged) == 1 and "damaged" in log(), log()[-300:])
    with socket.socket() as s: s.bind(("127.0.0.1", p.port)); s.listen(); ok("unpacks, starts the new version, then finds the port taken", p.setup(exe=people) == 1 and f"Port {p.port} is used by" in log() and "installing over" not in log(), log()[-300:])
    p.bin.unlink(); p.script(OLD); s = p.service(); p.fakes()
    for f in ("relay.exe", "relayw.exe"): (p.bin / f).rename(p.bin / (f + ".old-1")); shutil.copy(NEW / f, p.bin / f)
    ok("the change to the new version", p.setup("/finish", exe=people) == 0); p.runs_new(s); ok("the copy that stays only removes", p.setup(exe=HERE / "target/release/RelaySetup.exe") == 1 and "can only remove" in log())

@case("uninstall")
def uninstall(p):
    p.setup(); p.fakes(); s = p.service(); shutil.copy(p.bin / "relay.exe", p.t / "kept.exe"); (p.bin / "relay.exe").rename(p.bin / "relay.exe.old-7"); shutil.copy(TOOLS / "fake.exe", p.bin / "relay.exe"); (p.t / "busy").touch()
    cmd = value(p.key + "\\" + ENTRY, "QuietUninstallString"); exe = cmd.split('"')[1]; data = {f: f.read_bytes() for f in p.root.rglob("*") if f.is_file() and f.suffix in (".toml", ".key")}
    ok("No, while a task runs", p.setup("/uninstall", "/silent", exe=exe) == 2 and p.service() == s and p.app.exists() and "uninstall" not in (p.t / "fake.txt").read_text())
    (p.t / "busy").unlink(); ok("removed", p.setup("/uninstall", "/silent", exe=exe) == 0, p.log()[-600:]); print(f"  took {p.took:.1f} s"); ok("Relay's own uninstall, without --purge", (p.t / "fake.txt").read_text().strip().endswith("\nuninstall"), (p.t / "fake.txt").read_text())
    ok("the programs are gone", not p.app.exists() and not p.bin.exists(), list(p.bin.glob("*")) if p.bin.exists() else ""); ok("nothing runs", p.service() is None and not [q for q in psutil.process_iter(["exe"]) if (q.info["exe"] or "").startswith(str(p.root))]); ok("not in the lists", value(p.key + "\\" + ENTRY, "UninstallString") is None and not (p.t / "Start Menu/Relay.lnk").exists())
    ok("the data is there", data and all(f.exists() and f.read_bytes() == b for f, b in data.items()) and (p.root / "relay.db").exists()); ok("and works again", p.setup() == 0 and p.relay("providers").find("one") >= 0)

if __name__ == "__main__":
    before = real(); TOOLS = Path(tempfile.mkdtemp(prefix="relay-setup-tools-"))
    for src, out in (("test/regshim.cs", "reg.exe"), ("test/fake.cs", "fake.exe")): subprocess.run([CSC, "/nologo", "/out:" + str(TOOLS / out), str(HERE / src)], check=True, capture_output=True)
    try:
        for c in CASES: c()
    finally: shutil.rmtree(TOOLS, ignore_errors=True)
    after = real()
    for k in before: ok(f"this PC's own Relay is untouched: {k}", before[k] == after[k], f"{before[k]} -> {after[k]}" if k != "path" else "")
    print(f"{passed} passed, {failed} failed"); sys.exit(1 if failed else 0)
