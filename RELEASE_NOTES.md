# Moodify 0.1.7

## What’s new

- Shared-element transitions: cards and search-history rows morph into the page hero cover and back, with a matching reverse morph on Back/Forward and no fallback-cover flash.
- Smoother pages: restored slide transitions after morphs, animated hero reveals, a spinner that fades in and out when data is missing, and search-history morphs.
- Stable Home: switching Home facets or navigating back no longer flashes a stale Home layer or swaps the whole feed in place; Home refreshes in the background while you are on another page.
- Smooth sidebar: active pill, icons, labels, Settings, and saved playlists fade between active and inactive states instead of snapping.
- System tray everywhere: Linux uses StatusNotifierItem/DBusMenu and macOS uses a native menu bar item, alongside the existing Windows tray. Restoring from the tray replays the startup reveal animation.
- More reliable Windows startup: DX12 is preferred with Vulkan and WARP/software fallbacks; startup failures now show a native error dialog and write `startup-error.log`.

## Updating from 0.1.6

Choose **Update Now** when prompted or open **Settings → Check for updates**.

## Downloads

| Platform | Files |
| --- | --- |
| Windows x64 | `Rustify-0.1.7-windows-x86_64-Setup.exe` (installer) or `Rustify-0.1.7-windows-x86_64.exe` (portable) |
| macOS 12+ (Apple Silicon and Intel) | `Rustify-0.1.7-macos-universal.dmg` or `.zip` |
| Linux x86_64 (glibc 2.39+) | `.deb`, `.rpm`, Arch `.pkg.tar.zst`, AppImage, `.tar.gz`, or the standalone binary |
| NixOS / Nix | `nix run github:Davidonchik/rustify` or `nix profile install github:Davidonchik/rustify` |

The macOS app is ad-hoc signed. See the [macOS guide](https://github.com/Davidonchik/rustify/blob/v0.1.7/MACOS.md#running-on-a-mac) for first-launch instructions.

[Full changelog](https://github.com/Davidonchik/rustify/compare/v0.1.6...v0.1.7) · [License and third-party resources](https://github.com/Davidonchik/rustify/tree/v0.1.7#license-and-third-party-resources)
