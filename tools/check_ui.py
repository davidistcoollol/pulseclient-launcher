"""Compares the mod list in ui/index.html with the packs: same mods, same versions. Run it after every pack update."""
import json, pathlib, re, sys
root = pathlib.Path(__file__).resolve().parent.parent; ui = (root / "ui/index.html").read_text("utf-8"); bad = 0
pulse = re.search(r'const PULSE="([^"]+)"', ui)[1]
for v in ("26.3", "1.12.2"):
    block = ui[ui.index(f' "{v}":{{sub:'):]; block = block[:block.index("browse:")]
    rows = re.findall(r'\["([^"]+)","[^"]*","[^"]*",(?:"([^"]*)"|PULSE),[01],"(\w*)"\]', block)
    pack = {}
    for f in json.load(open(root / f"src-tauri/packs/{v}/modrinth.index.json"))["files"]:
        m = re.search(r"modrinth\.com/data/(\w+)/", f["downloads"][0]); pack[m[1] if m else f["path"]] = f["path"]
    for p in (root / f"src-tauri/packs/{v}/overrides/mods").glob("*.jar"): pack[p.name] = p.name
    for name, ver, mid in rows:
        hit = next((k for k in pack if (mid and k == mid) or (not mid and name.lower() in k.lower())), None)
        file = pack.pop(hit, "")
        if (ver or pulse) not in file: bad += 1; print(f"{v}: {name} {ver or pulse} does not match {file or 'any file'}")
    for f in pack.values(): bad += 1; print(f"{v}: {f} is missing in the UI")
    print(v, len(rows), "mods checked")
sys.exit(bad > 0)
