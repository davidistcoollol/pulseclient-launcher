"""Writes src-tauri/packs/1.12.2 (loader.json + modrinth.index.json + own jar).
usage: make_1122.py <extracted Cleanroom MMC zip> <Prism test instance minecraft folder>
loader.json = every library for Windows x64: Mojang's 1.12.2 list with Cleanroom's and LWJGL 3's replacements."""
import hashlib, json, pathlib, shutil, sys, urllib.request
src, game = map(pathlib.Path, sys.argv[1:3])
root = pathlib.Path(__file__).resolve().parent.parent; out = root / "src-tauri/packs/1.12.2"
UA = {"User-Agent": "modpack-tool", "Content-Type": "application/json"}
get = lambda url, data=None: json.load(urllib.request.urlopen(urllib.request.Request(url, data=data, headers=UA)))
MODRINTH_SKIP = {"scalar-1.12.2-2.11.1.jar": "https://github.com/CleanroomMC/Scalar/releases/download/2.11.1/scalar-1.12.2-2.11.1.jar"}

def key(n):  # group:artifact[:classifier]
    p = n.split(":"); return ":".join(p[:2] + p[3:4])
def path(n):
    p = n.split(":"); return f"{p[0].replace('.', '/')}/{p[1]}/{p[2]}/{'-'.join(p[1:4])}.jar"

man = get("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json")
mc = get(next(v["url"] for v in man["versions"] if v["id"] == "1.12.2"))
clean = json.load(open(src / "patches/net.minecraftforge.json")); lwjgl = json.load(open(src / "patches/org.lwjgl.json"))
libs, replaced, natives = [], set(), []

def add(name, a):
    assert a["url"].startswith("https://") and a["sha1"] and a["size"], name
    libs.append({"name": name, "path": path(name), "url": a["url"], "sha1": a["sha1"], "size": a["size"]})

for l in clean["libraries"] + lwjgl["libraries"]:
    n = l["name"]; p = n.split(":"); replaced.add(key(n))
    c = p[3] if len(p) > 3 else ""
    if l.get("MMC-hint") == "local" or "java-objc" in n or c.startswith(("linux", "osx")):
        continue                                   # empty stand-ins and other systems
    d = l["downloads"]
    if "artifact" in d: add(n, d["artifact"])
    if "natives-windows" in d.get("classifiers", {}): add(n + ":natives-windows", d["classifiers"]["natives-windows"])
for l in mc["libraries"]:
    n = l["name"]
    if key(n) in replaced or "java-objc" in n or "jinput" in n: continue
    d = l["downloads"]
    if "artifact" in d and not any(x["name"] == n for x in libs): add(n, d["artifact"])
    if "natives-windows" in d.get("classifiers", {}):
        a = d["classifiers"]["natives-windows"]; natives.append({"path": path(n + ":natives-windows"), "url": a["url"], "sha1": a["sha1"], "size": a["size"]})
out.mkdir(parents=True, exist_ok=True)
json.dump({"name": "Cleanroom " + clean["version"], "mainClass": clean["mainClass"], "java": clean["compatibleJavaName"], "javaMajor": clean["compatibleJavaMajors"][0],
           "gameArgs": [x for t in clean["+tweakers"] for x in ("--tweakClass", t)], "libraries": libs, "natives": natives}, open(out / "loader.json", "w", newline="\n"), indent=1)

files = {}
for j in sorted((game / "mods").glob("*.jar")):
    b = j.read_bytes(); files[hashlib.sha1(b).hexdigest()] = (j.name, b)
mr = get("https://api.modrinth.com/v2/version_files", json.dumps({"hashes": list(files), "algorithm": "sha1"}).encode())
idx = []; (out / "overrides/mods").mkdir(parents=True, exist_ok=True)
for h, (name, b) in files.items():
    if name.startswith("pulseclient-"):
        shutil.copy(game / "mods" / name, out / "overrides/mods"); continue
    url = next(f["url"] for f in mr[h]["files"] if f["hashes"]["sha1"] == h) if h in mr else MODRINTH_SKIP[name]
    idx.append({"path": "mods/" + name, "hashes": {"sha1": h, "sha512": hashlib.sha512(b).hexdigest()}, "env": {"client": "required", "server": "unsupported"}, "downloads": [url], "fileSize": len(b)})
json.dump({"formatVersion": 1, "game": "minecraft", "versionId": "0.1.0", "name": "PulseClient 1.12.2", "summary": "Lightweight performance client", "files": idx, "dependencies": {"minecraft": "1.12.2"}}, open(out / "modrinth.index.json", "w", newline="\n"), indent=2)
print(len(libs), "libraries", sum(l["size"] for l in libs) // 1000000, "MB,", len(natives), "natives,", len(idx), "mods")
print("from Mojang:", [l["name"] for l in libs if "libraries.minecraft.net" in l["url"]])
