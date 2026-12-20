"""Package a release build of the desktop client for the current OS.

Usage: python scripts/package.py --version v0.1.0 [--target-dir target] [--out dist]

Windows: an Inno Setup installer (*-windows-x86_64-setup.exe) plus portable .zip with GStreamer.
macOS:   a .dmg with a universal `Unified VMS.app` that bundles the official GStreamer framework.
Linux:   a tar.gz with the binary; GStreamer comes from the distribution.
"""

import argparse
import os
import platform
import re
import shutil
import struct
import subprocess
import sys
import tarfile
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
APP = "unified-vms"

# GStreamer plugins reached by the live (uridecodebin), playback and export pipelines.
WINDOWS_PLUGINS = [
    "hls", "curl", "mpegtsdemux", "audioparsers", "app", "autodetect", "codectimestamper", "coreelements", "d3d11", "d3d12", "isomp4",
    "libav", "nvcodec", "openh264", "pbtypes", "playback", "rtp", "rtpmanager", "rtsp",
    "tcp", "typefindfunctions", "udp", "videoconvertscale", "videofilter", "videoparsersbad",
    "videorate",
    "soup", "multipart", "jpeg",
    # Sound in live view and talking to a device (G.711 both ways).
    "audioconvert", "audioresample", "alaw", "mulaw", "wasapi2",
]
WINDOWS_TOOLS = ["gst-inspect-1.0.exe", "gst-launch-1.0.exe"]
# The official GStreamer.framework ships VideoToolbox (`applemedia`) in place of D3D/NVCODEC.
MACOS_PLUGINS = [p for p in WINDOWS_PLUGINS if p not in ("d3d11", "d3d12", "nvcodec", "wasapi2")] + [
    "applemedia", "osxaudio",
]
MACOS_TOOLS = ["gst-inspect-1.0", "gst-launch-1.0"]
GST_FRAMEWORK = Path("/Library/Frameworks/GStreamer.framework/Versions/1.0")
GIO_MODULES = Path("lib/gio/modules")
# Visual C++ runtime DLLs may be redistributed app-locally.
VC_RUNTIME = {"vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll", "msvcp140_1.dll"}


def pe_imports(path):
    """DLL names imported (including delay-loaded) by a PE32+ file."""
    data = path.read_bytes()
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    nsec = struct.unpack_from("<H", data, pe + 6)[0]
    opt = pe + 24
    opt_size = struct.unpack_from("<H", data, pe + 20)[0]
    magic = struct.unpack_from("<H", data, opt)[0]
    dirs = opt + (112 if magic == 0x20B else 96)
    sections = []
    for i in range(nsec):
        s = opt + opt_size + 40 * i
        vsize, va, rsize, raw = struct.unpack_from("<IIII", data, s + 8)
        sections.append((va, max(vsize, rsize), raw))

    def off(rva):
        for va, size, raw in sections:
            if va <= rva < va + size:
                return rva - va + raw
        return None

    def cstr(rva):
        o = off(rva)
        return data[o:data.index(b"\0", o)].decode("ascii", "replace") if o is not None else None

    names = []
    for index, entry_size, name_field in ((1, 20, 12), (13, 32, 4)):
        rva = struct.unpack_from("<I", data, dirs + 8 * index)[0]
        o = off(rva) if rva else None
        while o is not None and o + entry_size <= len(data):
            name_rva = struct.unpack_from("<I", data, o + name_field)[0]
            if name_rva == 0:
                break
            n = cstr(name_rva)
            if n:
                names.append(n)
            o += entry_size
    return names


def windows_numeric_version(version: str) -> str:
    """Return a Windows 4-part numeric version X.Y.Z.0 (each field 0..65535)."""
    cleaned = version.strip().lstrip("vV")
    core = re.split(r"[-+]", cleaned, maxsplit=1)[0]
    m = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)", core)
    if not m:
        cargo = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
        m = re.search(r'^version\s*=\s*"(\d+)\.(\d+)\.(\d+)"', cargo, re.MULTILINE)
    if not m:
        return "0.1.0.0"
    major, minor, patch = (min(max(int(p), 0), 65535) for p in m.groups())
    return f"{major}.{minor}.{patch}.0"


