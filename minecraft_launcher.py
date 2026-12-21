#!/usr/bin/env python3
"""
AG's Launcher - a Minecraft: Java Edition launcher.

- Standard library only (Python 3.8+, Tkinter for the GUI)
- Downloads versions, libraries, assets and natives from Mojang's public endpoints
- Premium: Microsoft account login (device-code flow, needs an Azure client ID)
- Offline: name-only profile for singleplayer / LAN / offline-mode servers

Run:  python minecraft_launcher.py
"""
import hashlib
import json
import os
import platform
import queue
import re
import shutil
import subprocess
import sys
import threading
import urllib.error
import urllib.parse
import urllib.request
import uuid
import webbrowser
import zipfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import tkinter as tk
from tkinter import ttk, filedialog, messagebox

LAUNCHER_NAME = "AGsLauncher"
LAUNCHER_VERSION = "1.1"
MANIFEST_URL = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json"
ASSET_URL = "https://resources.download.minecraft.net/"
UA = {"User-Agent": f"{LAUNCHER_NAME}/{LAUNCHER_VERSION}"}

ROOT = Path.home() / ".ags-launcher"
VERSIONS = ROOT / "versions"
LIBRARIES = ROOT / "libraries"
ASSETS = ROOT / "assets"
GAME_DIR = ROOT / "game"
CONFIG = ROOT / "config.json"


# ----------------------------------------------------------------- helpers
def os_name():
    s = platform.system()
    return {"Windows": "windows", "Darwin": "osx"}.get(s, "linux")


def is_64bit():
    return platform.machine().lower() in ("amd64", "x86_64", "arm64", "aarch64")


def http_json(url):
    req = urllib.request.Request(url, headers=UA)
    with urllib.request.urlopen(req, timeout=30) as r:
        return json.loads(r.read().decode("utf-8"))


def sha1_of(path):
    h = hashlib.sha1()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def download(url, dest, sha1=None, retries=3):
    dest = Path(dest)
    if dest.exists() and (sha1 is None or sha1_of(dest) == sha1):
        return False
    dest.parent.mkdir(parents=True, exist_ok=True)
    tmp = dest.with_suffix(dest.suffix + ".part")
    last = None
    for _ in range(retries):
        try:
            req = urllib.request.Request(url, headers=UA)
            with urllib.request.urlopen(req, timeout=60) as r, open(tmp, "wb") as f:
                shutil.copyfileobj(r, f)
            if sha1 and sha1_of(tmp) != sha1:
                raise IOError(f"checksum mismatch for {url}")
            os.replace(tmp, dest)
            return True
        except Exception as e:  # noqa: BLE001
            last = e
    raise RuntimeError(f"Failed to download {url}: {last}")


def rules_allow(rules, features=None):
    """Evaluate a Mojang 'rules' array. No rules -> allowed."""
    if not rules:
        return True
    features = features or {}
    allowed = False
    for rule in rules:
        match = True
        if "os" in rule:
            o = rule["os"]
            if "name" in o and o["name"] != os_name():
                match = False
            if "arch" in o and o["arch"] == "x86" and is_64bit():
                match = False
            if "version" in o and not re.search(o["version"], platform.release()):
                match = False
        if "features" in rule:
            for k, v in rule["features"].items():
                if features.get(k, False) != v:
                    match = False
        if match:
            allowed = rule.get("action") == "allow"
    return allowed


def offline_uuid(name):
    """Same algorithm as Java's UUID.nameUUIDFromBytes('OfflinePlayer:<name>')."""
    d = bytearray(hashlib.md5(f"OfflinePlayer:{name}".encode("utf-8")).digest())
    d[6] = (d[6] & 0x0F) | 0x30
    d[8] = (d[8] & 0x3F) | 0x80
    return str(uuid.UUID(bytes=bytes(d)))


# ----------------------------------------------------------------- Microsoft auth
MS_BASE = "https://login.microsoftonline.com/consumers/oauth2/v2.0"
MS_SCOPE = "XboxLive.signin offline_access"


def _post(url, data=None, js=None, headers=None):
    h = dict(UA)
    if js is not None:
        body = json.dumps(js).encode()
        h["Content-Type"] = "application/json"
        h["Accept"] = "application/json"
    else:
        body = urllib.parse.urlencode(data).encode()
        h["Content-Type"] = "application/x-www-form-urlencoded"
    h.update(headers or {})
    req = urllib.request.Request(url, data=body, headers=h, method="POST")
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            return json.loads(r.read().decode())
    except urllib.error.HTTPError as e:
        try:
            return json.loads(e.read().decode())
        except Exception:  # noqa: BLE001
            raise RuntimeError(f"HTTP {e.code} from {url}")


