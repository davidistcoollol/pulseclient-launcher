"""Fair FPS comparison: Prism vs. the PulseClient launcher, same test world, same PulseClient auto benchmark.

Runs Prism, PulseClient, Prism, PulseClient (alternating, so warm-up effects and background noise
hit both sides). Each run uses a fresh throwaway copy of MCPerfClient/testworld/New World
(saves/pulseclient-bench), so no real world is touched. PulseClient 0.10.2+ runs the benchmark by itself
(config/pulseclient-autobench.txt) and closes the game when done.

Usage: python tools/bench_vs_prism.py [rounds]     (default 2 rounds = 4 runs, about 16 minutes)
Do not use the laptop while it runs."""
import ctypes, os, shutil, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
SNAPSHOT = os.path.normpath(os.path.join(HERE, "..", "..", "testworld", "New World"))
WORLD = "pulseclient-bench"
WARMUP, BENCH = 120, 60
PRISM = os.path.expandvars(r"%LOCALAPPDATA%\Programs\PrismLauncher\prismlauncher.exe")
PULSE = os.path.normpath(os.path.join(HERE, "..", "dev-build", "pulseclient-launcher.exe"))
SIDES = {
    "prism": (os.path.expandvars(r"%APPDATA%\PrismLauncher\instances\PerfClient-0.1.0\minecraft"),
              [PRISM, "--launch", "PerfClient-0.1.0", "--world", WORLD]),
    "pulse": (os.path.expandvars(r"%APPDATA%\PulseClient\instances\26.3"),
              [PULSE, "--autostart", "--world", WORLD]),
}


def running(image):
    out = subprocess.run(["tasklist", "/FI", f"IMAGENAME eq {image}"], capture_output=True, text=True, errors="ignore").stdout or ""
    return image in out


def run(side, label):
    root, cmd = SIDES[side]
    world = os.path.join(root, "saves", WORLD)
    if os.path.isdir(world):
        shutil.rmtree(world)
    shutil.copytree(SNAPSHOT, world)
    trigger = os.path.join(root, "config", "pulseclient-autobench.txt")
    os.makedirs(os.path.dirname(trigger), exist_ok=True)
    with open(trigger, "w") as f:
        f.write(f"{WARMUP} {BENCH} {label}")
    print(f"[{time.strftime('%H:%M')}] {label}: starting", flush=True)
    subprocess.Popen(cmd)
    deadline, seen = time.time() + WARMUP + BENCH + 400, False
    while time.time() < deadline:
        time.sleep(5)
        on = running("javaw.exe")
        seen = seen or on
        if seen and not on:
            break
    else:
        print(f"  {label}: timeout, closing the game", flush=True)
        subprocess.run(["taskkill", "/IM", "javaw.exe", "/F"], capture_output=True)
    time.sleep(8)
    for image in ("prismlauncher.exe", "pulseclient-launcher.exe"):
        if running(image):
            subprocess.run(["taskkill", "/IM", image, "/F"], capture_output=True)
    done = not os.path.exists(trigger)
    if not done:
        os.remove(trigger)
    shutil.rmtree(world, ignore_errors=True)
    print(f"  {label}: {'ok' if done else 'NO RESULT'}", flush=True)


def results(stamp):
    for side, (root, _) in SIDES.items():
        path = os.path.join(root, "config", "pulseclient-bench.txt")
        if os.path.exists(path):
            for line in open(path, encoding="utf-8", errors="ignore"):
                if f"cmp-{stamp}" in line:
                    print(line.strip())


if __name__ == "__main__":
    rounds = int(sys.argv[1]) if len(sys.argv) > 1 else 2
    if running("javaw.exe"):
        sys.exit("A Java game is already running, close it first")
    if not os.path.isdir(SNAPSHOT) or not os.path.exists(PULSE) or not os.path.exists(PRISM):
        sys.exit("Missing test world, launcher build or Prism")
    # keep the screen on (it turns off after 5 minutes otherwise)
    ctypes.windll.kernel32.SetThreadExecutionState(0x80000000 | 0x00000001 | 0x00000002)
    stamp = time.strftime("%H%M")
    try:
        for r in range(1, rounds + 1):
            for side in ("prism", "pulse"):
                run(side, f"cmp-{stamp}-{side}-{r}")
    finally:
        ctypes.windll.kernel32.SetThreadExecutionState(0x80000000)
    print("\n== results ==")
    results(stamp)
