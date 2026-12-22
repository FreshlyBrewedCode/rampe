# Architecture

The target design. Mark a section *built* once code exists. Decisions with their reasons live in [adr/](adr/).

## One command, three roles

| Role | Command | Runs |
| --- | --- | --- |
| Launcher | `rampe` with the UI feature, or `Rampe.app` | on the person's computer, only while open |
| Server | `rampe serve` | on the build machine, long-running, bound to loopback |
| CLI | `rampe publish`, `releases`, `runs`, `storage`, `source`, … | on either |

`rampe-core` holds the model, manifest, signatures, store, sources with the client of a build server, runs and cleanup, with no UI or HTTP server. `rampe-server` and `rampe-ui` are thin layers on it. The `rampe` binary joins them. The UI is a Cargo feature, so a server build links no graphics libraries.

There is no background service on the launcher's computer. Window and CLI share one store and coordinate through file locks.

## Manifest

*Built, except for publishing `[source]`.*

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
env = { LOOK_QUALITY = "high" }

[source]                         # optional, how a launcher may build it itself
build = ["tools/islands", "build"]
[source.run]
play = ["tools/islands", "solo"]
```

- **Ids** are 1 to 64 of `a-z`, `0-9` and `-`. They become directory names. **Targets** are `linux-arm64`, `linux-x86_64`, `macos-arm64` and `macos-x86_64`.
- **Commands are argument lists**, never shell strings.
- **`output` is a directory**, and its *contents* are the payload. For a Mac app, the `.app` lies inside it. `command` can be left out if something else fills the directory.
- **Paths start at the manifest's directory**, and build commands run there. A program with a `/` is a file below it, a bare name such as `cargo` comes from `PATH`. An action's program is always a file in the payload, also as a bare name. No path is absolute or contains `.` or `..`.
- **An action runs in the payload's directory.** The first action that runs on a platform is its default. A variant's `args` go after the action's own, its `env` can't set `RAMPE_*`.
- Every action target needs a `[build.<target>]` and every build needs an action.
- **Several apps in a repository** are several manifests with any file name, chosen with `--manifest`. Keep them where their paths can start, usually the repository root.
- Unknown keys are errors.

`[source]` is checked. Publishing it comes with local builds in wave 2, until then `rampe publish` says that it is left out.

## Release and signature

*Built, except for unsigned sources.*

A release is a JSON document plus a detached Ed25519 signature over its exact bytes with a fixed context prefix. It names every payload by SHA-256 and size, so the signature covers the files too.

```json
{
  "format": 1,
  "app": { "id": "sunward", "name": "Sunward Court" },
  "release": "20261222-101500-a1b2c3",
  "version": "3e4942a606", "title": "Warmer light", "notes": "",
  "created": "2026-12-22T10:15:00.123Z",
  "commit": { "id": "3e4942a6061c58eae7bf0fa2ccf1eddc70cb0897", "dirty": false },
  "actions": [{ "id": "play", "label": "Play", "run": { "macos-arm64": { "command": ["Sunward.app/Contents/MacOS/Sunward"] } } }],
  "variants": [{ "id": "garden", "label": "Painted garden", "args": ["look=garden"], "env": {} }],
  "payloads": [{ "kind": "build", "target": "macos-arm64", "sha256": "…", "size": 123, "unpacked_size": 456 }]
}
```

- `format` rises with every change of shape, and a reader refuses unknown fields. An older launcher then says "update Rampe" instead of ignoring something it should have honoured.
- The signature file is `{"key": "<fingerprint>", "signature": "<hex>"}`. The signed bytes are `rampe release v1`, a zero byte and the record. The fingerprint is the first 16 bytes of the public key's SHA-256. It only helps to find the key among the trusted ones.
- The **publisher** signs, in the CLI. The server never reads the private key and only stores and serves.
- A launcher **verifies** the signature against the keys pinned for that source, then that the record is for the app and release id it asked for, then each file's size and hash. Failure means the release is listed as refused with a reason, never as playable.
- In code this is a chain of types: `TrustedSource` → `Release` → `Build` → `Running`. Each can only be made from the one before, so an unverified release can't be started by mistake.
- `rampe server invite` prints a link, `rampe://source?url=…&key=…&name=…`. The key travels in the link, not from the server it describes. The launcher shows name, address and fingerprint and asks before adding.
- Sources without Rampe signatures (a plain git branch, GitHub releases made elsewhere) are possible, but the user picks *unsigned* explicitly and the UI keeps saying so.