def ms_start_device_login(client_id):
    r = _post(f"{MS_BASE}/devicecode", data={"client_id": client_id, "scope": MS_SCOPE})
    if "device_code" not in r:
        raise RuntimeError(r.get("error_description", str(r)))
    return r


def ms_poll_device_login(client_id, dc, cancelled=lambda: False):
    import time
    deadline = time.time() + dc.get("expires_in", 900)
    interval = dc.get("interval", 5)
    while time.time() < deadline and not cancelled():
        time.sleep(interval)
        r = _post(f"{MS_BASE}/token", data={
            "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
            "client_id": client_id, "device_code": dc["device_code"]})
        if "access_token" in r:
            return r
        if r.get("error") == "authorization_pending":
            continue
        if r.get("error") == "slow_down":
            interval += 5
            continue
        raise RuntimeError(r.get("error_description", str(r)))
    raise RuntimeError("Login timed out or was cancelled.")


def ms_refresh(client_id, refresh_token):
    r = _post(f"{MS_BASE}/token", data={
        "grant_type": "refresh_token", "client_id": client_id,
        "refresh_token": refresh_token, "scope": MS_SCOPE})
    if "access_token" not in r:
        raise RuntimeError(r.get("error_description", "Session expired, please sign in again."))
    return r


def minecraft_login(ms_access_token):
    """MS token -> Xbox Live -> XSTS -> Minecraft token + profile."""
    xbl = _post("https://user.auth.xboxlive.com/user/authenticate", js={
        "Properties": {"AuthMethod": "RPS", "SiteName": "user.auth.xboxlive.com",
                       "RpsTicket": "d=" + ms_access_token},
        "RelyingParty": "http://auth.xboxlive.com", "TokenType": "JWT"})
    if "Token" not in xbl:
        raise RuntimeError(f"Xbox Live auth failed: {xbl}")
    uhs = xbl["DisplayClaims"]["xui"][0]["uhs"]
    xsts = _post("https://xsts.auth.xboxlive.com/xsts/authorize", js={
        "Properties": {"SandboxId": "RETAIL", "UserTokens": [xbl["Token"]]},
        "RelyingParty": "rp://api.minecraftservices.com/", "TokenType": "JWT"})
    if "Token" not in xsts:
        if xsts.get("XErr") == 2148916233:
            raise RuntimeError("This Microsoft account has no Xbox profile. "
                               "Sign in once at xbox.com to create one.")
        if xsts.get("XErr") == 2148916238:
            raise RuntimeError("This is a child account; add it to a Microsoft Family first.")
        raise RuntimeError(f"XSTS auth failed: {xsts}")
    mc = _post("https://api.minecraftservices.com/authentication/login_with_xbox", js={
        "identityToken": f"XBL3.0 x={uhs};{xsts['Token']}"})
    if "access_token" not in mc:
        raise RuntimeError(f"Minecraft auth failed: {mc}")
    req = urllib.request.Request("https://api.minecraftservices.com/minecraft/profile",
                                 headers={**UA, "Authorization": "Bearer " + mc["access_token"]})
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            prof = json.loads(r.read().decode())
    except urllib.error.HTTPError as e:
        if e.code == 404:
            raise RuntimeError("This account doesn't own Minecraft: Java Edition.")
        raise
    return {"name": prof["name"], "uuid": prof["id"],
            "token": mc["access_token"], "user_type": "msa"}


def load_config():
    try:
        return json.loads(CONFIG.read_text())
    except Exception:  # noqa: BLE001
        return {}


def save_config(cfg):
    ROOT.mkdir(parents=True, exist_ok=True)
    CONFIG.write_text(json.dumps(cfg, indent=2))