def find_iscc():
    """Locate Inno Setup 6 command-line compiler (ISCC.exe)."""
    env_iscc = os.environ.get("ISCC")
    if env_iscc and Path(env_iscc).is_file():
        return Path(env_iscc)
    for name in ("ISCC", "iscc"):
        found = shutil.which(name)
        if found:
            return Path(found)
    candidates = []
    for var in ("ProgramFiles(x86)", "ProgramFiles"):
        base = os.environ.get(var)
        if base:
            candidates.append(Path(base) / "Inno Setup 6" / "ISCC.exe")
    local_app = os.environ.get("LOCALAPPDATA")
    if local_app:
        candidates.append(Path(local_app) / "Programs" / "Inno Setup 6" / "ISCC.exe")
    for c in candidates:
        if c.is_file():
            return c
    return None


def package_windows(version, target, out, skip_installer=False):
    gst = Path(os.environ.get("GSTREAMER_1_0_ROOT_MSVC_X86_64", r"C:\Program Files\gstreamer\1.0\msvc_x86_64"))
    gst_bin = gst / "bin"
    stage = out / f"{APP}-{version}-windows-x86_64"
    shutil.rmtree(stage, ignore_errors=True)
    (stage / "bin").mkdir(parents=True)
    plugin_dir = stage / "lib" / "gstreamer-1.0"
    plugin_dir.mkdir(parents=True)
    scanner_dir = stage / "libexec" / "gstreamer-1.0"
    scanner_dir.mkdir(parents=True)

    roots = [shutil.copy2(target / "release" / f"{APP}.exe", stage / "bin")]
    for p in WINDOWS_PLUGINS:
        roots.append(shutil.copy2(gst / "lib" / "gstreamer-1.0" / f"gst{p}.dll", plugin_dir))
    roots.append(shutil.copy2(gst / "libexec" / "gstreamer-1.0" / "gst-plugin-scanner.exe", scanner_dir))
    for t in WINDOWS_TOOLS:
        roots.append(shutil.copy2(gst_bin / t, stage / "bin"))
    gio = stage / GIO_MODULES
    gio.mkdir(parents=True)
    roots.append(shutil.copy2(gst / GIO_MODULES / "libgioopenssl.dll", gio))

    available = {p.name.lower(): p for p in gst_bin.glob("*.dll")}
    system32 = Path(os.environ.get("SystemRoot", r"C:\Windows")) / "System32"
    seen, queue = set(), [Path(r) for r in roots]
    while queue:
        for dll in pe_imports(queue.pop()):
            key = dll.lower()
            if key in seen:
                continue
            seen.add(key)
            if key in available:
                queue.append(Path(shutil.copy2(available[key], stage / "bin")))
            elif key in VC_RUNTIME and (system32 / dll).exists():
                queue.append(Path(shutil.copy2(system32 / dll, stage / "bin")))
    shutil.copy2(ROOT / "packaging" / "README-windows.txt", stage / "README.txt")
    archive = out / f"{stage.name}.zip"
    with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as z:
        for f in sorted(stage.rglob("*")):
            z.write(f, Path(stage.name) / f.relative_to(stage))
    if skip_installer:
        return [archive]

    iscc = find_iscc()
    if iscc is None:
        raise SystemExit("Inno Setup 6 (ISCC.exe) not found; install Inno Setup 6 or pass --skip-installer")
    display_ver = version[1:] if version.startswith("v") and version[1:2].isdigit() else version
    num_ver = windows_numeric_version(version)
    setup_base = f"{stage.name}-setup"
    run(
        iscc,
        "/Q",
        f"/DMyAppVersion={display_ver}",
        f"/DMyNumericVersion={num_ver}",
        f"/DMyStageDir={stage.resolve()}",
        f"/DMyRepoRoot={ROOT.resolve()}",
        f"/DMyOutDir={out.resolve()}",
        f"/DMyOutputBase={setup_base}",
        ROOT / "packaging" / "windows-installer.iss",
    )
    installer = out / f"{setup_base}.exe"
    if not installer.is_file():
        raise SystemExit(f"expected Windows installer was not created: {installer}")
    return [installer, archive]


