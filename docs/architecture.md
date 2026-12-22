# Architecture

The target design. Mark a section *built* once code exists. Decisions with their reasons live in [adr/](adr/).

## One command, three roles

| Role | Command | Runs |
| --- | --- | --- |
| Launcher | `rampe` with the UI feature, or `Rampe.app` | on the person's computer, only while open |
| Server | `rampe serve` | on the build machine, long-running, bound to loopback |
| CLI | `rampe publish`, `releases`, `runs`, `storage`, `source`, … | on either |

`rampe-core` holds the model, manifest, signatures, store, sources, runs and cleanup, with no UI or HTTP server. `rampe-server` and `rampe-ui` are thin layers on it. The `rampe` binary joins them. The UI is a Cargo feature, so a server build links no graphics libraries.

There is no background service on the launcher's computer. Window and CLI share one store and coordinate through file locks.

## Manifest

`rampe.toml` describes how to build and run an app. The publisher reads it. The launcher only reads the signed release made from it.

```toml
[app]
id = "sunward"
name = "Sunward Court"

[build.macos-arm64]              # run by `rampe publish`, on the publishing machine
command = ["tools/package", "sunward", "macos-arm64"]
output = "dist/sunward-macos-arm64"

[[action]]
id = "play"
label = "Play"
[action.run.macos-arm64]
command = ["Sunward.app/Contents/MacOS/Sunward"]

[[variant]]
id = "garden"
label = "Painted garden"
args = ["look=garden"]

[source]                         # optional, how a launcher may build it itself
build = ["tools/islands", "build"]
[source.run]
play = ["tools/islands", "solo"]
```

Targets are `macos-arm64`, `linux-x86_64`, and so on. Commands are argument lists, never shell strings. Paths stay inside the payload.

## Release and signature

A release is a JSON document plus a detached Ed25519 signature over its exact bytes with a fixed context prefix. It names every payload by SHA-256 and size, so the signature covers the files too.

- The **publisher** signs, in the CLI. The server never holds the private key and only stores and serves.
- A launcher **verifies** the signature against the keys pinned for that source, checks the app and format, then verifies each file's hash while downloading. Failure means the release is listed as refused with a reason, never as playable.
- `rampe server invite` prints a link, `rampe://source?url=…&key=…`. The key travels in the link, not from the server it describes. The launcher shows name, address and fingerprint and asks before adding.
- Sources without Rampe signatures (a plain git branch, GitHub releases made elsewhere) are possible, but the user picks *unsigned* explicitly and the UI keeps saying so.

What this does not cover: whoever controls the build machine's account can publish. A server that withholds or replays old releases is visible only through dates.

## Build server

State is a directory, not a database: releases, content-addressed blobs, reports. `rampe publish` writes into it on the same machine under a lock. **There is no network route that publishes.**

HTTP on loopback, published to the tailnet with `tailscale serve`. Requests need the configured Tailscale login. Without a configured login the server refuses to start, except with an explicit development flag. Routes: list and read releases, download blobs with range requests, upload a report, read storage, delete or pin a release, and one human-readable page per release that links into the launcher.

## Launcher states

For this computer each release is one of: ready · available to download · needs building, allowed · needs building, not allowed · not for this platform · expired · refused.

Preparing in the background is a per-app setting: nothing, the newest release, or all. It downloads builds. It builds source only where building is allowed.

## Runs and reports

A run gets its own directory and the environment variables `RAMPE_RUN_DIR`, `RAMPE_RUN_ID`, `RAMPE_APP`, `RAMPE_RELEASE` and `RAMPE_VARIANT`. Rampe records output, exit status and times. Anything the app writes to `RAMPE_RUN_DIR` belongs to the report, up to a size limit. Reports from a build server's releases go back on exit unless turned off. Failed uploads wait and retry. Agents read them with `rampe runs list|show|wait --json`.

## Storage

Both sides use the same store layout and the same policy: keep the newest N releases per app, keep anything younger than D days, stay under a total size, never remove what is pinned, running or being downloaded. Expiring removes payloads and keeps the release record and its reports. Removal always follows references, so shared files survive. The storage view covers this computer and every linked server.
