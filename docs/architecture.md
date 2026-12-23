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
default_variant = "garden"       # optional, used when nobody chooses
[action.run.macos-arm64]
command = ["Sunward.app/Contents/MacOS/Sunward"]

[[action]]
id = "bench"
label = "Benchmark"
hidden = true                    # optional, only for `rampe run --action bench`
requires_variant = true          # optional, makes no sense without one
[action.run.macos-arm64]
command = ["Sunward.app/Contents/MacOS/Sunward", "bench"]

[[variant]]
id = "garden"
label = "Painted garden"
args = ["look=garden"]
env = { LOOK_QUALITY = "high" }

[[variant]]
id = "long"
label = "Ten minutes"
actions = ["bench"]              # optional, all actions if left out
args = ["minutes=10"]

[source]                         # optional, how a launcher may build it itself
build = ["tools/islands", "build"]
[source.run]
play = ["tools/islands", "solo"]
```

- **Ids** are 1 to 64 of `a-z`, `0-9` and `-`. They become directory names. **Targets** are `linux-arm64`, `linux-x86_64`, `macos-arm64` and `macos-x86_64`.
- **Commands are argument lists**, never shell strings.
- **`output` is a directory**, and its *contents* are the payload. For a Mac app, the `.app` lies inside it. `command` can be left out if something else fills the directory.
- **Paths start at the manifest's directory**, and build commands run there. A program with a `/` is a file below it, a bare name such as `cargo` comes from `PATH`. An action's program is always a file in the payload, also as a bare name. No path is absolute or contains `.` or `..`.
- **An action runs in the payload's directory.** The first action that runs on a platform and isn't hidden is its default. A variant's `args` go after the action's own, its `env` can't set `RAMPE_*`.
- **`default_variant`** is what an action starts with when nobody chooses, in the CLI and in the window. Such an action never runs without a variant. **`requires_variant`** without a default means that somebody has to choose: the CLI refuses and lists the variants, the window has Play only after a pick.
- **`actions` of a variant** limits it to these actions. Choosing it for another one is an error.
- **A hidden action** is for agents and scripts. The window and the server's page don't show it, `releases show` does. Each platform needs one that isn't hidden. Otherwise people would be offered a build with nothing to press.
- These must fit together: a default that exists and is for its action, variants for actions that exist, at least one variant where one is required. Publishing for only some of the targets leaves out the actions that don't run there, and what is only for them.
- Every action target needs a `[build.<target>]` and every build needs an action.
- **Several apps in a repository** are several manifests with any file name, chosen with `--manifest`. Keep them where their paths can start, usually the repository root.
- Unknown keys are errors.

`[source]` is checked. Publishing it comes with local builds in wave 2, until then `rampe publish` says that it is left out.

**The app's own revision** is not in the manifest, because it changes with each release: `rampe publish --revision REV`. The commit in a release is that of the manifest's directory, which may be a repository that only packages the app. A revision is one line of at most 100 characters without any that change how text is shown or that can't be seen. In a title or a note such characters are allowed, and the CLI prints a mark in their place. It is for people, nothing is looked up by it.

## Release and signature

*Built, except for unsigned sources.*

A release is a JSON document plus a detached Ed25519 signature over its exact bytes with a fixed context prefix. It names every payload by SHA-256 and size, so the signature covers the files too.

```json
{
  "format": 2,
  "app": { "id": "sunward", "name": "Sunward Court" },
  "release": "20261222-101500-a1b2c3",
  "version": "3e4942a606", "title": "Warmer light", "notes": "",
  "created": "2026-12-22T10:15:00.123Z",
  "commit": { "id": "3e4942a6061c58eae7bf0fa2ccf1eddc70cb0897", "dirty": false },
  "revision": "dusk-study 4f2a1c9",
  "actions": [{ "id": "play", "label": "Play", "default_variant": "garden", "run": { "macos-arm64": { "command": ["Sunward.app/Contents/MacOS/Sunward"] } } }],
  "variants": [{ "id": "garden", "label": "Painted garden", "args": ["look=garden"], "env": {} }],
  "payloads": [{ "kind": "build", "target": "macos-arm64", "sha256": "…", "size": 123, "unpacked_size": 456 }]
}
```

- `format` rises with every change of shape, and a reader refuses unknown fields. An older launcher then says "update Rampe" instead of ignoring something it should have honoured. It keeps nothing of such a release, so after an update the next sync brings it.
- **Format 2** added `revision`, `default_variant`, `requires_variant` and `hidden` of an action, and `actions` of a variant. They are left out where they aren't used. A release that uses none of them is written as format 1, byte for byte as before, so launchers that weren't updated go on reading it. Readers accept both, and refuse a format 1 record that has one of the new fields, whatever its value.
- **The reader checks what the publisher checks.** The signature says who made a record, not that it makes sense, and another program may have made it. A record whose parts don't fit together, by the rules of the [manifest](#manifest), is refused like one with a bad signature. In every format each build has an action and each action a build for all its platforms. A list of values where an object with named fields belongs is refused too.
- The signature file is `{"key": "<fingerprint>", "signature": "<hex>"}`. The signed bytes are `rampe release v1`, a zero byte and the record. This prefix stays the same for every `format`: it only keeps signatures for releases apart from signatures for anything else, and the format is in the signed bytes already, so nobody can pass one off as another. With a new prefix, older launchers would say that the record was changed after signing instead of asking for an update. The fingerprint is the first 16 bytes of the public key's SHA-256. It only helps to find the key among the trusted ones.
- The **publisher** signs, in the CLI. The server never reads the private key and only stores and serves.
- A launcher **verifies** the signature against the keys pinned for that source, then that the record is for the app and release id it asked for, then each file's size and hash. Failure means the release is listed as refused with a reason, never as playable.
- In code this is a chain of types: `TrustedSource` → `Release` → `Build` → `Running`. Each can only be made from the one before, so an unverified release can't be started by mistake.
- `rampe server invite` prints a link, `rampe://source?url=…&key=…&name=…`. The key travels in the link, not from the server it describes. The launcher shows name, address and fingerprint and asks before adding.
- Sources without Rampe signatures (a plain git branch, GitHub releases made elsewhere) are possible, but the user picks *unsigned* explicitly and the UI keeps saying so.