# ----------------------------------------------------------------- core
class Installer:
    """Downloads everything a version needs and builds the launch command."""

    def __init__(self, log, progress):
        self.log = log
        self.progress = progress  # callable(done, total)

    def resolve_version_json(self, version_id, manifest):
        entry = next((v for v in manifest["versions"] if v["id"] == version_id), None)
        if not entry:
            raise RuntimeError(f"Unknown version {version_id}")
        vdir = VERSIONS / version_id
        vjson_path = vdir / f"{version_id}.json"
        if vjson_path.exists():
            data = json.loads(vjson_path.read_text())
        else:
            self.log(f"Fetching metadata for {version_id}...")
            data = http_json(entry["url"])
            vdir.mkdir(parents=True, exist_ok=True)
            vjson_path.write_text(json.dumps(data))
        return data

    def install(self, version_id, manifest):
        vj = self.resolve_version_json(version_id, manifest)
        vdir = VERSIONS / version_id

        # Client jar
        client = vj["downloads"]["client"]
        self.log("Checking client jar...")
        download(client["url"], vdir / f"{version_id}.jar", client["sha1"])

        # Libraries
        jobs = []          # (url, dest, sha1)
        natives_jars = []  # jars to extract into natives dir
        classpath = []
        for lib in vj.get("libraries", []):
            if not rules_allow(lib.get("rules")):
                continue
            dl = lib.get("downloads", {})
            art = dl.get("artifact")
            if art:
                dest = LIBRARIES / art["path"]
                jobs.append((art["url"], dest, art["sha1"]))
                classpath.append(str(dest))
            # Legacy natives (pre-1.19): classifier jars extracted to a folder
            nat = lib.get("natives")
            if nat and os_name() in nat:
                key = nat[os_name()].replace("${arch}", "64" if is_64bit() else "32")
                cl = dl.get("classifiers", {}).get(key)
                if cl:
                    dest = LIBRARIES / cl["path"]
                    jobs.append((cl["url"], dest, cl["sha1"]))
                    natives_jars.append((dest, lib.get("extract", {})))

        # Assets
        ai = vj["assetIndex"]
        idx_path = ASSETS / "indexes" / f"{ai['id']}.json"
        download(ai["url"], idx_path, ai["sha1"])
        index = json.loads(idx_path.read_text())
        objs = index.get("objects", {})
        seen = set()
        for info in objs.values():
            h = info["hash"]
            if h in seen:
                continue
            seen.add(h)
            jobs.append((f"{ASSET_URL}{h[:2]}/{h}", ASSETS / "objects" / h[:2] / h, h))

        self.log(f"Downloading {len(jobs)} files (cached ones are skipped)...")
        done = 0
        total = len(jobs)
        self.progress(0, total)
        with ThreadPoolExecutor(max_workers=16) as pool:
            futs = [pool.submit(download, *j) for j in jobs]
            for f in futs:
                f.result()
                done += 1
                if done % 25 == 0 or done == total:
                    self.progress(done, total)

        # Extract legacy natives
        natives_dir = vdir / "natives"
        if natives_jars:
            if natives_dir.exists():
                shutil.rmtree(natives_dir)
            natives_dir.mkdir(parents=True)
            for jar, extract in natives_jars:
                excludes = extract.get("exclude", [])
                with zipfile.ZipFile(jar) as z:
                    for name in z.namelist():
                        if name.endswith("/") or any(name.startswith(e) for e in excludes):
                            continue
                        z.extract(name, natives_dir)
        else:
            natives_dir.mkdir(parents=True, exist_ok=True)

        classpath.append(str(vdir / f"{version_id}.jar"))
        return vj, classpath, natives_dir, index

    def build_command(self, vj, classpath, natives_dir, index, version_id,
                      auth, java, ram_mb):
        sep = ";" if os_name() == "windows" else ":"
        assets_root = ASSETS
        if index.get("map_to_resources") or index.get("virtual"):
            self.log("Note: this very old version uses legacy asset layout; "
                     "sounds/resources may be missing.")
        subs = {
            "auth_player_name": auth["name"],
            "version_name": version_id,
            "game_directory": str(GAME_DIR),
            "assets_root": str(assets_root),
            "game_assets": str(assets_root),
            "assets_index_name": vj["assetIndex"]["id"],
            "auth_uuid": auth["uuid"],
            "auth_access_token": auth["token"],
            "auth_session": auth["token"],
            "clientid": "0",
            "auth_xuid": "0",
            "user_type": auth["user_type"],
            "user_properties": "{}",
            "version_type": vj.get("type", "release"),
            "natives_directory": str(natives_dir),
            "launcher_name": LAUNCHER_NAME,
            "launcher_version": LAUNCHER_VERSION,
            "classpath": sep.join(classpath),
            "library_directory": str(LIBRARIES),
            "classpath_separator": sep,
        }

        def sub(s):
            return re.sub(r"\$\{(\w+)\}", lambda m: subs.get(m.group(1), ""), s)

        def flatten(args):
            out = []
            for a in args:
                if isinstance(a, str):
                    out.append(sub(a))
                elif rules_allow(a.get("rules")):
                    v = a["value"]
                    out.extend(sub(x) for x in ([v] if isinstance(v, str) else v))
            return out

        if "arguments" in vj:  # 1.13+
            jvm = flatten(vj["arguments"].get("jvm", []))
            game = flatten(vj["arguments"].get("game", []))
        else:  # legacy
            jvm = [f"-Djava.library.path={natives_dir}", "-cp", sep.join(classpath)]
            game = [sub(x) for x in vj["minecraftArguments"].split()]

        cmd = [java, f"-Xmx{ram_mb}M", f"-Xms{min(512, ram_mb)}M"] + jvm
        cmd += [vj["mainClass"]] + game
        return cmd