def run(*cmd):
    r = subprocess.run([str(c) for c in cmd], capture_output=True, text=True)
    if r.returncode:
        raise SystemExit(f"{' '.join(map(str, cmd))} failed ({r.returncode}):\n{r.stdout}{r.stderr}")
    return r.stdout


def macho_deps(path):
    """Install names `path` links against (all architectures), without its own id."""
    lines = run("otool", "-L", path).splitlines()
    deps = {l.strip().split(" (compatibility")[0] for l in lines if l.startswith("	")}
    own = {l.strip() for l in run("otool", "-D", path).splitlines()[1:] if not l.endswith(":")}
    return deps - own


def macho_rpaths(path):
    lines = [l.strip() for l in run("otool", "-l", path).splitlines()]
    return {lines[i + 2].split()[1] for i, l in enumerate(lines) if l == "cmd LC_RPATH"}


def bundle_gstreamer_macos(contents):
    """Copies the plugins the client uses, the plugin scanner, gst-inspect/gst-launch and every
    GStreamer.framework library they need into Contents/Frameworks/GStreamer, rewritten to load
    through @rpath so the app runs without GStreamer installed. Directory names carry no dot:
    codesign treats `gstreamer-1.0` as a nested bundle and refuses to seal the app."""
    exe = contents / "MacOS" / APP
    dest = contents / "Frameworks" / "GStreamer"
    rpath = {exe: "@executable_path/../Frameworks/GStreamer/lib"}
    for src, sub, names in (
        ("lib/gstreamer-1.0", "plugins", [f"libgst{p}.dylib" for p in MACOS_PLUGINS]),
        ("libexec/gstreamer-1.0", "libexec", ["gst-plugin-scanner"]),
        ("bin", "bin", MACOS_TOOLS),
    ):
        (dest / sub).mkdir(parents=True, exist_ok=True)
        for n in names:
            copied = Path(shutil.copy2(GST_FRAMEWORK / src / n, dest / sub / n))
            rpath[copied] = "@loader_path/../lib"
    gio = next(
        (p for p in (GST_FRAMEWORK / GIO_MODULES).glob("libgioopenssl.*")
         if p.suffix in (".so", ".dylib")),
        None,
    )
    if gio is None:
        raise SystemExit("GStreamer.framework is missing the GIO OpenSSL TLS module")
    (dest / GIO_MODULES).mkdir(parents=True)
    module = Path(shutil.copy2(gio, dest / GIO_MODULES))
    rpath[module] = "@loader_path/../.."
    (dest / "lib").mkdir(exist_ok=True)
    queue = list(rpath)
    while queue:
        f = queue.pop()
        for dep in macho_deps(f):
            if dep.startswith(("/usr/lib/", "/System/")):
                continue
            if not (dep.startswith("@rpath/") or "/GStreamer.framework/" in dep):
                raise SystemExit(f"{f.name} links outside GStreamer.framework: {dep}")
            name = Path(dep).name
            if dep != f"@rpath/{name}":
                run("install_name_tool", "-change", dep, f"@rpath/{name}", f)
            lib = dest / "lib" / name
            if lib not in rpath:
                shutil.copy2(GST_FRAMEWORK / "lib" / name, lib)
                os.chmod(lib, 0o755)
                run("install_name_tool", "-id", f"@rpath/{name}", lib)
                rpath[lib] = "@loader_path"
                queue.append(lib)
    for f, rel in rpath.items():
        existing = macho_rpaths(f)
        for old in existing - {rel}:
            run("install_name_tool", "-delete_rpath", old, f)
        if rel not in existing:
            run("install_name_tool", "-add_rpath", rel, f)
    return [f for f in rpath if f != exe]


