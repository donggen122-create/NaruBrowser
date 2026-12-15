"""Print the parts of a naru-cef profile's preferences the PoC cares about.

python -I prefs.py <profile-dir> [regex]
"""
import json
import re
import sys
from pathlib import Path

profile = Path(sys.argv[1]) / "Default"
pattern = re.compile(sys.argv[2] if len(sys.argv) > 2 else r"ack|ntp|overrid|vertical|session|restore", re.I)


def walk(value, path, name):
    if isinstance(value, dict):
        for key, child in value.items():
            walk(child, f"{path}/{key}", name)
    elif pattern.search(path) and "/extensions/settings/" not in path:
        print(f"{name}{path} = {str(value)[:100]}")


for name in ("Preferences", "Secure Preferences"):
    file = profile / name
    if not file.is_file():
        print(f"{name}: missing")
        continue
    data = json.loads(file.read_text(encoding="utf-8"))
    walk(data, "", name + ":")
    for ext_id, info in data.get("extensions", {}).get("settings", {}).items():
        if info.get("location") in (5, 10):  # component / external component
            continue
        extra = {k: v for k, v in info.items() if re.search(r"ack|state|disable|from_webstore|install", k)}
        print(f"{name}: ext {ext_id} location={info.get('location')} path={str(info.get('path', ''))[-48:]} {extra}")