What this does not cover: whoever controls the build machine's account can publish. A server that withholds or replays old releases is visible only through dates. **An app runs as the user, without a sandbox.** It can change whatever the user can: its own unpacked files, those of other releases and sources, the pinned keys in `sources/`, and on a build machine the publishing key. So the signature says who made what is started, not that it is harmless. Trust a source only as far as you would run its programs by hand.

**Keys.** One publishing key per machine, in the store under `keys/` (directory 0700, `publish.key` 0600). Rampe refuses a key file that other users can read, and never replaces a key. Rotation is not solved yet.

### Payload archives

*Built.* A payload is a tar inside zstd. The same files give the same bytes, so unchanged builds share one file. It keeps the executable bit and symbolic links, because a Mac app's code signature depends on them, and drops owners, times and other modes. Extended attributes are not kept.

Packing refuses links that leave the payload or lead nowhere, and anything that is no file, directory or link. Unpacking checks the hash first, then accepts only what packing makes. It refuses absolute paths, `.` and `..`, hard links, devices, two entries for one path, files whose directory didn't come first, and more or fewer bytes than the signed `unpacked_size`. Links are created last, so nothing is written through one, and each must lead to something inside.

## Sources

*The local directory and build servers are built.* A `Source` lists release ids and fetches a record with its signature, or a payload by hash. It checks nothing. `TrustedSource` pairs it with an id and the keys pinned for that source, and is the only way to a verified release. The source `local` is what was published into the store on this machine, trusted through its own key. GitHub releases and git branches become further implementations.

A build server is added with its address and key and gets a name on this computer, in `sources/<name>.toml`. The name also names the directory of its releases, so a key never counts for anything but its own source. Removing a source removes its releases and keeps its runs.