# ----------------------------------------------------------------- GUI
class App(tk.Tk):
    def __init__(self):
        super().__init__()
        self.title("AG's Launcher")
        self.geometry("720x640")
        self.minsize(640, 480)
        self.cfg = load_config()
        self.manifest = None
        self.q = queue.Queue()
        self.busy = False

        self._build()
        self.after(100, self._pump)
        threading.Thread(target=self._load_manifest, daemon=True).start()

    # --- layout
    def _build(self):
        pad = {"padx": 10, "pady": 5}
        frm = ttk.Frame(self)
        frm.pack(fill="x", padx=10, pady=10)
        frm.columnconfigure(1, weight=1)

        ttk.Label(frm, text="Account").grid(row=0, column=0, sticky="w", **pad)
        self.mode_var = tk.StringVar(value=self.cfg.get("mode", "offline"))
        modes = ttk.Frame(frm)
        modes.grid(row=0, column=1, columnspan=2, sticky="w", **pad)
        ttk.Radiobutton(modes, text="Cracked (offline)", value="offline",
                        variable=self.mode_var, command=self._mode_changed).pack(side="left")
        ttk.Radiobutton(modes, text="Premium (Microsoft)", value="premium",
                        variable=self.mode_var, command=self._mode_changed).pack(side="left", padx=15)

        ttk.Label(frm, text="Username").grid(row=1, column=0, sticky="w", **pad)
        self.name_var = tk.StringVar(value=self.cfg.get("username", "Player"))
        self.name_entry = ttk.Entry(frm, textvariable=self.name_var)
        self.name_entry.grid(row=1, column=1, sticky="ew", **pad)

        self.prem_lbl = ttk.Label(frm, text="Azure client ID")
        self.client_var = tk.StringVar(value=self.cfg.get("client_id", ""))
        self.client_entry = ttk.Entry(frm, textvariable=self.client_var)
        self.signin_btn = ttk.Button(frm, text="Sign in", command=self._signin)
        self.acct_lbl = ttk.Label(frm, text=self._acct_text())
        self.prem_lbl.grid(row=2, column=0, sticky="w", **pad)
        self.client_entry.grid(row=2, column=1, sticky="ew", **pad)
        self.signin_btn.grid(row=2, column=2, **pad)
        self.acct_lbl.grid(row=3, column=1, sticky="w", **pad)

        ttk.Label(frm, text="Version").grid(row=4, column=0, sticky="w", **pad)
        self.ver_var = tk.StringVar(value=self.cfg.get("version", ""))
        self.ver_box = ttk.Combobox(frm, textvariable=self.ver_var, state="readonly")
        self.ver_box.grid(row=4, column=1, sticky="ew", **pad)
        self.snap_var = tk.BooleanVar(value=self.cfg.get("snapshots", False))
        ttk.Checkbutton(frm, text="Show snapshots / old versions", variable=self.snap_var,
                        command=self._fill_versions).grid(row=4, column=2, **pad)

        ttk.Label(frm, text="Memory (MB)").grid(row=5, column=0, sticky="w", **pad)
        self.ram_var = tk.IntVar(value=self.cfg.get("ram", 2048))
        ttk.Spinbox(frm, from_=512, to=32768, increment=256,
                    textvariable=self.ram_var, width=8).grid(row=5, column=1, sticky="w", **pad)

        ttk.Label(frm, text="Java path").grid(row=6, column=0, sticky="w", **pad)
        self.java_var = tk.StringVar(value=self.cfg.get("java", shutil.which("java") or "java"))
        ttk.Entry(frm, textvariable=self.java_var).grid(row=6, column=1, sticky="ew", **pad)
        ttk.Button(frm, text="Browse", command=self._browse_java).grid(row=6, column=2, **pad)

        self.play_btn = ttk.Button(self, text="PLAY", command=self._play)
        self.play_btn.pack(fill="x", padx=20, pady=8, ipady=8)

        self.bar = ttk.Progressbar(self, mode="determinate")
        self.bar.pack(fill="x", padx=20)

        self.logbox = tk.Text(self, height=14, state="disabled", wrap="word",
                              bg="#1e1e1e", fg="#d4d4d4")
        self.logbox.pack(fill="both", expand=True, padx=10, pady=10)

        ttk.Button(self, text="Open game folder", command=self._open_dir).pack(pady=(0, 10))
        self._mode_changed()

    def _acct_text(self):
        n = self.cfg.get("ms_name")
        return f"Signed in as {n}" if n and self.cfg.get("ms_refresh") else "Not signed in"

    def _mode_changed(self):
        prem = self.mode_var.get() == "premium"
        self.name_entry.configure(state="disabled" if prem else "normal")
        for w in (self.client_entry, self.signin_btn):
            w.configure(state="normal" if prem else "disabled")

    def _signin(self):
        cid = self.client_var.get().strip()
        if not cid:
            messagebox.showinfo(
                "Azure client ID needed",
                "Microsoft login needs your own Azure app client ID.\n\n"
                "1. portal.azure.com > App registrations > New registration\n"
                "2. Supported accounts: 'Personal Microsoft accounts only'\n"
                "3. Authentication > enable 'Allow public client flows'\n"
                "4. Copy the Application (client) ID and paste it here.\n\n"
                "Mojang must also approve your app ID for the Minecraft API "
                "(see aka.ms/AppRegInfo).")
            return
        self.cfg["client_id"] = cid
        save_config(self.cfg)
        self.signin_btn.configure(state="disabled")
        threading.Thread(target=self._signin_worker, args=(cid,), daemon=True).start()

    def _signin_worker(self, cid):
        try:
            dc = ms_start_device_login(cid)
            self.log(f"Go to {dc['verification_uri']} and enter code {dc['user_code']}")
            self.after(0, lambda: (webbrowser.open(dc["verification_uri"]),
                                   messagebox.showinfo(
                                       "Microsoft sign-in",
                                       f"A browser page was opened.\nEnter this code: {dc['user_code']}\n\n"
                                       "Click OK, then finish signing in in the browser.")))
            tok = ms_poll_device_login(cid, dc)
            prof = minecraft_login(tok["access_token"])
            self.cfg["ms_refresh"] = tok.get("refresh_token", "")
            self.cfg["ms_name"] = prof["name"]
            save_config(self.cfg)
            self.log(f"Signed in as {prof['name']}")
            self.after(0, lambda: self.acct_lbl.configure(text=self._acct_text()))
        except Exception as e:  # noqa: BLE001
            self.log(f"Sign-in failed: {e}")
            self.q.put(("error", f"Sign-in failed:\n{e}"))
        finally:
            self.after(0, lambda: self.signin_btn.configure(state="normal"))

    def _get_auth(self, mode, name):
        if mode == "offline":
            return {"name": name, "uuid": offline_uuid(name), "token": "0", "user_type": "legacy"}
        cid = self.cfg.get("client_id", "")
        rt = self.cfg.get("ms_refresh")
        if not cid or not rt:
            raise RuntimeError("Premium mode: please sign in first.")
        self.log("Refreshing Microsoft session...")
        tok = ms_refresh(cid, rt)
        if tok.get("refresh_token"):
            self.cfg["ms_refresh"] = tok["refresh_token"]
            save_config(self.cfg)
        return minecraft_login(tok["access_token"])

    # --- thread-safe plumbing
    def log(self, msg):
        self.q.put(("log", msg))

    def progress(self, done, total):
        self.q.put(("progress", (done, total)))

    def _pump(self):
        try:
            while True:
                kind, payload = self.q.get_nowait()
                if kind == "log":
                    self.logbox.configure(state="normal")
                    self.logbox.insert("end", payload.rstrip("\n") + "\n")
                    self.logbox.see("end")
                    self.logbox.configure(state="disabled")
                elif kind == "progress":
                    done, total = payload
                    self.bar["maximum"] = max(total, 1)
                    self.bar["value"] = done
                elif kind == "versions":
                    self.manifest = payload
                    self._fill_versions()
                elif kind == "idle":
                    self.busy = False
                    self.play_btn.configure(state="normal", text="PLAY")
                elif kind == "error":
                    messagebox.showerror("Launcher error", payload)
        except queue.Empty:
            pass
        self.after(100, self._pump)

    # --- actions
    def _load_manifest(self):
        try:
            self.log("Loading version list...")
            self.q.put(("versions", http_json(MANIFEST_URL)))
            self.log("Ready.")
        except Exception as e:  # noqa: BLE001
            self.log(f"Could not load version list: {e}")
            self.q.put(("error", f"Could not reach Mojang's servers:\n{e}"))

    def _fill_versions(self):
        if not self.manifest:
            return
        allv = self.snap_var.get()
        ids = [v["id"] for v in self.manifest["versions"] if allv or v["type"] == "release"]
        self.ver_box["values"] = ids
        if self.ver_var.get() not in ids:
            self.ver_var.set(self.manifest["latest"]["release"])

    def _browse_java(self):
        p = filedialog.askopenfilename(title="Select java executable")
        if p:
            self.java_var.set(p)

    def _open_dir(self):
        GAME_DIR.mkdir(parents=True, exist_ok=True)
        if os_name() == "windows":
            os.startfile(GAME_DIR)  # type: ignore[attr-defined]
        elif os_name() == "osx":
            subprocess.Popen(["open", str(GAME_DIR)])
        else:
            subprocess.Popen(["xdg-open", str(GAME_DIR)])

    def _play(self):
        if self.busy:
            return
        name = self.name_var.get().strip()
        mode = self.mode_var.get()
        if mode == "offline" and not re.fullmatch(r"\w{3,16}", name):
            messagebox.showwarning("Username", "Username must be 3-16 letters, digits or underscores.")
            return
        if not self.manifest or not self.ver_var.get():
            messagebox.showwarning("Version", "Version list not loaded yet.")
            return
        java = self.java_var.get().strip()
        if not shutil.which(java):
            messagebox.showerror("Java not found",
                                 "Java wasn't found. Install a JDK/JRE (Java 21 for recent "
                                 "Minecraft, 17 for 1.18-1.20.4, 8 for older) or set the path.")
            return
        self.cfg.update(username=name, version=self.ver_var.get(), ram=self.ram_var.get(),
                        java=java, snapshots=self.snap_var.get(), mode=mode,
                        client_id=self.client_var.get().strip())
        save_config(self.cfg)
        self.busy = True
        self.play_btn.configure(state="disabled", text="Working...")
        threading.Thread(target=self._run, args=(mode, name, self.ver_var.get(), java,
                                                 int(self.ram_var.get())), daemon=True).start()

    def _run(self, mode, name, version, java, ram):
        try:
            GAME_DIR.mkdir(parents=True, exist_ok=True)
            auth = self._get_auth(mode, name)
            inst = Installer(self.log, self.progress)
            vj, cp, natives, index = inst.install(version, self.manifest)
            need = vj.get("javaVersion", {}).get("majorVersion")
            if need:
                self.log(f"This version wants Java {need}+.")
            cmd = inst.build_command(vj, cp, natives, index, version, auth, java, ram)
            self.log("Launching Minecraft...")
            proc = subprocess.Popen(cmd, cwd=GAME_DIR, stdout=subprocess.PIPE,
                                    stderr=subprocess.STDOUT, text=True, errors="replace")
            for line in proc.stdout:
                self.log(line)
            code = proc.wait()
            self.log(f"Minecraft exited with code {code}.")
            if code != 0:
                self.q.put(("error", f"Minecraft exited with code {code}. See the log for details "
                                     f"(a Java version mismatch is the most common cause)."))
        except Exception as e:  # noqa: BLE001
            self.log(f"ERROR: {e}")
            self.q.put(("error", str(e)))
        finally:
            self.q.put(("idle", None))


if __name__ == "__main__":
    App().mainloop()