def codesign(path, identity, entitlements=None):
    args = ["codesign", "--force", "--sign", identity]
    if identity != "-":
        args += ["--options", "runtime", "--timestamp"]
        if entitlements:
            # The hardened runtime keeps the microphone shut without it.
            args += ["--entitlements", entitlements]
    run(*args, path)


def package_macos(version, target, out):
    """Universal `Unified VMS.app` in a .dmg. Signed with MACOS_SIGN_IDENTITY (a Developer ID
    in the release workflow), otherwise ad-hoc."""
    identity = os.environ.get("MACOS_SIGN_IDENTITY") or "-"
    stage = out / f"{APP}-{version}-macos-universal"
    shutil.rmtree(stage, ignore_errors=True)
    app = stage / "Unified VMS.app" / "Contents"
    (app / "MacOS").mkdir(parents=True)
    shutil.copy2(target / "release" / APP, app / "MacOS" / APP)
    (app / "Resources").mkdir()
    shutil.copy2(ROOT / "packaging" / "icons" / f"{APP}.icns", app / "Resources" / f"{APP}.icns")
    plist = (ROOT / "packaging" / "Info.plist").read_text(encoding="utf-8")
    (app / "Info.plist").write_text(plist.replace("@VERSION@", version.lstrip("v")), encoding="utf-8")
    nested = bundle_gstreamer_macos(app)
    # Extended attributes copied from the installed framework break the code signature seal.
    run("xattr", "-cr", app.parent)
    for f in nested:
        codesign(f, identity)
    codesign(app.parent, identity, ROOT / "packaging" / "entitlements.plist")
    run("codesign", "--verify", "--deep", "--strict", app.parent)
    shutil.copy2(ROOT / "packaging" / "README-macos.txt", stage / "README.txt")
    (stage / "Applications").symlink_to("/Applications")
    image = out / f"{stage.name}.dmg"
    image.unlink(missing_ok=True)
    run("hdiutil", "create", "-volname", "Unified VMS", "-srcfolder", stage, "-format", "UDZO", "-ov", image)
    if identity != "-":
        codesign(image, identity)
    return image


def package_linux(version, target, out):
    stage = out / f"{APP}-{version}-linux-x86_64"
    shutil.rmtree(stage, ignore_errors=True)
    stage.mkdir(parents=True)
    shutil.copy2(target / "release" / APP, stage / APP)
    shutil.copy2(ROOT / "packaging" / "README-linux.txt", stage / "README.txt")
    shutil.copy2(ROOT / "packaging" / "unified-vms.desktop", stage / "unified-vms.desktop")
    shutil.copy2(ROOT / "packaging" / "icons" / f"{APP}.png", stage / f"{APP}.png")
    archive = out / f"{stage.name}.tar.gz"
    with tarfile.open(archive, "w:gz") as t:
        t.add(stage, arcname=stage.name)
    return archive


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--version", required=True)
    ap.add_argument("--target-dir", default=str(ROOT / "target"))
    ap.add_argument("--out", default=str(ROOT / "dist"))
    ap.add_argument("--skip-installer", action="store_true", help="Windows only: skip building the Inno Setup installer")
    a = ap.parse_args()
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    target = Path(a.target_dir)
    if sys.platform == "win32":
        artifacts = package_windows(a.version, target, out, skip_installer=a.skip_installer)
    elif sys.platform == "darwin":
        artifacts = [package_macos(a.version, target, out)]
    else:
        artifacts = [package_linux(a.version, target, out)]
    for path in artifacts:
        print(path)


if __name__ == "__main__":
    main()
