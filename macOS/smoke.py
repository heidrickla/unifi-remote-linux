"""Offline checks for the packaged app. Does not request screen or input access."""
import json
import os
import plistlib
import platform
from pathlib import Path
import subprocess
import sys
import tempfile

bundle = Path(sys.argv[1]).resolve()
binary = bundle / "Contents" / "MacOS" / "Northstar"
service = binary.parent / "remote-native"
subprocess.run(["codesign", "--verify", "--deep", "--strict", bundle], check=True)
info = plistlib.loads((bundle / "Contents/Info.plist").read_bytes())
icon = bundle / "Contents/Resources" / info["CFBundleIconFile"]
assert icon.read_bytes()[:4] == b"icns"
with tempfile.TemporaryDirectory() as folder:
    iconset = Path(folder) / "Northstar.iconset"
    subprocess.run(["iconutil", "-c", "iconset", icon, "-o", iconset], check=True)
    for size in (16, 32, 128, 256, 512):
        for suffix in ("", "@2x"):
            assert (iconset / f"icon_{size}x{size}{suffix}.png").is_file()
arch = {"x86_64": "x86_64", "arm64": "arm64"}[platform.machine()]
for path in [binary, service]:
    assert subprocess.check_output(["lipo", "-archs", path], text=True).strip() == arch
assert subprocess.run([binary, "--display"], input=b"", timeout=5).returncode == 64
subprocess.run([binary, "--input-test"], check=True, timeout=5)
frame = subprocess.check_output([binary, "--encoder-test"], timeout=10)
assert int.from_bytes(frame[:4], "big") == len(frame)-4
assert frame[4:6] == bytes([3,1])
types = [part[0] & 31 for part in frame[14:].split(b"\0\0\0\1") if part]
assert {5,7,8}.issubset(types), types
with tempfile.TemporaryDirectory() as home:
    reply = subprocess.run([service], input=b'{"action":"pair","code":"invalid"}\n',
                           env={**os.environ,"HOME":home},check=True,stdout=subprocess.PIPE,timeout=10)
    messages = [json.loads(line) for line in reply.stdout.splitlines()]
    assert messages[0]["state"]["connection"] == "unpaired"
    assert any(msg.get("error") == "badCode" for msg in messages)
print("PASS: bundle, icon sizes, native binaries, helper guard, click, keyboard, Unicode and wheel fixtures, H.264 SPS/PPS/IDR, unpaired startup, invalid code")