What this does not cover: whoever controls the build machine's account can publish. A server that withholds or replays old releases is visible only through dates. An app that changes its own unpacked files changes them for later runs of that build.

**Keys.** One publishing key per machine, in the store under `keys/` (directory 0700, `publish.key` 0600). Rampe refuses a key file that other users can read, and never replaces a key. Rotation is not solved yet.

### Payload archives

*Built.* A payload is a tar inside zstd. The same files give the same bytes, so unchanged builds share one file. It keeps the executable bit and symbolic links, because a Mac app's code signature depends on them, and drops owners, times and other modes. Extended attributes are not kept.

Packing refuses links that leave the payload or lead nowhere, and anything that is no file, directory or link. Unpacking checks the hash first, then accepts only what packing makes. It refuses absolute paths, `.` and `..`, hard links, devices, two entries for one path, files whose directory didn't come first, and more or fewer bytes than the signed `unpacked_size`. Links are created last, so nothing is written through one, and each must lead to something inside.

## Sources

*The local directory and build servers are built.* A `Source` lists release ids and fetches a record with its signature, or a payload by hash. It checks nothing. `TrustedSource` pairs it with an id and the keys pinned for that source, and is the only way to a verified release. The source `local` is what was published into the store on this machine, trusted through its own key. GitHub releases and git branches become further implementations.

A build server is added with its address and key and gets a name on this computer, in `sources/<name>.toml`. The name also names the directory of its releases, so a key never counts for anything but its own source. Removing a source removes its releases and keeps its runs.

- **Syncing** asks for the names, fetches the records that aren't here yet, verifies them and keeps those that hold. Refused ones are reported each time and never kept. A release that is here is not asked for again, because it can't change. Everything else works offline from what was synced.
- **Files stay on the server** until somebody fetches or runs the release. A download that breaks off goes on where it stopped. The whole file is checked before it counts, and if an earlier part was damaged, it is downloaded once more from the start.
- **What the server lost** is `expired`. A release that is neither there nor here any more disappears from the list.
- **The client trusts nothing.** Everything it reads has a limit in size and time, redirects are never followed, proxies aren't used, and plain `http` is accepted only for this computer. Certificates are checked against the public roots.

### Links

*Built.* `rampe://source?url=…&key=…&name=…` adds a build server, `rampe://release?key=<fingerprint>&app=…&release=…` shows a release. The fingerprint says which source is meant, because every launcher names its sources itself. A link with an unknown, missing or repeated part is refused. No link starts anything or trusts anybody: a person presses Play, and a person confirms a build server.

## Build server

*Built.* [server.md](server.md) says how to run it and lists the routes.

State is the store below, a directory and not a database. `rampe publish` writes into it on the same machine under a lock. **There is no network route that publishes.** The server hands out names, signed records and payload files exactly as they are. It never reads the private key.

It refuses to listen on anything but loopback. `tailscale serve` in front of it speaks TLS and adds `Tailscale-User-Login`. Every route, also an unknown one, needs exactly one such header with an allowed login. Without an allowed login the server refuses to start, except with `--unauthenticated-for-development`. The header is only as good as the machine: whoever has an account on it can reach the port and claim any login.

**Downloads** are files besides the releases, such as the launcher's own app for a computer without Rampe. They are put there with a local command, have no signature, and are protected only by the tailnet and the login. [server.md](server.md#hand-out-the-launcher) says what that means.

**Changes** are noticed by asking. The list of names has a token, and asking for the list *after* that token is answered when the list changes, or after 25 seconds. The server looks twice a second while somebody waits, so there is nothing to notify when something is published, removed or cleaned up.

**In code** it is hyper with a small tokio runtime, only inside `rampe-server`. Paths are compared literally: nothing in them is ever decoded, because no id or hash needs it. The client in `rampe-core` is ureq, which blocks like the rest of the core.

**Changes over the network** are reports, pinning and removing for what was published there, and cleaning up the store by its own policy. The login alone doesn't allow them: any web page in a browser on the user's device can send requests that `tailscale serve` labels with the user's login. So a change needs a header of its own and a content type that a page can't send without asking first, the server never answers such a question, and a request that says which page it comes from is refused. Every change goes into `changes.log` with time and login, and if that can't be opened, nothing is changed.

## Launcher

*Built.* [ui.md](ui.md) says how it is made, tested and packaged.

