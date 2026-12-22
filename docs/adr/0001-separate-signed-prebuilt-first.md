# 0001 · A separate, signed, build-first launcher

2026-12-22 · accepted

## Context

The co-op game exploration has a working launcher: a Python service that fetches git revisions from GitHub and builds them on the Mac, with a web page in a Tauri window. It proved the loop. It is tied to that repository, can only play pushed work, needs Rust and Godot on every machine and encodes which game to start in a one-line commit. The user wants something general: apps with several kinds of release source, and a build server on the dev VM reached over Tailscale.

## Decision

1. **Own repository**, private for now. Apps carry a manifest and nothing else.
2. **Rust, one command.** UI in [GPUI](https://gpui.rs/) as a Cargo feature, so the server stays free of graphics libraries. "One binary" means one per platform.
3. **Builds are made where the work happens** and downloaded. Building source on the launcher's machine is opt-in per source.
4. **Signed from the first release.** Ed25519, key pinned when a source is added, signing separate from serving.
5. **Publishing is local to the build machine.** No network route accepts a release.
6. **No daemon on the launcher's computer.** The server's release page replaces the loopback links.

## Consequences

- GPUI is pre-1.0 and changes between releases. Pin exact versions and keep logic out of the UI crate.
- There is no browser version of the full UI. The server's release page covers reading on a phone.
- Mac binaries need a Mac or a hosted macOS runner. The build machine can't produce them.
- The earlier launcher stays installed and unchanged until this one covers what it is used for.
