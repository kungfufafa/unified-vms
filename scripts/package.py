"""Package a release build of the desktop client for the current OS.

Usage: python scripts/package.py --version v0.1.0 [--target-dir target] [--out dist]

Windows: a portable zip with the GStreamer runtime and the plugins the client uses.
macOS:   a zipped `Unified VMS.app` that uses Homebrew's GStreamer.
Linux:   a tar.gz with the binary; GStreamer comes from the distribution.
"""

import argparse
import os
import platform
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
    "app", "autodetect", "codectimestamper", "coreelements", "d3d11", "d3d12", "isomp4",
    "libav", "nvcodec", "openh264", "pbtypes", "playback", "rtp", "rtpmanager", "rtsp",
    "tcp", "typefindfunctions", "udp", "videoconvertscale", "videofilter", "videoparsersbad",
    "videorate",
]
WINDOWS_TOOLS = ["gst-inspect-1.0.exe", "gst-launch-1.0.exe"]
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


def package_windows(version, target, out):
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
    return archive


def package_macos(version, target, out):
    arch = "arm64" if platform.machine() == "arm64" else "x86_64"
    stage = out / f"{APP}-{version}-macos-{arch}"
    shutil.rmtree(stage, ignore_errors=True)
    app = stage / "Unified VMS.app" / "Contents"
    (app / "MacOS").mkdir(parents=True)
    shutil.copy2(target / "release" / APP, app / "MacOS" / APP)
    (app / "Resources").mkdir()
    shutil.copy2(ROOT / "packaging" / "icons" / f"{APP}.icns", app / "Resources" / f"{APP}.icns")
    plist = (ROOT / "packaging" / "Info.plist").read_text(encoding="utf-8")
    (app / "Info.plist").write_text(plist.replace("@VERSION@", version.lstrip("v")), encoding="utf-8")
    subprocess.run(["codesign", "--force", "--deep", "--sign", "-", str(app.parent)], check=True)
    shutil.copy2(ROOT / "packaging" / "README-macos.txt", stage / "README.txt")
    archive = out / f"{stage.name}.zip"
    archive.unlink(missing_ok=True)
    subprocess.run(["ditto", "-c", "-k", "--keepParent", str(stage), str(archive)], check=True)
    return archive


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
    a = ap.parse_args()
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    target = Path(a.target_dir)
    pack = {"win32": package_windows, "darwin": package_macos}.get(sys.platform, package_linux)
    print(pack(a.version, target, out))


if __name__ == "__main__":
    main()