One window with Releases, Runs and Storage, on GPUI. It is a layer over `rampe-core`: an engine without GPUI reads the store and the build servers on its own threads and hands the view plain data, and the view hands back what a person asked for. Another process that changes the store is noticed in about a second. One window per store. A second start gives its link to the first and ends.

The window ends its apps when it closes, after asking. Runs that were started elsewhere are shown and can't be stopped from it.

### States

*Built, except for building.* For this computer each release is one of: ready · available to download · needs building, allowed · needs building, not allowed · not for this platform · expired · refused.

Preparing in the background is a per-app setting: nothing, the newest release, or all. It downloads builds. It builds source only where building is allowed.

## Runs and reports

*Built.*

A run gets its own directory and the environment variables `RAMPE_RUN_DIR`, `RAMPE_RUN_ID`, `RAMPE_APP`, `RAMPE_RELEASE` and, with a variant, `RAMPE_VARIANT`. Other `RAMPE_*` variables are removed. Standard input is empty.

Rampe records output, exit status and times. The log keeps the first and last 4 MiB of standard output and error together. Anything the app writes to `RAMPE_RUN_DIR` belongs to the report, up to 256 MiB and 1000 files in order of name. What goes over, and anything that isn't a plain file, is deleted when the run ends and listed as dropped.

An app runs in its own process group. Stopping sends SIGTERM to the group and SIGKILL after five seconds. **If the launcher is killed**, the app keeps running and its run still counts as running, because the app itself holds the run's lock as its standard input. When it ends, the run is `lost`: log and files are there, the exit status isn't.

### Reports

The report of a run is its record, log and files. It goes back to the build server of the release when the run ends, and to nobody else: the source must still have the key that signed the release. `run --no-report` or `reports = false` in the source's file keeps it here. The window holds a report back for a while so that the note can go with it, see [ui.md](ui.md#behaviour-worth-knowing). A note can be changed once the run has ended, but the server keeps what it got first. Each run says what became of its report: `off`, `unsent`, `sent` or `failed` with the reason. What failed because the server was away goes with the next run or sync. What the server doesn't want is not tried again by itself.

On the wire it is one line of JSON with the record and the length of the log, then the log and the files one after another. There is no archive to unpack, and all names and sizes are checked before anything is written. The limits are those of a run, 8 MiB of log, 256 MiB and 1000 files. Links are not followed, also not those that appear after the run ended.

The server keeps a report as a run of its own release, marked with `received`: when, and from which login. It appears at once or not at all. The first one with a run's id stays, a second one changes nothing. Agents read reports with `rampe runs list|show|wait --json`. Text from other computers is printed without control characters.

## Storage

*Built.*

Both sides use the same store layout and the same policy.

```
format                              layout version
lock                                held while something is added or removed
policy.toml                         optional, see below
server.toml                         optional, whom `rampe serve` answers
sources/<source>.toml               a build server: its address and pinned keys
keys/publish.key, publish.pub       only where something is published
releases/<source>/<app>/<release>/  release.json, release.sig, and the markers `pinned`,
                                    `lease` and `expired` (the server lost the files)
blobs/<sha256>                      payloads as published or downloaded
partial/<sha256>                    downloads that aren't complete
builds/<sha256>/                    the same, unpacked
runs/<run>/                         run.json, output.log, files/, lock. Also received reports
downloads/<name>                    offered besides releases, unsigned, never cleaned up
changes.log                         what was changed over the network
tmp/                                work in progress, each with its own lock
```

Releases are kept per source, because a key is trusted per source. Payloads are shared, because their name proves their content.

**Crashes.** Everything appears by renaming something finished into place, and disappears by renaming it into `tmp`. Files are synced before that. A crash leaves garbage in `tmp`, an unfinished download or a payload without a release at worst, and the next command or cleanup removes it. Locks are file locks of the operating system, which end with their process.

**Policy.** A release keeps its files if it is among the newest `keep_newest` of its app or younger than `keep_days`. If the store is larger than `max_total_mb` after that, the oldest of these go too, except the newest of each app. Pinned releases and those that are running, being fetched or unpacked always stay. The defaults are 5, 14 and 20000. Cleanup runs when asked, with `rampe storage clean`. It also removes downloads that nobody is working on.

Expiring removes payloads and keeps the release record and its reports. Removal always follows references, so shared files survive. A record that can't be read hides which files it needs, so until it is removed no unreferenced file goes. Runs have a size limit each but no lifetime yet, and that includes received reports.

The storage view covers this computer and every linked server. Each keeps its own policy: a launcher can ask a server to show its usage, pin, remove or clean up, but not change how long it keeps things.