The same file says whether reports go there. What is [prepared](#launcher) of its apps is in a file of its own, `prepare/<name>.toml`, with `new_apps` and a table `[apps]` that has an entry for each app that differs. Both belong to one computer and one source, and go when the source goes. `rampe source set` and the window change them. The address and the keys can't be changed, only removed and added again after the question.

- **`sources/<name>.toml` never gets another field.** Every version of Rampe reads it and refuses a field that it doesn't know, and with it the whole store. An older one doesn't look at `prepare/` and works as before. A few builds before this was decided wrote `prepare` and `prepare_new_apps` into the source file. They are moved when the store is opened.
- **`prepare/<name>.toml` repeats the address and the keys.** An older Rampe can remove a source and give its name to another server without knowing this file. For any other server it counts as nothing.
- **There is a file only while something is prepared.** One that can't be read prepares nothing and stops nothing else.

**Renaming a source** takes its releases and runs along. The name is the directory of its releases and is recorded in each run, so the runs are rewritten: a run that kept the old name would lose its release, and its note would have nowhere to go. A run is only rewritten if the key in it is one of the source's, because an earlier source may have had the same name.

- It is refused if the name is taken, is `local`, or still has releases of an earlier source: no key counts for those now, and this one must not start to. It is also refused while a release of the source runs or is being fetched, because whoever does that knows it by the old name. And it is refused if anything else lies where the releases have to go, such as a `.DS_Store`, with the path of it.
- It takes several steps, so `rename.json` says so before the first one. After a crash whoever next locks the store does the rest. The releases move before the source file does. In between they have no key and are refused, never trusted by a wrong one.
- No step is left out. If one can't be done before the source file has moved, all of it is taken back and the rename fails. After that only the runs are left, and `rename.json` stays until they are done.

**A name can belong to another server a moment later**, by a rename or by removing and adding. A question to a server can be open for minutes, and a download can be about to begin. So whoever keeps, marks or removes something because of what a server said looks under the store lock whether the source still has this name, address and keys, and otherwise changes nothing. Following it ends then, in the window and in `rampe watch`; the window follows it under its new name. A download checks the keys the same way before it writes a record, so an old name doesn't come back.

- **Syncing** asks for the names, fetches the records that aren't here yet, verifies them and keeps those that hold. Refused ones are reported each time and never kept. A release that is here is not asked for again, because it can't change. Everything else works offline from what was synced.
- **Files stay on the server** until somebody fetches or runs the release. A download that breaks off goes on where it stopped. The whole file is checked before it counts, and if an earlier part was damaged, it is downloaded once more from the start.
- **What the server lost** is `expired`. A release that is neither there nor here any more disappears from the list.
- **It always ends.** One sync takes at most ten minutes and 10,000 new releases. What it has by then is kept, and the next one goes on. A server that says "nothing changed" to somebody who knows nothing is reported as broken.
- **The client trusts nothing.** Everything it reads has a limit in size and time, redirects are never followed, proxies aren't used, and plain `http` is accepted only for this computer. Certificates are checked against the public roots.

### Links

*Built.* `rampe://source?url=…&key=…&name=…` adds a build server, `rampe://release?key=<fingerprint>&app=…&release=…` shows a release. The fingerprint says which source is meant, because every launcher names its sources itself. A link with an unknown, missing or repeated part is refused. No link starts anything or trusts anybody: a person presses Play, and a person confirms a build server.

## Build server

*Built.* [server.md](server.md) says how to run it and lists the routes.

State is the store below, a directory and not a database. `rampe publish` writes into it on the same machine under a lock. **There is no network route that publishes.** The server hands out names, signed records and payload files exactly as they are. It never reads the private key.

It refuses to listen on anything but loopback. `tailscale serve` in front of it speaks TLS and adds `Tailscale-User-Login`. Every route, also an unknown one, needs exactly one such header with an allowed login. Before that, the request must be for a name that the server knows, which is this computer's own or `public_url`, so that no web page can reach it under another one. Without an allowed login the server refuses to start, except with `--unauthenticated-for-development`. The header is only as good as the machine: whoever has an account on it can reach the port and claim any login.

**Downloads** are files besides the releases, such as the launcher's own app for a computer without Rampe. They are put there with a local command, have no signature, and are protected only by the tailnet and the login. [server.md](server.md#hand-out-the-launcher) says what that means.

**Changes** are noticed by asking. The list of names has a token, and asking for the list *after* that token is answered when the list changes, or after 25 seconds. The server looks twice a second while somebody waits, so there is nothing to notify when something is published, removed or cleaned up.

**In code** it is hyper with a small tokio runtime, only inside `rampe-server`. Everything that a request can make expensive is bounded, see [server.md](server.md#routes). Paths are compared literally: nothing in them is ever decoded, because no id or hash needs it. The client in `rampe-core` is ureq, which blocks like the rest of the core.

**Changes over the network** are reports and the notes about them, pinning and removing for what was published there, cleaning up the store by its own policy, and changing that policy where `server.toml` allows it ([Storage](#storage)). The login alone doesn't allow them: any web page in a browser on the user's device can send requests that `tailscale serve` labels with the user's login. So a change needs a header of its own and a content type that a page can't send without asking first, the server never answers such a question, and a request that says which page it comes from is refused. Every change goes into `changes.log` with time and login before it happens, and its result after. If the first can't be written, nothing is changed.

## Launcher

*Built.* [ui.md](ui.md) says how it is made, tested and packaged.

One window with Releases, Runs, Storage and Settings, on GPUI. It is a layer over `rampe-core`: an engine without GPUI reads the store and the build servers on its own threads and hands the view plain data, and the view hands back what a person asked for. Another process that changes the store is noticed in about a second. One window per store. A second start gives its link to the first and ends.

The window ends its apps when it closes, after asking. Runs that were started elsewhere are shown and can't be stopped from it.

**Rampe updates itself without knowing it.** Its own repository has a manifest, and the action of such a release is a program that replaces the app and restarts it ([how](ui.md#a-new-version)). No code in the crates knows that app, where it is installed or how. What they contribute is general: a release says what it is, a run reports what happened, and `rampe quit` lets any program close the window the way a person would. An Apple event or a signal would skip its question and the last reports, and an Apple event may need a permission.

**Settings** has what a person decides for this computer: which build servers it trusts, what is prepared, and cleanup, here and on each server that allows it. Everything in it is saved as soon as it is changed and lies in files of the store that the commands change too, so the window has no settings of its own. Changes are made one after the other in the order of the clicks, so the last click counts. What couldn't be saved is said, with the reason, and stays in its field for another attempt. When a server can't be reached, its last known policy stays on the page. A link that is pasted there goes the way of one from outside, with the same question and the same refusals.

### States

*Built, except for building.* For this computer each release is one of: ready · available to download · needs building, allowed · needs building, not allowed · not for this platform · expired · refused.

**Preparing in the background** is a setting per app: nothing, the newest release, or all that the server still has. *Built for builds.* Source will only be built where building is allowed. A window that is open does it, or `rampe sync --prepare` once. `rampe-core` decides what comes next (`Store::look_ahead`), the same for both. A prepared release is downloaded, checked and unpacked in the same way as for somebody who presses Play, so that this press then starts it at once. Nothing is ever started.

- **Only what stays.** What the next cleanup would remove isn't downloaded, and neither is what a person removed from this computer by hand. The latter is a marker in the store, and goes when somebody downloads the release.
- **Not what somebody stopped.** A download that a person stopped is left alone until somebody asks for that release again, or the window is opened again.
- **Never over `max_total_mb`**, counting the release packed and unpacked. What is pinned or was used lately counts here too, because it fills the disk all the same. If the store [cleans up by itself](#storage), that happens first and makes room, but only at the cost of older releases. Otherwise the release stays on the server, and the window says why.
- **Never into the last free space of the disk.** After the release, packed and unpacked, 2 GB or a tenth of the disk have to stay free, whichever is less. A tenth of a large disk is more than anybody needs, and 2 GB are half of a small one. Otherwise it waits, and the window looks again ten minutes later. Whoever asks for a release themselves is only warned.
- **It is nobody's until somebody wants it.** Preparing doesn't count as [fetched or run](#storage), so what was only prepared is the first to make room for something newer. A press on Download or Play makes it count.
- **One at a time, and last.** The window waits until nothing has changed for four seconds. It stops at once when somebody presses Play or Download, or while anything runs on this computer, and goes on from there later. A download takes network, disk and processor for its hash. Whether a game stutters from that depends on the game, and Rampe knows nothing about the game, so it never downloads while one runs. A download that a person asked for goes on, as before.
- **A failure** rests for a minute, then twice as long each time, up to an hour. It is one release that rests, or all of a server that can't be reached. Nothing is asked of a server while it doesn't answer at all. `sync --prepare` doesn't wait: it leaves the rest of a server that can't be reached, and everything after an error of the disk, and names what it left.

## Runs and reports

*Built.*

A run may have extra arguments, `rampe run APP -- ARGS`. They come after those of the action and the variant, are not part of the release, and only the CLI takes them. The run records them exactly, at most 1000 with 64 KiB together. More are refused before anything is downloaded. They are only arguments: no shell reads them, and none of them can set a variable.

A run gets its own directory and the environment variables `RAMPE_RUN_DIR`, `RAMPE_RUN_ID`, `RAMPE_APP`, `RAMPE_RELEASE` and, with a variant, `RAMPE_VARIANT`. Other `RAMPE_*` variables are removed. Standard input is empty.

Rampe records output, exit status and times. The log keeps the first and last 4 MiB of standard output and error together. Anything the app writes to `RAMPE_RUN_DIR` belongs to the report, up to 256 MiB and 1000 files in order of name. What goes over, anything that isn't a plain file, and names that a report can't have (below) are deleted when the run ends and listed as dropped.

An app runs in its own process group. Stopping sends SIGTERM to the group and SIGKILL after five seconds. When the app has ended, what is left of the group gets SIGTERM once more, because a process that was just starting can have missed the first one. **If the launcher is killed**, the app keeps running and its run still counts as running, because the app itself holds the run's lock as its standard input. When it ends, the run is `lost`: log and files are there, the exit status isn't.

### Reports

The report of a run is its record, log and files. It goes back to the build server of the release when the run ends, and to nobody else: the source must still have the key that signed the release. `run --no-report` or `reports = false` in the source's file keeps it here. Each run says what became of its report: `off`, `unsent`, `sent` or `failed` with the reason. What failed because the server was away or had an error of its own goes with the next run or sync. What the server doesn't want is not tried again by itself. If reports are switched off or the source is removed while something waits, that says `off` too, because nothing will send it. It waits again if they are switched on.

It takes the files as they are when the app ends. A child process that the app leaves behind and that goes on writing is cut off there: what it writes later is in none of the reports, and a file that it was in the middle of arrives half. An app whose helpers write files has to wait for them before it ends.

**The note follows the report**, whenever it is written or changed and as often as that happens. The report waits for nobody: people write late, and in the first playtest four of five reports arrived without a note, because each went only once and nothing could follow it. So the note has a state of its own, `note_report`, with the same four words and a fifth: `server-too-old`.

- While the report hasn't arrived, the note goes with it. After that, only the note is sent. An attempt that seemed to fail can have brought the report with an earlier note, so the server says whether a report was new, and if not, the note is sent once more.
- The sender numbers the versions of a note by the time they were written, always later than the one before. The server refuses a version that is older than what it has, so two that overtake each other end with the right one. Of two with the same time the one that arrives last stays.
- A time that is more than five minutes ahead of the server's clock counts as the time of arrival. It is not refused, because the note is as good as any other and its sender could never get it through: its next versions are numbered from there. And it is not believed, because then one wrong clock would keep every later note away for years.
- A note from before this existed is sent once, because nobody knows whether its report took it along. The server ignores one that it has.
- The server takes a note only for a report from another computer, under the release that this belongs to. The release itself may be gone. It changes the note, the time it was written and `received.note`, which says when it arrived and from which login, and replaces the record in one step.
- A server from before notes could follow is a state and not a failure, because it ends with an update. Those notes are tried once with each `sync` and `runs send`, when a window opens, and when a window finds its server back after it was away, as it is for an update.
- If the server has cleaned up the report, the note fails and says so. `rampe runs send RUN` sends both again.

Whatever goes to one build server goes one after the other. A server that can't be reached ends the round for all of them. One that has an error with a single run doesn't: the others go, and the one that failed is the last of the next round.

On the wire it is one line of JSON with the record and the length of the log, then the log and the files one after another. There is no archive to unpack, and all names and sizes are checked before anything is written. The limits are those of a run, 8 MiB of log, 256 MiB and 1000 files. A note has at most 65,536 characters, an error 4096 and a file's path 512. Links are not followed, also not those that appear after the run ended.

The server keeps a report as a run of its own release, marked with `received`: when, and from which login. It appears at once or not at all. The first one with a run's id stays, a second one changes nothing. Only its note can change later. Agents read reports with `rampe runs list|show|wait --json`.

A server that is older than the launcher leaves out what it doesn't know in the record and keeps the rest. So a report with extra arguments arrives there without them. A run that had none doesn't have the field `args` at all.

**A report is data from another computer**, and whoever reads it is often an agent with a shell on the build machine.

- No part of a file's path starts with a dot or is called `HEAD`. Git runs programs that the configuration of a repository names, and a directory is a repository if it has `.git`, or `HEAD` with a few others beside it. Editors, shells and agents look for dot files too. The launcher drops such files, the server refuses a report that has them.
- Report files are never executable.
- Other files that tools act on (a `Makefile`, `CLAUDE.md`, a page with scripts) are allowed, because no list of them would be complete. **So read the files by their path, and never make their directory a working directory.** Nothing in Rampe does.
- Text is shown, in a terminal and in the window, without characters that control the terminal or change the direction of writing. In a terminal, each further line of a text with several is marked with `|`, so none can pass for a line of Rampe. With `--json` they are escaped.
- The limits are checked again when a report is read. A stored one that breaks them, or can't be read, is left out with a warning that names it, and the others are shown.

## Storage

*Built.*

Both sides use the same store layout and the same policy.

```
format                              layout version
lock                                held while something is added or removed
cleanup.lock                        held during a whole cleanup, so that there is one at a time
cleanup.json                        when the last cleanup ran, and what it freed
policy.toml                         optional, see below
server.toml                         optional, whom `rampe serve` answers and under which name
sources/<source>.toml               a build server: its address and pinned keys, and whether it
                                    gets reports
prepare/<source>.toml               only while something is prepared of its apps: what, and for
                                    which address and keys
rename.json                         only while a source gets another name
keys/publish.key, publish.pub       only where something is published
releases/<source>/<app>/<release>/  release.json, release.sig, and the markers `pinned`,
                                    `lease` (its time says when somebody last fetched or ran it),
                                    `expired` (the server lost the files) and `prepared`
                                    (got unasked, and not fetched or run since)
releases/<source>/<app>/<release>.removed
                                    somebody removed it here, so it isn't downloaded unasked
blobs/<sha256>                      payloads as published or downloaded
partial/<sha256>                    downloads that aren't complete
builds/<sha256>/                    the same, unpacked
runs/<run>/                         run.json, output.log, files/, lock. Also received reports
downloads/<name>                    offered besides releases, unsigned, never cleaned up
changes.log                         what was changed over the network, and what the server removed
                                    by itself
tmp/                                work in progress, each with its own lock
```

Releases are kept per source, because a key is trusted per source. Payloads are shared, because their name proves their content.

**Crashes.** Everything appears by renaming something finished from `tmp` into place, also a new version of a file, and disappears by renaming it into `tmp`. Only `format` is older than `tmp`: a store that crashed while it was made can have a second one with letters behind its name. Files are synced before that. A crash leaves garbage in `tmp`, an unfinished download or a payload without a release at worst, and the next command or cleanup removes it, an unfinished download after a day. Locks are file locks of the operating system, which end with their process.

**Policy.** A release keeps its files if it is among the newest `keep_newest` of its app or younger than `keep_days`. If the store without its runs is larger than `max_total_mb` after that, the oldest of these go too, except the newest of each app. Pinned releases and those that are running, being fetched or unpacked on this computer always stay. The defaults are 5, 14 and 20000. Cleanup runs when asked, with `rampe storage clean`. It also removes downloads that nobody has worked on for a day.

- **What was fetched or run in the last 24 hours stays too**, also over the size limit. Somebody wanted it, and an automatic cleanup would take it away again within seconds. What was only [prepared](#states) doesn't count: nobody has wanted it yet. This holds for every cleanup, so that a dry run tells the same as what happens. Whoever needs the room now can remove a release directly.
- **Fetched and run means here**, by the `rampe` that this store belongs to. A launcher that downloads from a build server doesn't keep the release there. If it expires there in the middle of a download, that download ends well, because the server has the file open. If it breaks off, it can't be resumed: the files are gone, and the launcher says that they have expired.
- **What only stays because it is pinned, in use or was used lately makes no other release go.** It doesn't count when the size decides whether more must go. Otherwise trying old releases would remove newer ones that nobody has tried yet. So the store can be over its limit, by what was used for up to a day, by what is pinned for as long as it is. The newest release of each app and the files offered for download do count.
- **Being over the limit is never silent.** `storage show`, `/v1/storage` and every cleanup say by how much and what keeps it there, and the server prints it once when an automatic cleanup ends that way.
- **Work in progress doesn't count towards the size**: what is in `tmp`, such as a report on its way or a build being packed, and unfinished downloads. It comes and goes, and must not make releases go.
- **The policy that counts is the one at the moment in which a cleanup decides**, not the one when somebody asked for it. That can be a while before, if another cleanup is under way.
- **An old release whose files all belong to one that stays** stays with it and isn't counted as expired.

**Automatic cleanup.** With `automatic = true` in `policy.toml` nobody has to ask. It is off by default, so nothing changes for a store that never asked for it. Agents publish many releases a day, and a build machine shouldn't fill up because nobody thought of it.

- **When** is decided in one place, `Store::clean_if_due` in `rampe-core`, for `rampe serve` and for a window alike: when a release or a file of one came in since the last cleanup, or an hour after that. The server looks every ten seconds, a window every five. `cleanup.json` holds what was there at the end of the last cleanup, so this survives a restart.
- **Not in the first ten minutes after `policy.toml` changed.** A wrong number deletes work, so there is time to put it right. A file that was moved or copied here can bring an old time along, so the time counts too at which it came here, and both for a link and for what it leads to.
- **A clock that looks wrong is asked twice.** If neither the last cleanup nor a change of the policy is within a day of now, the computer was off or its clock jumped. Then it says so, and nothing goes before another look ten minutes later, also after a restart. If the clock is right again by then, the first look is forgotten. A clock that is still wrong is believed, see [server.md](server.md#keep-it-from-filling-up).
- **After an error it waits ten minutes**, because each attempt reads the whole store.
- **What goes** is what `storage clean` would remove, with one difference: the newest release of each app stays even with `keep_newest = 0`. Otherwise a release would go right after it was published.
- **One at a time**, also across processes. An automatic one that finds another under way does nothing.
- **Nobody waits for it.** It has a thread of its own. Lists, records and downloads need no lock. A change, a report or `/v1/storage` can wait for the moment in which it decides, about half a second for 100,000 files. Deleting happens after that. A download that is under way from this server ends well.
- **Nothing goes that isn't in `changes.log` first**, with `"by": "server"`. If that can't be written, nothing is removed, also not to make room on a full disk. `rampe storage clean` on the machine isn't logged and doesn't need that.
- If the server is stopped in the middle, the next start finds a cleanup due and does the rest.

**Reports from other computers** have limits of their own, `max_reports` (1000) and `max_reports_mb` (5000) for the whole store, and never make a release go. When a new one arrives and there is no room, the oldest go, except those of pinned releases. If only such are left, the new one is refused. To keep the reports of a release, pin it. The oldest go rather than the new one, because the newest report is the one that somebody waits for. Two that arrive at the same moment can go over the limit until the next one.

Expiring removes payloads and keeps the release record and its reports. Removal always follows references, so shared files survive. A record that can't be read hides which files it needs, and one from a newer Rampe may name them in a way that this one doesn't know. So as long as there is one, a cleanup removes no payload at all. Every cleanup, `storage show` and the server's output name the record and what to do about it.

**Runs of this computer** have a size limit each but no lifetime yet: nothing removes them, and `max_total_mb` doesn't bound them. They never make a release go either. If they counted, they would in time take all the room, and only the newest release of each app would be left. `storage show` has a line for them.

The storage view covers this computer and every linked server. Each keeps its own policy. A launcher can ask a server to show its usage, pin, remove or clean up.

**Changing a server's policy from a launcher** needs `remote_policy = true` in the server's `server.toml`. The person who plays is often the one who knows what may go, and sits at another computer. But it decides what is deleted there later, for everybody, so whoever runs the server allows it first.

- **There are limits**, because a wrong number deletes work: `keep_newest` 1 to 1000, `keep_days` 1 to 3650, `max_total_mb` 1000 to 10,000,000. The lower ones keep one request from emptying a server. 1000 MB also catches somebody who types 20 and means GB. The upper ones catch a few digits too many, with which nothing would ever go. On the machine itself they don't count.
- **A value that stays as it is passes**, also beyond the limits. Whoever runs the server set it, and it is no reason to refuse a change of another one. What counts as unchanged is decided on the server, by what is there at that moment.
- **It is always the whole policy**, never one value. So two changes at the same moment leave one of them and no mix.
- **It removes nothing.** The answer has a dry run under the new policy, so a person sees what would go. The next cleanup does it, whoever asks for that. With `automatic` that is ten minutes later at the earliest.
- **The limits for reports stay out of reach.** They protect the server from those who send.
- **A server that doesn't allow it says so** and is not mistaken for one that is too old. `/v1/storage` has `remote_policy`, so nobody has to try.
- **The new values stand next to `policy` in all answers and not in it**, because older launchers refuse a policy with a field that they don't know.
