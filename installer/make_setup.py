"""Makes Moodify-Setup.exe, one file with the app, yt-dlp and ffmpeg inside.

    python installer/make_setup.py [folder with the tools] [output file]

Moodify.exe comes from target/release. It is its own installer when it ends
with the mark described in crates/moodify-app/src/setup/install.rs.
"""
import hashlib
import os
import re
import struct
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
MARK = b"Moodify.Setup.v2"


def tool_names():
    # Their order is part of the format, so it is read from the app itself.
    path = os.path.join(ROOT, "crates", "moodify-app", "src", "updater.rs")
    source = open(path, encoding="utf-8").read()
    names = re.search(r"TOOLS: \[&str; 2\] = if cfg!\(windows\) \{\s*\[(.*?)\]", source, re.S)
    return re.findall(r'"([^"]+)"', names[1])


def program(path):
    data = open(path, "rb").read()
    if data[:2] != b"MZ" or data[-16:].startswith(b"Moodify.Setup."):
        sys.exit(f"{path} is not a plain Windows program")
    return data


def main():
    release = os.path.join(ROOT, "target", "release")
    tools = sys.argv[1] if len(sys.argv) > 1 else release
    out = sys.argv[2] if len(sys.argv) > 2 else os.path.join(release, "Moodify-Setup.exe")
    names = tool_names()
    assert len(names) == 2, names
    parts = [program(os.path.join(release, "Moodify.exe"))]
    parts += [program(os.path.join(tools, name)) for name in names]
    end = b"".join(struct.pack("<Q", len(p)) for p in parts[1:]) + MARK
    with open(out + ".new", "wb") as f:
        f.writelines(parts + [end])
    os.replace(out + ".new", out)

    # Read back from the end, as the installer does.
    data = open(out, "rb").read()
    assert data[-16:] == MARK
    at = len(data) - 32 - sum(struct.unpack("<QQ", data[-32:-16]))
    for name, size, part in zip(["Moodify.exe"] + names, [at] + list(struct.unpack("<QQ", data[-32:-16])), parts):
        start = 0 if name == "Moodify.exe" else at
        assert data[start : start + size] == part, name
        at = start + size
        print(f"{name}: {size:,} bytes, sha256 {hashlib.sha256(part).hexdigest()[:16]}")
    print(f"{out}: {len(data):,} bytes")


main()
