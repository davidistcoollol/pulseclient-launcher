# PulseClient Launcher

A small, free launcher for Minecraft: Java Edition, made for weak laptops. Pick a version, press Play:
it installs the original game, Java and the [PulseClient](https://github.com/davidistcoollol/pulseclient)
performance pack, and closes its window while you play to leave the memory to the game.

**[Download the launcher](../../releases/latest)** (Windows 10 and 11, 64-bit). You need a Microsoft account that owns Minecraft: Java Edition.

> **Early version.** It works, but it is new and has only been tested on one PC so far. Something broken? Please open an [issue](../../issues).
> Windows may warn about an unknown publisher, because the installer is not signed with a paid certificate.
> Only download it from this page.

![Your profiles](docs/play.png)
![Mods of one profile](docs/mods.png)

## What it does

**Profiles.** Each profile has a name, a Minecraft version, a mod loader and a game folder of its own
(worlds, settings, mods). Java, game files and sounds are shared, so a new profile takes little space.
It starts with two profiles, made from the PulseClient packs:

| Profile | Minecraft | Mod loader | Pack |
|---|---|---|---|
| PulseClient 26.3 | 26.3 | Fabric | PulseClient, Sodium, Lithium and more |
| PulseClient 1.12.2 | 1.12.2 | Cleanroom (a Forge successor) | Nothirium, VintageFix, Alfheim and more |

Make your own for any release from 1.14 on, with **Vanilla**, **Fabric** or **Quilt**, empty or with the
PulseClient pack as a start. Deleted profiles go to the Recycle Bin.

- Downloads the original game files from Mojang, and the mods from the places their authors publish them
  (Modrinth, GitHub). Game files and pack mods are checked with SHA-1. Mods are only loaded on top, the game file is not changed.
- Mods tab, per profile: switch mods on and off, search Modrinth, install a mod together with what it needs.
  Quilt profiles also find Fabric mods.
- Each version gets the Java it needs from Mojang (8 to 25). Minecraft 1.14 to 1.18.1 start with safe log settings against Log4Shell.
- Shows the live game log and, if the game does not start, a short reason.

## Sign-in and privacy

- You sign in on Microsoft's own page in your browser. The launcher never sees your password.
- It only uses the sign-in to get your player name and to check that you own Minecraft: Java Edition.
  **You cannot play without an account that owns the game.**
- The sign-in is stored on your PC only, encrypted for your Windows user, and removed when you sign out.
- When it opens, the launcher asks GitHub for its newest version number and Mojang for your skin.
- No ads, no tracking, no server of our own. The code is in [`src-tauri/src/auth.rs`](src-tauri/src/auth.rs).

## Build

Windows only for now. Needs Rust (stable), Node.js and the Visual Studio C++ build tools.

```
npm install
npm run dev      # run
npm run build    # installer in src-tauri/target/release/bundle/nsis
```

Rust + Tauri 2, and a plain HTML/CSS/JS page without a framework. Everything it installs is in
`%APPDATA%\PulseClient`. The library and mod lists for 1.12.2 come from `tools/make_1122.py`;
`tools/check_ui.py` compares the mod list on the page with the packs.

## Feedback

Please use [Issues](../../issues). Pull requests are not accepted at the moment.
See [LICENSE](LICENSE) for what you may do with the code.

PulseClient is not an official Minecraft product and is not approved by or associated with Mojang or Microsoft.
