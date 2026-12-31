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

*Built.*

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

[source]                         # optional: publish the source too, and how to build it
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
- **`[checkout]`** is for people who open a branch of the repository in an editor. It is [described with projects](#checkout), and a release says [which branch it is](#a-release-that-is-a-branch) because of it.
- Unknown keys are errors.

With `[source]`, a release carries its [source](#source-payloads) and says how to build it. `rampe build` and *Build* in the window do that on a computer where a person [allowed it](#local-builds).

**The app's own revision** is not in the manifest, because it changes with each release: `rampe publish --revision REV`. The commit in a release is that of the manifest's directory, which may be a repository that only packages the app. A revision is one line of at most 100 characters without any that change how text is shown or that can't be seen. In a title or a note such characters are allowed, and the CLI prints a mark in their place. It is for people, nothing is looked up by it.

## Release and signature

*Built.*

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
- **Format 2** added `revision`, `default_variant`, `requires_variant` and `hidden` of an action, and `actions` of a variant. They are left out where they aren't used. A release that uses none of them is written as format 1, byte for byte as before, so launchers that weren't updated go on reading it. Readers accept every format, and refuse a record that has a field from a later one, whatever its value.
- **Format 3** added [`source`](#source-payloads): where the source belongs in its repository, what was left out of it, and how to build it. It is written only if the release says one of these. Every other release stays format 1 or 2, byte for byte. A record in format 3 is accepted only if it is exactly what Rampe would write from what it read, apart from space and the order of names. So nothing in it is `null`, empty or `false` where Rampe leaves the field out, nothing is missing that Rampe writes, and it needs format 3. And no object may have a name twice, at any depth: of two commands with one name, one reader would start the last and another one the first, from the same signed bytes. Formats 1 and 2 ask for none of this and go on accepting what they did, because such releases may exist.
- **Format 4** added `checkout`: the [branch that the release was made from](#a-release-that-is-a-branch), and where its repository is. Such a release may have no build, and then it has no other payload, action or variant either. It is written only if the release names a branch. Every other release stays format 1, 2 or 3, byte for byte. The strict spelling of format 3 holds for it too. An older Rampe says "update Rampe" about such a release and goes on with all others. **Before the first one, everybody who should open it needs a Rampe that knows this format**, launchers first. Until then `--no-branch` publishes what an older one can read. The build server hands such a release out in any case, but while an older one has it in its store, its cleanup removes nothing.
- **The reader checks what the publisher checks.** The signature says who made a record, not that it makes sense, and another program may have made it. A record whose parts don't fit together, by the rules of the [manifest](#manifest), is refused like one with a bad signature. In every format each build has an action and each action a build for all its platforms, and only a release that names a branch may have none of both. A list of values where an object with named fields belongs is refused too.
- The signature file is `{"key": "<fingerprint>", "signature": "<hex>"}`. The signed bytes are `rampe release v1`, a zero byte and the record. This prefix stays the same for every `format`: it only keeps signatures for releases apart from signatures for anything else, and the format is in the signed bytes already, so nobody can pass one off as another. With a new prefix, older launchers would say that the record was changed after signing instead of asking for an update. The fingerprint is the first 16 bytes of the public key's SHA-256. It only helps to find the key among the trusted ones.
- The **publisher** signs, in the CLI. The server never reads the private key and only stores and serves.
- A launcher **verifies** the signature against the keys pinned for that source, then that the record is for the app and release id it asked for, then each file's size and hash. Failure means the release is listed as refused with a reason, never as playable.
- In code this is a chain of types: `TrustedSource` → `Release` → `Build` → `Running`. Each can only be made from the one before, so an unverified release can't be started by mistake.
- `rampe server invite` prints a link, `rampe://source?url=…&key=…&name=…`. The key travels in the link, not from the server it describes. The launcher shows name, address and fingerprint and asks before adding.
- What has no Rampe signature is never a release. A git branch can be followed as an [unsigned source](#unsigned-branches), which is another type, another place in the store and another command, and says so everywhere.

What this does not cover: whoever controls the build machine's account can publish. A server that withholds or replays old releases is visible only through dates. **An app runs as the user, without a sandbox.** It can change whatever the user can: its own unpacked files, those of other releases and sources, the pinned keys in `sources/`, and on a build machine the publishing key. So the signature says who made what is started, not that it is harmless. Trust a source only as far as you would run its programs by hand.

**Keys.** One publishing key per machine, in the store under `keys/` (directory 0700, `publish.key` 0600). Rampe refuses a key file that other users can read, and never replaces a key. Rotation is not solved yet.

### A release that is a branch

*Built*, also [in the window](ui.md#releases-that-are-a-branch). Why it is like this: [ADR 0004](adr/0004-a-release-can-be-a-branch.md).

```json
"checkout": { "branch": "look/warm", "repository": "https://github.com/someone/game" }
```

- **`branch` is the branch of the commit in the record**, and that commit is clean. The name is one that git takes, at most 244 bytes, without characters that can't be seen, and never one under `rampe/`: those are for what people send back.
- **`repository` is only text for a person.** Nothing is ever cloned or fetched from it, and nobody is asked there. It is the address that the publisher's git has. One with a login in it, one with a `?` or a `#`, behind which a token can be, and a directory on the publisher's computer are left out, and refused by a reader. The user name of ssh, such as `git@`, is no login. Everybody who can read the release can read it.
- **The record has it if the manifest has `[checkout]`.** That counts only in the `rampe.toml` at the top of the repository, as it does for [opening](#checkout). `--no-branch` publishes as before, byte for byte.

**Publishing makes sure that everybody can get the commit.** It asks the remote for the branch, and refuses

- a commit that isn't on its branch there, and names the `git push` that is missing,
- changes that aren't committed, also files that git doesn't know, and names them,
- a working tree on no branch or on a side branch,
- a remote that can't be asked, and says that this is the reason,
- a build during which somebody has changed something. Git is asked once more after it, because the change can be in the build, and every later release would take the compiled file from there. A file that git doesn't know counts only below `made_from`, because builds leave such files. A release without a branch is published then, and says that it has changes.

Whoever publishes learns the rule from these messages, so each has the command that fixes it. The remote is that of the branch in git's settings, otherwise `origin`, otherwise the only one. If it has commits that aren't here, nobody can say whether this one is among them, and the message is to `git fetch`.

**The remote is asked with the person's own git settings and not with those of the repository**, because [a repository runs nothing while it is published](#source-payloads), also with `--dry-run`. So an ssh key or a credential helper that is set up only in `.git/config` doesn't count here. `git push` works with it and publishing says that the remote can't be asked.

**Nothing is built if nobody needs it.** For each `[[checkout.file]]` of every platform, Rampe looks for the newest release in this store that was made from the same at its `made_from` paths and in the same way, whose build is still here and has the file. In the same way means that the manifest at its commit has the same `[build.<target>]` and the same `[[checkout.file]]`. If that manifest can't be read, it doesn't count. The commit of that release has to be in this one or on a branch at the remote, because whoever opens the branch compares the two. If all have one, the release has no payload. It says which release that is. Otherwise it builds as always and says why: what has changed since the newest release, in `made_from` or in the manifest, that its files have expired, or that its commit was never pushed. A build that doesn't leave such a file is refused, because nobody could open the branch with it. `--build` builds anyway, and so does `--target`.

**Rampe doesn't see what isn't in `made_from`.** A script that makes the file, the flags in it and the version of the compiler belong there like the source. Otherwise a new script gives no new file, and nothing says so. With `--build` the release has one of its own, and [opening it](#opening-a-release) takes that.

A release without a build is answered everywhere with what it is: its state is `only-branch`, `run`, `fetch` and `build` name `rampe project open --release`, and the server's page says which branch it is. `export` writes the record and its signature, and [GitHub](#github-releases) takes that. It never expires. How it is opened is [with the projects](#opening-a-release).

### Payload archives

*Built.* A payload is a tar inside zstd. The same files give the same bytes, so unchanged builds share one file. It keeps the executable bit and symbolic links, because a Mac app's code signature depends on them, and drops owners, times and other modes. Extended attributes are not kept.

Packing refuses links that leave the payload or lead nowhere, and anything that is no file, directory or link. Unpacking checks the hash first, then accepts only what packing makes. It refuses absolute paths, `.` and `..`, hard links, devices, two entries for one path, files whose directory didn't come first, and more or fewer bytes than the signed `unpacked_size`. Links are created last, so nothing is written through one, and each must lead to something inside.

### Source payloads

*Built.* A release can carry its source: the project's files as they were when it was published, signed like a build. [Local builds](#local-builds) are made from it, and a working copy (wave 3) starts from it. There is one definition for both.

```toml
[source]                         # alone it says: publish the source too
exclude = ["art/raw"]            # files or directories that stay out
targets = ["linux-x86_64"]       # where it can be built, everywhere if left out
needs = "Godot 4.5 and Rust"     # one line for people, Rampe checks nothing of it
build = ["tools/islands", "build"]
[source.run]                     # without it, nobody can build it
play = ["tools/islands", "solo"]
```

- **It is the manifest's directory, and in it the files that git tracks**, with the content that they have in the working tree. So changes that aren't committed are in it, and the record says `dirty` as always. Files come from the working tree and not from `git archive`, because that knows only commits.
- **A file that is neither tracked nor ignored stops publishing**, with its name. It could be a new file without which nothing builds, or a password. Rampe can't tell, and either guess would do harm in silence. `git add` or an ignore rule says it. All of git's ignore rules count, also those in `.git/info/exclude` and in the person's own git settings. These exist only on that computer, so a file that they hide is missing from the source and nothing says so. What others should know about belongs into `.gitignore`. A tracked file that was deleted is left out. Submodules and sparse checkouts are refused by name unless `exclude` covers them. So is a directory without git. So is a file that `git update-index` was told to assume unchanged: git would not say that it was changed or is missing, and so the record would not either.
- **`[source]` in the manifest means that every release carries it**, `rampe publish --no-source` leaves it out of one. It is packed before the build commands run, so nothing that they leave gets into it.
- **It is an archive like any other**, by the rules of [payload archives](#payload-archives) for links, names and modes. A link must also lead to something that is in the source too, or it could point to a file that git ignores here and that is missing elsewhere. It keeps its target byte for byte, where a build's `d//f` becomes `d/f`: to git that would be a change. Unchanged source is one file in the store, however many releases have it. At most 1 GB unpacked and 100,000 files, checked when publishing, and the error names the largest directories. Every release costs this on the server, and agents publish many.
- **The record names it as a payload** `{"kind": "source", "sha256": …, "size": …, "unpacked_size": …}` without a target. Every version of Rampe reads that already, in format 1 too. So source alone needs no new format, and launchers that weren't updated go on playing the builds next to it.
- **Nobody gets it unasked.** `fetch`, Play and preparing take the build for this platform only. `rampe fetch RELEASE --source` gets the source, and `rampe releases unpack RELEASE DIR` puts it, checked, into a new directory outside the store. Neither runs anything.
- **What is packed is what was checked.** Everything is listed first, also with `--dry-run`, so somebody hears what is wrong before a long build. A file that is another one when it is packed stops publishing. No link is followed on the way to a file, also none that appeared meanwhile. If somebody commits or switches branches while the files are listed, that stops publishing too. Otherwise a release could name a commit, call it clean and lack its files.
- **Git finds no repository in it**, checked when publishing and when unpacking. A repository says which programs git starts, so whoever looks at unpacked source with git, or has a shell that does, would run them. That is anything called `.git`, also as Mac OS Extended and Windows read a name (`.g\u200cit`, `git~1`, by the lists of git's own `core.protectHFS` and `core.protectNTFS`). And it is a directory with a file `HEAD` beside `objects`, `refs` or `commondir`, which git takes for a repository without a working tree. Git looks for both in the current directory and in all above it, so both are refused at every depth. At the top it matters most: in the project, git finds `.git` there first, and unpacking takes that protection away. A project that tracks such directories for its tests has to `exclude` them. Nothing else lifts this.
- **Names that are one name on a Mac are refused when publishing**, such as `README` and `Readme` in one directory. Unpacking would fail there, and the publisher is the one who can rename them. Names are compared as APFS does by default: decomposed (NFD) and with their case folded, for all of Unicode, so `é` in both spellings and `ß` and `ss` are the same. What Mac OS Extended leaves out of names is left out too. A few more pairs count as the same than on a Mac, such as `ı` and `i`.
- **Unpacking happens beside the new directory**, in `.rampe-unpacking-…`, and the finished one is renamed. Ctrl-C removes it. A crash can leave it behind, but nothing half under the final name, and the next `unpack` beside it removes what nobody has locked. Only its owner can look into it. It is not made in the store's `tmp`, because that can be on another disk.

**`exclude`** is a list of files and directories, a directory with all that is in it.

- They are paths from the manifest's directory like all others in the manifest, not patterns. A pattern that catches one file too many would go unnoticed, and the record has to say what was left out in words that everybody reads alike.
- **One that matches nothing stops publishing**: a typo would publish what should have stayed out. It counts as a match if git tracks something there, or if something there would have stopped publishing, such as a new file or a submodule. A path where git ignores everything matches nothing, because that stays out anyway.
- Upper and lower case count, and so does the way in which Unicode writes a letter such as `é`. The error says so and how git has it, because both look the same. If something else would still be published under a name that a Mac takes for the excluded one, that is refused. So is a file or a link that a Mac takes for a directory above it.
- A path that is there twice or lies in another one is refused. The order doesn't matter: the record has them sorted by their bytes, so the same manifest gives the same bytes.
- A link in the source can't lead to something that was left out.

**A repository runs nothing while it is published.** Git starts programs that a repository's own configuration names, also when it only looks. Rampe switches off `core.fsmonitor`, the check of signatures in `git log`, fetching what a partial clone misses, and each `filter` that is configured in the repository itself. Git gets arguments and no shell, and names come back separated by NUL. None of these commands runs a hook. Variables such as `GIT_DIR` or `GIT_CONFIG`, which say what another repository is, don't count, and `git replace` doesn't either: the record names the real commit.

- What the person configured for all of their repositories stays, such as Git LFS. That is their own choice.
- With a filter switched off, a file that git has to compare again looks changed if the filter would have changed it. Then the record says `dirty` once too often.
- **Still open:** without `[source]`, a submodule is asked for its state as before, and a filter in the submodule's own configuration runs then.
- The build commands run right after this, with all rights. So this protects somebody who looks with `--dry-run`, not somebody who publishes a repository that they don't trust.

**Format 3** adds one object, `source`, for what the payload alone doesn't say:

```json
"source": {
  "dir": "games/sunward", "left_out": ["art/raw"],
  "targets": ["linux-x86_64"], "needs": "Godot 4.5 and Rust",
  "build": ["tools/islands", "build"], "run": { "play": ["tools/islands", "solo"] }
}
```

- `dir` is where the manifest's directory is in its repository, missing if that is the top. The source is still that directory only. `left_out` is what `exclude` kept out of it. Whoever puts the files on top of the commit again needs both, or everything that was left out would look deleted.
- All fields are optional, and an empty object isn't written. **A release has format 3 exactly if it carries source and its manifest is below the top of the repository, or `[source]` has an `exclude`, a `needs`, or a `targets`, `build` or `run` for its actions.** Otherwise it stays format 1 or 2, byte for byte.
- There is [one way to say it](#release-and-signature), also with `targets` sorted and each once, because what is [built from it](#local-builds) is found by a hash of this object.
- Readers check what the publisher checks: there is a source payload, `run` names only actions of the record and at least one that isn't hidden, the commands follow the rules below, `needs` is one line of at most 200 characters by the rules of `revision`, and `build` or `targets` without `run` are refused.
- **`dir` and `left_out` come from another computer**, and a working copy will write by them. So they have one spelling each: relative, with `/`, no empty part, no `.` or `..`, no characters that deceive, at most 512 bytes, and 256 for `dir`. The limits count bytes because the systems do. A Mac takes 1,024 for a whole path, so `dir` and a path in it leave about 250 for the place of the repository. `left_out` has at most 1,000, sorted, none twice and none inside another. No part of `dir` may be a name that git reads as `.git`, or the copy would be written into the repository's own directory.
- **Nothing in `left_out` may be in the payload.** The record can't show that, so unpacking checks it, and compares names as a Mac does. Nothing above such a path may be a file or a link either: whoever leaves `art/raw` alone would otherwise reach through a link `art` into something else.
- **What `build` and `run` may name:** a program with a `/` is a file in the source or, for `run`, in what the build made of it. It is written like `dir`, so neither `./clock` nor `/usr/bin/env`. A name without `/` comes from `PATH`. A program that lies at the top is therefore started through another one, `["sh", "clock.sh"]` or `["env", "./clock"]`. That differs from an action's own command, where a bare name is a file in the payload, because tools such as `cargo` are what source needs. A program's name has at least one character that can be seen.
- **A release has to be able to start building with what is in it**, because it can't be corrected later. The program of `build`, or without `build` that of each `run`, can't be something that `left_out` has. Readers check that too. With a `build`, what `run` starts may be made by it. Only the publisher can look into the source: there such a program with a `/` must be a file that can be executed, also through links. And a name without `/` can't be that of a file at the top, because whoever writes that means the file and would get one from `PATH`.
- Publishing for only some of the targets leaves out the actions that don't run there, also in `run`. If none is left for people, `targets`, `build` and `run` are left out as a whole and `publish` warns.
- The commands are in the record and nowhere else. The `rampe.toml` in the payload is a file like the others and is never read, so there can't be two answers.
- In `releases show --json` and wherever else a release is printed, this object is called `source_build`. `source` is the name of the source there, and the payload is `source_payload`.
- A release still needs at least one build. Source is what is left when a platform has none, not another way to publish. In every format a record is refused that has two source payloads, one with a target, or a build without one.

## Sources

*The local directory, build servers and signed releases in GitHub repositories are built.* A `Source` lists release ids and fetches a record with its signature, or a payload by hash. It checks nothing. `TrustedSource` pairs it with an id and the keys pinned for that source, and is the only way to a verified release. The source `local` is what was published into the store on this machine, trusted through its own key. [GitHub releases](#github-releases) are a further implementation. A git branch won't be one, because it has nothing to verify.

A build server is added with its address and key and gets a name on this computer, in `sources/<name>.toml`. The name also names the directory of its releases, so a key never counts for anything but its own source. Removing a source removes its releases and keeps its runs.

The same file says whether reports go there. What is [prepared](#launcher) of its apps is in a file of its own, `prepare/<name>.toml`, with `new_apps` and a table `[apps]` that has an entry for each app that differs. Both belong to one computer and one source, and go when the source goes. `rampe source set` and the window change them. The address and the keys can't be changed, only removed and added again after the question.

- **`sources/<name>.toml` never gets another field.** Every version of Rampe reads it and refuses a field that it doesn't know, and with it the whole store. An older one doesn't look at `prepare/` and works as before. A few builds before this was decided wrote `prepare` and `prepare_new_apps` into the source file. They are moved when the store is opened.
- **`prepare/<name>.toml` repeats the address or repository and the keys.** An older Rampe can remove a source and give its name to another server without knowing this file. For any other server it counts as nothing. One of a repository means nothing to an older Rampe, which prepares only what build servers have. If that gives the name to a server and removes it again, the file goes too.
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

### GitHub releases

*Built, for the command and in the window, also for private repositories.* A GitHub repository can be a place for signed releases, as a build server is: the key is pinned when it is added, and GitHub is trusted with nothing. Such a source is as good as a build server, and its releases go the same way from `TrustedSource` to `Running`.

**A Rampe release there** is one GitHub release with the tag `rampe/<app>/<release>` and the assets `release.json`, `release.sig` and one file per payload, named by its SHA-256. Names, texts and dates that GitHub shows count for nothing. A GitHub release with another tag is left out without a word. One with this tag that doesn't hold is refused with the reason, like everywhere. That is also one with a file name twice or with more files than a record can name, and two with the same tag.

- **Rampe uploads nothing.** `rampe releases export RELEASE DIR` writes these files into a new directory, and `scripts/publish-github` gives them to `gh`: as a draft first, which is published when all files are there, so that nobody sees half a release. Rampe then needs no code and no token that can write. A CI job can do the same. The script gives away only a directory that is exactly such an export, and nothing under a tag that is there already, also as a draft.
- **That is not publishing over the network.** What the concept puts off is a route by which another computer adds something to a store. Here the release is made and signed on the build machine as always, and a finished copy is laid somewhere else.
- **Whoever can read the repository can read all of it**, also a source payload with changes that were never pushed. `export` says so if there is one.
- **Without a key it can't be added**, and a repository that has no such release yet says so. Releases that somebody made without Rampe never appear. They have no manifest, their files have any form, and nothing says how to start them. A browser is better at downloading those. Whoever can add a `rampe.toml` can also publish with Rampe.

**Reading** is GitHub's REST API over the same client, with the same limits.

- The address is `https://api.github.com`, from the source's file, so that tests can bring their own server on loopback. Plain `http` is accepted only there, as for a build server. GitHub Enterprise has a path in its address and is not supported yet.
- Of an answer only tags, the numbers of assets, their names and sizes are used, and addresses are made from those. An address in an answer is never followed, with one exception: a file is handed out by a redirect to GitHub's storage. Rampe reads it, asks there once with a client that has no token, accepts only `https`, and follows nothing further. An address in numbers, in any way of writing, and `localhost` are refused, except for a test whose GitHub is on loopback. A name that resolves to this computer or its network stays possible: whatever answers there needs a certificate for that name, and its files still have to be the signed ones. The client's own way to follow redirects stays off, although it drops the header too: this must not depend on a default.
- **A sync ends** after ten minutes, 1000 GitHub releases (ten pages) or when GitHub says that it was asked too often. What it has by then is kept. **A list that wasn't read to its end says nothing about what is missing**: then nothing counts as expired or gone. A list that changed while it was read counts as such: one tag on two pages means that something moved, and another can have slipped through. This is a state that `sync` tells, and no error.
- A new release costs two requests, and GitHub allows 60 an hour without a token, for everybody behind one address together. The newest come first, the rest with a later sync. GitHub doesn't promise an order for its list, so Rampe reads the list first and goes by the ids, which start with the time. One that was refused isn't fetched again while its files are the same, as long as the same process follows the source. With a token there are 5,000, for its account and not for the address.
- **One release that can't be got doesn't keep the others away.** The rest is asked for, and the error comes at the end. After three errors in a row it is not about the releases, and the look ends. If the list names a release whose files GitHub doesn't find, `sync` says so and that isn't finished: the list won't mention it again, so later looks ask for it until it is there or gone from the list. Each time costs a question of the 60, so such a release rests for a minute, then twice as long each time, up to an hour, or until its files in the list are others. Only the process that follows knows this: a `rampe sync` asks for all of them at once.
- There is no waiting for changes. `rampe watch` asks every five minutes, with the mark of the last answer, and `rampe sync` at once. The window does the same while it is open, and *Look now* asks at once, except before the time that GitHub named after too many questions. Each repository has a thread of its own there, so one that rests or fails holds up no other source. After too many questions it rests until the time that GitHub names, at least a minute and at most an hour, and says until when. That is no error. Each time in a row it rests at least twice as long as before, as GitHub asks. This is known only to the process that follows: the next `rampe sync` asks once and hears it again.
- **"Nothing changed" is not free without a token**: GitHub doesn't count such an answer only if the question had one. So while the first page is as before, only that is asked for, 12 times an hour, and the whole list once an hour. What was removed from a later page shows up to an hour late. **With a token it is free**, so each look is at the whole list. The five minutes stay: GitHub asks everybody to look only as often as they need to.
- A payload that isn't among the assets is `expired`. Removing a release from this computer in the window asks nothing: its record stays on offer as it was. A repository that was moved answers with a redirect. That isn't followed, and Rampe says that it has to be added again.
- **A repository that isn't there and a private one look the same**: GitHub answers 404 for both, also if there is a token that may not read it. Rampe says so, names `rampe source token`, and marks nothing as gone.
- **A draft is no release.** GitHub lists it to whoever can write to the repository, so it only shows up with a token, and its files may not all be there yet. It is left out without a word.
- If a release isn't found by its tag, the list is asked. GitHub doesn't say how a tag with a slash has to be written in an address, and the list doesn't depend on that.

**The token** for a private repository. *Built.*

- It is one file per source, `tokens/<name>`, mode 0600 in a directory with 0700. It is made like that and renamed into place, so it is never open to others for a moment. One that others can read is refused, like the publishing key. Not the Mac's keychain: the app is signed ad hoc, so each new version is another program to it, and a person would be asked again after every update. The file is as safe as the account, and that is said where it is asked for.
- **It is typed into a hidden prompt, or read from standard input** (`rampe source token NAME`). It is never an argument: other programs see those, and the shell writes them down. One that somebody gives like that, also in the place of the name, is refused without repeating it, and so is an address with a login in it. Somebody should take back such a token, and the error says that. A signal that ends the prompt leaves the terminal as it was. The token is never taken from the environment either.
- **In the window it is a field that never shows it.** What is typed is drawn as dots and can't be copied out of it. A pasted text that can't be a token, with a line break or a space in it, doesn't get into the field at all: a field of one line would make something else of it without a word. Settings says only whether there is a token and since when. The value goes from the field to core in a type that can't be printed, and is in no `Snapshot`. The field is emptied and thrown away when it closes, whether the token was saved or not, and its undo history with it. What was typed stays in freed memory until something else is written there, and a pasted token stays in the clipboard, because Rampe doesn't know what else is there.
- **It is sent to the API that the source's file names, and nowhere else.** The token's file repeats that address and the repository. If one of them is another one, the file is broken or others can read it, nothing is asked at all, also not without the token, and the error says what to do. There is one function that asks the API, and only that one gets it. It never goes along with a redirect: those of the API aren't followed, and the storage that hands out a file is asked by a client of its own.
- **It is read from its file for each question.** So another one or none counts at once, also for a `rampe watch` that has been running for days.
- In code it is a type that can't be printed, compared or written as JSON, so no log, error, report or record of a run can have it. An answer of GitHub could have it in it too. So an error repeats nothing of one, except for the ids in a tag, the fingerprint of a key and the names of our files, and those only if they are written like one. The HTTP library would write each request as it is into a log at its lowest level. Rampe has no log, and that level is left out of every build. It isn't wiped from memory: the HTTP client makes copies that nobody can wipe, and whoever could read that memory can read the file.
- **It should be a fine-grained token for this one repository with *Contents: read-only*, and nothing else.** An app that Rampe starts runs as the person and can read the file, so the less it can do the better. Nothing about it is in the environment of an app or a build.
- **Rampe warns about what it can recognise**, by how a token begins: a classic one, that of an app such as `gh`, and any that it doesn't know. A classic token that can read a private repository can also write to all of them. It is taken all the same, because GitHub has no fine-grained tokens for a person who only helps out in somebody else's repository. Whether a fine-grained one can do more than it needs to can't be told: GitHub's API doesn't say it. Setting a token asks nobody, the next sync shows whether it works.
- **A token that doesn't work is not tried again and again.** After 401, after 403 that is no limit and after 404, whoever follows the source asks again after an hour, and at once when it has another token. One sync asks once and ends. GitHub refuses all logins of a person for a while after *several* wrong ones *within a short time*, and one an hour is far from that. Never asking again would be worse: a wrong 401 while GitHub has a problem would end a `rampe watch` that runs for weeks, and somebody can still approve a token. `watch` says what is wrong with the token whenever that is news, also if something else failed before. A disk that can't be read says nothing about the token, and is tried again like every other error.
- **Setting or removing it also removes what a crash left** of an earlier one in `tmp/`.
- **It goes with its source**: renaming takes it along, removing deletes it, and whoever adds a source with that name starts without one. It never counts for a build server that has the name. When that one goes, the repository is back and still has it. The keys aren't in the file, because a token says what can be read and not who is trusted.
- **An older Rampe doesn't know the file.** It leaves it behind when it removes or renames the repository. Then it counts only for the same repository at the same address under the same name, and the next cleanup of this version removes one that belongs to no repository. Only if it is sure of that: a directory that can't be read, or a link to a disk that isn't there, is no missing repository. The same goes for what is allowed and prepared of a source. After such a rename it has to be set again.

**Reports stay here.** The source has nowhere to send them, and an issue or a comment would be a third party (principle 5). They don't go to a build server with the same key either: a person has to be able to tell from the source where a report goes. So each run of such a release has its `repository` in `run.json`, and nothing about it is sent, also not when a build server has the name of the source later. An older Rampe that changes the note of such a run drops that field. So the same is in a file `repository` beside it, which an older Rampe leaves alone, and every way to send looks there too. One that can't be read stops the sending. A run whose source is a repository now isn't sent either, whoever had the name before. If such a server has the same release, the window will say so.

**It is stored** as `github/<name>.toml` with `repository`, `api` and `keys`, never in `sources/`.

- An older Rampe doesn't look there. Its releases are in `releases/<name>/` like others, and since that version knows no key for the name, it shows them as refused. It can neither start them nor break on them. *Tried with an older build.*
- An older Rampe can give the name to a build server, because it sees no source. Then the build server has it, and the GitHub source counts for nothing until the name is free, and `source list` says so. No release changes its key by this: each is checked against the key of the source that has the name.
- **The key doesn't say which kind of source a release came from.** One computer that serves its releases and exports them signs both with the same key. So a release from a repository has a file `repository` beside its record, which an older Rampe leaves alone. If the source that has the name now isn't the one that this names, in either direction, the release is refused, with a reason that names both. It isn't handed over by itself, because then its reports would go to a server that never offered it. Once the source that has the name offers the same signed record, the release is from there, and the file is changed. Until then `releases remove` takes it away. An older Rampe doesn't know this rule: on a store where a build server with the same key took the name, it goes on counting these releases as that server's, and sends it the reports of runs that it starts itself.
- One of these files that can't be read switches off its own source and nothing else. That one bad file stops the whole store is a mistake of `sources/` that isn't repeated.
- Names are unique among all kinds. `prepare/` and `building/` repeat repository and keys as they do for a build server. Renaming works the same way too, but notes its steps in `github/rename.json`: an older Rampe finds nothing to do for a `rename.json` about a source that it doesn't see, and removes it half done.

### Unsigned branches

*Not built, and whether it will be is open, see the [roadmap](roadmap.md).* A branch of a GitHub repository, as source that is built and run on this computer. Nothing about it is signed, so nothing about it may look as if it were.

- **It is not a source in the sense above.** The types are `UnsignedSource` → `Snapshot` → `UnsignedBuild`, none of them can become a `Release` or a `Build`, and no function takes either. What it is called is `unsigned:NAME/APP@COMMIT`, which is no id anywhere else.
- **Everything of it is below `unsigned/<name>/`** in the store: its file, its commits, what was built and its runs. Nothing outside refers to it, and an older Rampe never looks inside.
- **It has commands of its own**, `rampe unsigned add|list|build|run|remove`. `run`, `releases` and `sync` don't know it, so no script gets one by accident. With `--json` it is in lists of its own.
- **It has only the tip of the branch**, as far as there is a `rampe.toml` with `[source.run]` at the top of the repository, and what a person built of earlier ones. A branch can have thousands of commits, and each would be an entry that somebody has to build first.
- **Files come as GitHub's archive of the commit**, because a Mac has no `git` without Xcode. Submodules aren't in it, and large files may be only pointers. It has another form than Rampe's archives and gets an unpacker of its own with the same refusals and the limits of a source payload. That it is this commit is only GitHub's word.
- **Signed commits don't count.** They are another system of keys and identities. Taking GitHub's own mark for them would mean to trust GitHub, and that is what *unsigned* says already.
- **There is one question**, when it is added, and Enter closes it: *Anybody who can push to `main` of OWNER/REPO decides what runs on this computer, with all your rights. Nothing checks it. Nothing is built or started until you press it.* That allows building as well. Without building there would only be a list of things that can't be used, so an unsigned branch isn't added without it.
- **Afterwards** it has its own group in the window, never that of a signed app with the same name. *Unsigned* stands on each entry, on its page and on its runs, and in the buttons: *Build unsigned*, *Play unsigned*. A new commit appears and is not built.
- **Its reports go nowhere.** It keeps the last two that were built, and they never count towards the size at which signed releases have to go.

A branch that people should play without tools is better built on the build machine: a script there fetches it and runs `rampe publish`.

### Links

*Built.* `rampe://source?url=…&key=…&name=…` adds a build server, `rampe://release?key=<fingerprint>&app=…&release=…` shows a release. The fingerprint says which source is meant, because every launcher names its sources itself. A link with an unknown, missing or repeated part is refused. No link starts anything or trusts anybody: a person presses Play, and a person confirms a build server.

`rampe://source?repository=OWNER/REPO&key=…&name=…` adds signed GitHub releases and is printed by `rampe key invite --repository OWNER/REPO`. One with both `url` and `repository` is refused. A launcher from before it says that it doesn't know `repository` and asks for an update. There is no link for an unsigned branch and none that carries a token: links are copied, shown and kept in many places. Several sources can have the same key, for instance a build server and the repository with copies of its releases. Then a release link means the one that has the release: what was published on this computer first, then a build server, then a repository. While none has it and one of them hasn't answered yet, the window waits.

## Build server

*Built.* [server.md](server.md) says how to run it and lists the routes.

State is the store below, a directory and not a database. `rampe publish` writes into it on the same machine under a lock. **There is no network route that publishes.** ([GitHub releases](#github-releases) are copies of what was published here.) The server hands out names, signed records and payload files exactly as they are. It never reads the private key.

It refuses to listen on anything but loopback. `tailscale serve` in front of it speaks TLS and adds `Tailscale-User-Login`. Every route, also an unknown one, needs exactly one such header with an allowed login. Before that, the request must be for a name that the server knows, which is this computer's own or `public_url`, so that no web page can reach it under another one. Without an allowed login the server refuses to start, except with `--unauthenticated-for-development`. The header is only as good as the machine: whoever has an account on it can reach the port and claim any login.

**Downloads** are files besides the releases, such as the launcher's own app for a computer without Rampe. They are put there with a local command, have no signature, and are protected only by the tailnet and the login. [server.md](server.md#hand-out-the-launcher) says what that means.

**Changes** are noticed by asking. The list of names has a token, and asking for the list *after* that token is answered when the list changes, or after 25 seconds. The server looks twice a second while somebody waits, so there is nothing to notify when something is published, removed or cleaned up.

**In code** it is hyper with a small tokio runtime, only inside `rampe-server`. Everything that a request can make expensive is bounded, see [server.md](server.md#routes). Paths are compared literally: nothing in them is ever decoded, because no id or hash needs it. The client in `rampe-core` is ureq, which blocks like the rest of the core.

**Changes over the network** are reports and the notes about them, pinning and removing for what was published there, cleaning up the store by its own policy, and changing that policy where `server.toml` allows it ([Storage](#storage)). The login alone doesn't allow them: any web page in a browser on the user's device can send requests that `tailscale serve` labels with the user's login. So a change needs a header of its own and a content type that a page can't send without asking first, the server never answers such a question, and a request that says which page it comes from is refused. Every change goes into `changes.log` with time and login before it happens, and its result after. If the first can't be written, nothing is changed.

## Launcher

*Built.* [ui.md](ui.md) says how it is made, tested and packaged.

One window with Releases, Projects, Runs, Storage and Settings, on GPUI. It is a layer over `rampe-core`: an engine without GPUI reads the store, the build servers and the repositories on its own threads and hands the view plain data, and the view hands back what a person asked for. Another process that changes the store is noticed in about a second. One window per store. A second start gives its link to the first and ends.

The window ends its apps when it closes, after asking. Runs that were started elsewhere are shown and can't be stopped from it.

**Rampe updates itself without knowing it.** Its own repository has a manifest, and the action of such a release is a program that replaces the app and restarts it ([how](ui.md#a-new-version)). No code in the crates knows that app, where it is installed or how. What they contribute is general: a release says what it is, a run reports what happened, and `rampe quit` lets any program close the window the way a person would. An Apple event or a signal would skip its question and the last reports, and an Apple event may need a permission.

**Settings** has what a person decides for this computer: which build servers and repositories it trusts, what may be built here, what is prepared, and cleanup, here and on each server that allows it. Everything in it is saved as soon as it is changed and lies in files of the store that the commands change too, so the window has no settings of its own. Changes are made one after the other in the order of the clicks, so the last click counts. What couldn't be saved is said, with the reason, and stays in its field for another attempt. When a server can't be reached, its last known policy stays on the page. A link that is pasted there goes the way of one from outside, with the same question and the same refusals.

### States

*Built.* For this computer each release is one of: ready · available to download · needs building, allowed · needs building, not allowed · built here · not for this platform · expired · refused.

**Preparing in the background** is a setting per app: nothing, the newest release, or all that the server still has. *Built.* It never builds and never fetches source, also not where building is allowed: that would run a program from a release that nobody pressed. A window that is open does it, or `rampe sync --prepare` once. `rampe-core` decides what comes next (`Store::look_ahead`), the same for both. A prepared release is downloaded, checked and unpacked in the same way as for somebody who presses Play, so that this press then starts it at once. Nothing is ever started.

- **Only what stays.** What the next cleanup would remove isn't downloaded, and neither is what a person removed from this computer by hand. The latter is a marker in the store, and goes when somebody downloads the release.
- **Not what somebody stopped.** A download that a person stopped is left alone until somebody asks for that release again, or the window is opened again.
- **Never over `max_total_mb`**, counting the release packed and unpacked. What is pinned or was used lately counts here too, because it fills the disk all the same. If the store [cleans up by itself](#storage), that happens first and makes room, but only at the cost of older releases. Otherwise the release stays on the server, and the window says why.
- **Never into the last free space of the disk.** After the release, packed and unpacked, 2 GB or a tenth of the disk have to stay free, whichever is less. A tenth of a large disk is more than anybody needs, and 2 GB are half of a small one. Otherwise it waits, and the window looks again ten minutes later. Whoever asks for a release themselves is only warned.
- **It is nobody's until somebody wants it.** Preparing doesn't count as [fetched or run](#storage), so what was only prepared is the first to make room for something newer. A press on Download or Play makes it count.
- **One at a time, and last.** The window waits until nothing has changed for four seconds. It stops at once when somebody presses Play or Download, or while anything runs on this computer, and goes on from there later. A download takes network, disk and processor for its hash. Whether a game stutters from that depends on the game, and Rampe knows nothing about the game, so it never downloads while one runs. A download that a person asked for goes on, as before.
- **A failure** rests for a minute, then twice as long each time, up to an hour. It is one release that rests, or all of a server that can't be reached. Nothing is asked of a server while it doesn't answer at all. `sync --prepare` doesn't wait: it leaves the rest of a server that can't be reached, and everything after an error of the disk, and names what it left.

### Local builds

*Built.* A release that has no build for this platform but [source](#source-payloads) for it can be built on this computer, if a person allowed that for its source. It may need whatever the app needs. The normal path stays a build that is ready.

**Allowed** is off for every source, also for `local`. It says that Rampe may offer to build and to start what was built, not that it does so by itself.

- `rampe source set NAME --build on` asks, and so do *Allow building…* on the page of a release and the switch in Settings, with the same words (`BuildingQuestion::text`). In the window names stand in “ ” instead of backticks, as in all its sentences. The button that stands out there changes nothing, and Enter only closes the question. The last paragraph is only there for a build server that gets reports:

  > This lets Rampe build releases of `NAME` on this computer and start what was built. Both run programs from the release, and programs that are on this computer already, with all your rights: they can read, change and send anything that you can.
  >
  > Rampe makes sure that this happens only for `NAME`, only with source that is signed with its key, and only when you ask for it or something that acts for you does. It doesn't check what these programs do, and it doesn't hold them back.
  >
  > Taking this back stops new builds and starts. It doesn't end what is running, and it doesn't undo what ran.
  >
  > If a build fails, what it printed goes back to `NAME`. That often has paths of this computer in it, and can have more.

  `--yes` answers it for scripts. Nothing else gives this permission, no flag of `run` or `build` either. `off` takes it back and asks nothing. It works for GitHub and `local` too, and is the only setting that `local` has.
- It is a file `building/<name>.toml` that repeats address or repository and keys, for the same reasons as [`prepare/`](#sources). It is there only while building is allowed. Without it, one for another server or one that can't be read, building isn't allowed. The same goes for a file with a field that this version doesn't know, because that could be what limits it. When somebody takes the permission back, what was built can't be started any more either. It stays, and can be started again when building is allowed again.
- It is asked for three times, each time with the store locked: before the source is unpacked, before the build starts, and before what was built starts. The last two hold the lock until the process runs, so nobody can take the permission back or give the name to another source in between. What runs already goes on. `rename` takes the file along, `remove` deletes it before anything else.
- **An older Rampe doesn't know the file.** A source that it renames is not allowed under its new name. One that it removes leaves the file behind, and if the same address or repository gets the same name with the same keys again by an older Rampe, it is allowed without a question. It is the server that somebody agreed to, so that is left as it is. Another address or other keys don't get it, and adding or removing the source with this version deletes it.

**What Play is** in each state. A release with a build for this platform is never built here, so there are never two answers. An expired build stays expired.

| State | `--json` | Window | `rampe run` |
| --- | --- | --- | --- |
| Needs building, allowed | `needs-building` | *Build*, with the size of the source, what `needs` says and both commands. After an earlier build of it, *Build again* | Ends with 5 and names `--build` |
| Needs building, not allowed | `building-not-allowed` | No Play. "There is only source for this computer", what `needs` says as a quote, and *Allow building…* | Ends with 5 and names `source set --build on` |
| Built here | `built-here` | *Play*, with "built on this computer" beside it | Starts it |
| The source is gone | `expired` | As today | As today |

All of these need a release that says how to build it here: `source.run`, and `targets` that name this platform or are missing. Without that, a release without a build for this platform is `not-for-this-platform`, with or without source. *Needs building* would promise something that no permission can give. Where there is source, the window, `releases show` and the error of `run` and `fetch` say in one line which of these it is and how to get the source, or that it is gone too. What `needs` says is the publisher's own text and stands beside a button, so it never runs into a sentence of Rampe's: it has a line of its own, in quotes, that says whose words they are.

As after a download, nothing starts when a build ends in the window. *Play* never builds either, also not from an old page: without something that was built, it says so. A release that was built can be built again from its menu. `rampe build RELEASE` builds and ends, `--again` starts over. `rampe run --build` fetches the source, builds and then starts, because whoever types it has said all of that. `rampe build` fetches it too, for the same reason. Both print the commands, escaped, before the first one runs: `build` and those of `run`. Where there is a build for this platform, `run --build` does what `run` does, and `rampe build` refuses. A release without a build whose `source.targets` leave out this platform is not for this platform.

**It is a type of its own**, `LocalBuild`, made from a `Release`, its verified source and the permission. It can't become a `Build`, because its files are in no signature: the release says who wrote the source, not what a compiler here made of it. `Running` and the record of the run say which of the two was started.

**Where:** `made-here/<id>/tree` in the store. `<id>` is a SHA-256 of what identifies the source of the release (its pinned keys and its address or repository, for `local` only this computer's key), the app's id, the commit with its `dirty`, the source's hash, the `source` object of the record and the platform. So releases of one app with the same source are built once, and the name of a source on this computer doesn't matter.

- **Nothing is started for another app or another source than it was built for**, also if both have the same source to the byte. Several manifests in one repository have that, and a build may look at `RAMPE_APP`. And a permission is for one source: what programs of `lab` have made must not run as something of `local` when `lab` has lost its permission. The id is made again before each build and each start, with the store locked.
- **An app that writes into its own directory changes it for every release with this id.** Rampe doesn't watch for that. `rampe build --again` starts over.
- The source is checked and unpacked there and built in place, because many tools write absolute paths into what they make. `made.json` appears when the build has succeeded. A directory without it that nobody has locked is garbage and is removed. It is also in use while a run in it still counts as running, because a build goes on when its Rampe is killed, and then nobody holds the lock. The run says which directory it is in, in a file `made-here` beside its record. When such a build ends, nobody has seen how, so it counts for nothing.
- A build has all the rights of the person, so it could write `made.json` itself, or anything else in the store. The rules here keep apart what Rampe knows from what it doesn't. They are no wall around a program that somebody has allowed to run.
- One build of the same source at a time, and none while something runs from it, also not with `--again`: that is `busy`. Several can run at once.
- Without `source.build` there is nothing to do but unpack. Then there is no run and no log either.
- The result is the whole directory. An action starts there with its command from `source.run`, then variant and extra arguments as always. A program with a `/` must be an executable file that is really inside and doesn't bring the rights of another user or group along (setuid, setgid), a bare name comes from `PATH`. That is looked at right before each start, because what lies there was made by programs of the release.
- Every build starts from nothing. Caches outside of it are the business of the app's own tools.
- It belongs to the releases that it can be made from and goes when their files go. It counts towards the size with them. An older Rampe counts it as other files and leaves it alone, so its cleanup may take older releases sooner than expected. When it has removed the files of the release, the next cleanup of a Rampe that knows better takes this too.

**How:** the command runs with the person's own environment and rights, no standard input, in its own process group, and *Stop* ends it like an app. `RAMPE_*` variables are removed, then `RAMPE_APP` and, if there is one, `RAMPE_COMMIT` are set. A build doesn't hear for which release it is, because others get the same result. A start of it does, as every run. A build counts only if it ended well and nobody has asked to stop it: many tools end well when they are asked to end, with half of the work done. There is no repository in the directory, so git is kept from finding one further up (`GIT_CEILING_DIRECTORIES`, in front of what it said before). Starting what was built gets that too, because a tool may compile only then, and otherwise the same as every run. If the path of the store has a colon in it, that variable can't name it and is left as it is. A program that a Mac opened from the Finder has a `PATH` with only the system's own programs. So the window asks the person's [login shell](#the-path-of-a-person) for it, before a build and before a start of what was built. A build has no time limit, because nobody knows how long a good one takes, but it is never invisible: the window shows its log, and closing the window asks.

<a id="the-path-of-a-person"></a>
**The `PATH` of a person** is what their login shell passes on (`login.rs` in `rampe-core`). The shell is the one in `SHELL`, or else the usual one of the system. It is started with `-l -c`, no input, in a process group of its own, and has five seconds.

- **One value of what it prints is used, and nothing else.** A profile may print anything. So the shell starts `/bin/sh`, and that prints the value between two marks from random numbers. The marks aren't in the command, so a shell that prints its commands doesn't print them. Nothing is evaluated, and more than 32 KB of value or 1 MB of output count as no answer.
- **Only its absolute parts count**, here and for the programs that a build starts itself.
- **If nothing comes of it**, it is the `PATH` that Rampe was started with. A slow profile is no reason not to build. The second line of the log says in each case which `PATH` it was, where it came from and why. That line isn't in `output_bytes`.
- **It is a login shell and no interactive one.** Interactive shells want a terminal, and may start something in it or ask. So what stands only in `.zshrc` or `.bashrc` doesn't count. It belongs into `.zprofile` or `.zshenv`, or `.profile`. Homebrew's own line is there already. csh and tcsh take `-l` only alone, so they give no answer.
- The command doesn't ask: it runs in a terminal and has that `PATH`. Neither does an ordinary start, whose log and environment stay as they were.

**What a press on *Build* means has to be plain**, because a release brings the commands and the computer brings the programs:

- A name without `/` is looked for only in the absolute parts of `PATH`. An empty part or `.` would find a `cargo` that lies in the unpacked source.
- Such a name starts a program of this computer, with whatever arguments the release gives it. That can be `rampe` itself, and so another permission. No rule for names can stop that, because a script could do it too. So the question for the permission names the programs that are on this computer already, and before the first build of a release the window shows both commands, `build` and the one of `run`. It shows them for as long as there is something to build, and all of them if there are several actions.
- Wherever the window shows a command, its arguments are escaped as in `releases show`. They may have any character, because `sh -c` needs that.

**A build is recorded as a run**, with its log, its end and the action `build`, and has `made_here: "build"`. Starting what was built has `made_here: "run"`. An ordinary run has no such field.

- **A failed build goes back to the build server** like a run that ended badly, by the same setting, also one whose program isn't there. `--no-report` keeps it here. Nothing goes to GitHub. Whoever published source that can't be built needs to hear it. One that succeeded or was stopped stays here: `runs wait` would take it for somebody who played. `runs send` refuses one that succeeded for the same reason, and sends one that was stopped if somebody asks for that.
- The first line of the log says that this was built, or ran, on that computer from source. A build server from before this drops the field `made_here` and keeps the log, so it can't be mistaken there. `output_bytes` doesn't count that line.
- The window says of each run whether it was a build, or started what was built, here or on the computer that sent it. *Built.*
- The window asks for no note about a build. One can be written on its page. It shows the log of a build beside its release while that runs and when it has failed. If nobody is looking at that release when it ends, a message says what came of it.
- Some tools end well when somebody stops them. The window that did that says *Stopped*. The record has only how it ended, so any other window says *Finished*, and the release says that it needs building.

## Projects

*Built*: `rampe project` and [the page in the window](ui.md#projects). Why it is like this: [ADR 0003](adr/0003-projects-are-git-checkouts.md), and for [changes that are set aside](#changes-that-are-set-aside) [ADR 0005](adr/0005-changes-can-be-set-aside.md).

A project is a git repository that a person added. Rampe clones it, opens each branch in a folder of its own and sends what the person changed back to a side branch. A release can [name a branch](#a-release-that-is-a-branch) and be opened as one. That changes nothing about signatures or about trust in a project. **A branch is not signed.** Whoever can push to the repository can run programs on this computer once somebody opens it. `project add` says that and asks. Nothing but a person's press adds a project or starts a program from one.

### `[checkout]`

How to open a worktree is in the `rampe.toml` at the top of that worktree, as the files are now. A manifest with another name or in another directory doesn't count here.

```toml
[checkout]
label = "Open in Godot"
[checkout.open.macos-arm64]
command = ["tools/edit"]                  # started at the top of the worktree

[[checkout.file]]                         # optional: a file that git doesn't have
target = "macos-arm64"
from = "App/bin/libengine.dylib"          # in the build of a release
to = "engine/bin/libengine.dylib"         # in the worktree
made_from = ["engine/native", "models", "tools/build"]   # it fits where these are the same.
                                          # The scripts that make it belong here too
```

- **The program is always a file in the worktree**, also as a bare name, and no link out of it. It starts with the `PATH` of the login shell, as a [local build](#local-builds) does.
- **A release only says which branch it is.** Nothing of the section itself is in the record. `rampe publish` checks it, and [builds nothing](#a-release-that-is-a-branch) if every file is in an earlier release. A Rampe from before it refuses the whole manifest, so update the publishing machine first.
- **A file from a release** comes only out of a build that was [verified and unpacked](#payload-archives) like any other. `to` stays in the worktree, no link is on the way to it, and git has to ignore it and not track it. Otherwise it would come back as a change of the person's. What is there already and isn't from Rampe stays.
- **A release fits** if git has the same at all `made_from` paths in its commit and in the worktree's, and the person has changed nothing there. Whatever else differs doesn't matter. Of several, one whose manifest says the same about building the file comes first, and then the newest. Whether it is here already doesn't count, because two people would have different files for the same commit. Only if the newest can't be had, one that is here is taken, and the output says so. A file that is in place stays while it fits and was built as the manifest says now. If no release was built like that, it stays too, and the output says it. A release that was published with uncommitted changes counts only if no other fits, and the output says so, because its commit doesn't say what it was made from. If the commit of one of the newest five isn't here, Rampe asks the remote for it.
- **If none fits**, `open` refuses and names the nearest one. `--anyway` takes that, or goes without a file.

### What is where

| Where | What |
| --- | --- |
| `projects/<name>/project.toml` in the store | The address, where the worktrees go, and whether changes are sent by themselves |
| `projects/<name>/repository` | The clone, without files. All worktrees share it |
| `projects/<name>/trees/<hash of the branch>/` | What Rampe knows about one worktree, its locks, the log of its program, and in `draft.txt` what was typed in the window and not sent |
| `~/Rampe/<name>/<branch>` | The worktree. `--dir` puts it somewhere else |
| `~/Rampe/<name>/.<branch>.rampe` | The files of a change [while it is made](#how-files-change). It is on the same disk, so that a file can take the place of another in one step |
| `~/Rampe/<name>/<branch> (kept)` | Files of the person's that could not stay in the worktree. Rampe never removes them |

- **The folder of a branch is one name.** `look/warm` goes to `look-warm`, because `look` can have a folder too. If a Mac would take two names for the same, the second one gets a number. Everything but letters, digits and `-_.+` becomes `-`.
- **The folders are the person's.** No cleanup touches them, and `storage show` doesn't count them or the clone.
- **Don't rename or move them.** If one has another name in the same place, Rampe finds it there, says so, and does nothing until it is back. One that was moved elsewhere looks like one that was removed.
- **The address** is `https://`, `ssh://`, `user@host:path` or a directory. Everything else is refused: `ext::` and its like start programs, `http://` and `git://` can be changed on the way. So is an address with a login in it, because it would be stored.

### Side branches

A worktree is on `rampe/<branch>/<n>`, a branch of its own. `send` commits everything that git doesn't ignore and pushes it there.

- **Rampe pushes nothing outside of `refs/heads/rampe/`, and never by force.** There is one place in the code that pushes, and it takes a type that can't name anything else. It asks the remote first. If somebody has that number, or has added something to it, the changes go to the next one. What the person's git is set up to push besides doesn't count. **It asks again afterwards** and says "sent" only if the commit is there, whatever git's exit status was.
- **Commits have the person's name** from their git. If there is none, `send` says how to set it, before it commits anything. They aren't signed, because that can ask for a password, and hooks don't check them.
- **Files over 50 MB** are named and not sent without `--large`. A repository inside of the worktree is never sent, because git would only send its name.
- **Words for `-m` that go nowhere** are answered with that. It happens when everything was committed before, by hand or by a `send` that didn't get through.
- **After `close` and `open`** the worktree starts from the branch. If changes from before were sent and nobody has taken them over, `open` names their side branches.
- `get` moves to the newest commit of the branch if there are no commits of the person's, and merges otherwise. **The merge is made before a file is touched.** If it conflicts, `get` names the files, and the worktree never was anything else.
- **A branch that was rewritten** is no problem without own commits. With some, `get` says so and offers `again`, which starts from where the branch is now on the next side branch. The one before stays at the remote.
- **A branch that is gone** after its merge breaks nothing. The worktree stays, opens and sends.
- **What was sent stays sent**, also when somebody has taken over the side branch and removed it.

### Opening a release

`rampe project open --release RELEASE` opens a release as the branch that it names, with everything **up to the commit of the release and not to the tip**. What somebody pushed after it can be half done.

**A release adds no trust and no project.** It is only opened from a project that a person added, if all of this is so:

- The clone has the commit, from the project's own remote.
- The commit is on that branch there. If the branch is gone, as many are after their merge, it is on some other one. A side branch, a tag or a commit without a branch doesn't count. After a merge with squash the commit is on none, so the release can't be opened any more. If the folder of the branch is still here and has the commit, the refusal names `rampe project open NAME BRANCH`, which opens it as it is.
- The `rampe.toml` at that commit is about the same app.

So a signature alone opens nothing. If several projects have it, the one with the branch open counts, then the one with the address in the release. If none has it, Rampe asks the remotes of those that are for the app. The address in the release is only shown, with the `project add` that a person could decide for.

**A compiled file comes from the build of the release itself, if it has one**, also if one is in place that was made from the same. So `--build` brings a new file to everybody. Two things stay: a file that the person has put there, and that of a later release which the folder has already.

What happens to the folder:

- **There is none**: it is made at the commit of the release.
- **It has the commit**: it is opened as it is, with what the person has changed and whatever is new on the branch.
- **It is behind**: it is brought to the commit by the rules of `get`, which is the same code. Changes have to be sent first or [set aside](#changes-that-are-set-aside), and the program has to be closed. Without own commits the folder is then exactly at that commit, otherwise both are merged. A conflict changes nothing, names the files and offers `again`.
- **The branch was rewritten**: if it doesn't have the commit any more, that is refused, with the way to open the branch as it is now. If the folder has own commits on what the branch was before, nothing changes and `again` is offered. That needs a branch to start from. If the branch is gone and the release is on another one, which it was merged into, the way on is to send, to `close` the folder and to open the release again.
- A release from a part of the branch that was merged into it, next to what is here, takes nothing away from the folder. Both are merged.

`project status` says which release a worktree is at: the newest of the branch whose commit is in it. `project branches` names the newest release that is on a branch, also if the branch has gone on since. `project status --release` tells how a release stands to the projects here, and asks no remote.

### Changes that are set aside

*Built*, also [in the window](ui.md#changes-that-are-in-the-way).

Changes that weren't sent don't have to be in the way. `project set-aside` takes them out of the folder and keeps them, all or only some files. The folder is then as its last commit has it, and what git ignores stays. `project discard` does the same with a mark: Rampe forgets them once they have been too old, after 14 days, for one more day.

**What is set aside is one commit in the clone** on top of the one that the folder was at, under `refs/rampe/aside/<id>`. When it was, the branch, what the person had typed and whether it was discarded are in its message. There is no second place that could say something else.

- It is on no branch, and nothing pushes it by itself. It is by nobody, so it works without a name in git. No hook runs for it and nothing is signed.
- **The commit and its name are on the disk before a file in the folder changes.** Then the files go in the way that [all files change](#how-files-change), with the same promises about interruptions, a full disk and an editor that saves meanwhile.
- With one of two names that are the same file on a Mac goes the other one too.
- It is refused while the program runs, which would write its old files back, and for submodules and repositories inside, like `send`. There is no limit on size, because it goes nowhere.
- The name keeps it from every git that tidies up, also from `gc --prune=now`. `git lfs prune` doesn't know such names: large files that were only set aside can go if somebody runs that by hand.
- **Files that git writes in another way than it stores them** come back too: other line ends, or what a filter such as that of LFS makes of them. Before a file changes, Rampe compares what git has written with the commit, by the rules in the `.gitattributes` of the commit that comes. That is so for every change of the files, also for a plain `get`.
- **What git's own rules change comes back as git writes it.** With `text=auto eol=lf`, a file with CRLF comes back with LF. A filter that leaves something out leaves it out here too. The bytes of before are nowhere then. `send` stores the same, but there the folder keeps its file.
- **Nothing discarded is forgotten because a clock was wrong**, when it was discarded or now. The first time that Rampe finds something too old it only writes that down, in `aside-old.json` next to the clone. It goes if it still is too old a day later. If the file is lost, the day begins again.
- What is forgotten takes space until git tidies up, and [in a clone it never does](#git). It only has no name any more. `project remove` and `project add` make a small clone.

**New commits and releases can set changes aside in the same step**, with `--set-aside` on `project get` and `project open --release`. The rule is that **either both are done or nothing is**. The files go from what they are to the new commit with one plan. If something fails or somebody stops it before the first file changes, the changes never left the folder and nothing is set aside. After that it can't be stopped, and after a kill the next command goes on to the end. If there is nothing new, nothing is set aside.

- **Commits of the person don't keep anything out either then.** If they can be merged, they are, as always. If not, or if the branch was rewritten, the folder starts again on the next side branch, as with `again`. What was sent stays on the one before. Commits that were never sent are set aside together with the changes, and the side branch before goes back to what was sent.
- What the branch had brought into the folder before isn't the person's, also if a commit that was never sent is on top of it. It isn't in the list of files, and doesn't come back.
- **Before anything goes aside for a release, Rampe looks whether it can be opened**, as far as the commit says it: its `rampe.toml`, the program, and whether a release has the compiled files. If not, nothing changes. The rest shows only later, such as a server that is away or a program that doesn't start. Then the changes stay aside, because the folder is at the release now, and **the error names them and the command that brings them back**. So does every later error of opening that branch, until nothing is set aside there any more that wasn't discarded.
- If nobody can tell which commits were sent, none of this is done, and `get` answers as without `--set-aside`.

**Bringing back** is a merge with the folder as it is now, also after new commits, a rewritten branch or changes to other places of the same files. The common state is what the changes were made on. What comes back is a change that wasn't sent, and commits that were set aside come back as that too, without their messages. If a file doesn't fit, nothing is touched and it is named. It is off the list only once all files are there and on the disk. A computer that crashes right in between has it in both places. A file that git ignores by now is brought back as one that git knows of, or nobody would hear of it.

**Sending it as it is** puts it on a side branch of its own, with the next free number and by the same rule as every push. Something that was discarded is sent only by its id. The folder and its side branch stay. The commit goes on from where the changes were made, has the person's name, and says when they were set aside. The folder can send to a lower number later. So its time is that of sending, not that of setting aside, and an agent that lists side branches by `-committerdate`, [as it is told to](cli.md#open-a-branch-and-send-changes-back), finds what came last at the top. The folder doesn't get another number for that.

**Nothing goes quietly.** `close` and `remove` list what is set aside with everything else that is nowhere else, and want the same yes. What was discarded isn't asked about in `close`, because it stays in the clone until its 14 days are over and can come back into a new folder. `remove` lists it, because the clone goes. The window asks once about a folder with changes and all the rest: `Projects::before_discarding_and_closing` says what goes besides the changes, and after the yes they are discarded and the folder is closed. If something was changed after the question, or closing fails, the changes come back into the folder.

**An older Rampe** doesn't know about any of it. It ignores what is set aside and works with the clone as before. Three things to know if somebody goes back to one:

- Its `project remove` takes away what is set aside without a word.
- It forgets nothing after 14 days. The next newer one does.
- If a newer one was killed while it changed files, the older one can say that somebody has used git there, or show files of new commits as changes. Nothing is lost, and what was set aside still is.

### Nothing that wasn't sent is lost

- `get`, `again`, `close` and `remove` refuse while files are changed and not sent, and while the program runs. The way out is to send them, to [set them aside](#changes-that-are-set-aside) or to discard them. `again`, `close` and `remove` also refuse while there are commits that nobody sent. A merge that `get` has made from commits that are all at the remote isn't one of them. `remove` also looks for stashes, and for branches and worktrees that somebody made by hand.
- **The program has to be closed before `get`**, because an editor keeps the files that it has read. After a `get` it would save the old ones over the new, and that looks like a change of the person's. There is no switch for it. Looking for new commits goes on.
- **What git ignores is only on this computer.** `status` names it with its size. `get` and `again` never write over it. `close` and `remove` would take it away, so they list it and want a yes: a question in a terminal, `--yes` in a script. What Rampe has placed there itself doesn't count. Where a large file is named, the advice says so too: whoever puts it into `.gitignore` keeps it only here.
- **`close` refuses if there is a repository inside** that has anything its own remote doesn't: a change, a stash, a commit on a branch or on none. Git says nothing of one in a directory whose files the outer one tracks too, so Rampe looks for them itself. If everything is at its remote, it is listed too, and the question says that it is a repository of its own. `close` also refuses for a submodule that somebody has set up, and for changes that git was told to overlook. Each refusal says how to go on. `remove` checks all worktrees before it closes the first.
- If the `.git` of a folder is gone, Rampe names the files in it that are in no commit. The person moves them away and removes the folder, and `open` makes it anew.

### How files change

Rampe can be killed at any time, a disk can be full, and an editor that Rampe knows nothing about can save at any moment. So **no git ever writes into a worktree for Rampe.** One that goes on by itself after Rampe was killed would write over what somebody saves then.

1. Git writes the new files into `.<branch>.rampe` next to the worktree. Rampe waits until they are on the disk, and checks each against the commit. If one is wrong, as on a full disk, nothing has changed yet and nothing will.
2. Rampe writes down what has to be done with which file, and what is in it before and after.
3. It looks at each file right before its turn. The new one then **trades places** with it, in one step where the disk can do that. The old one stays in `.<branch>.rampe`.
4. When all are there, the branch moves on. After a fifth of a second Rampe looks at the old ones again and only then removes them.

**A computer that crashes** leaves the old or the new content too, never an empty file. So Rampe also waits for the disk before it writes down that all files are there, and before it forgets the plan. It doesn't do that file by file, which can take half a minute for a thousand: on Linux it writes down what was changed on that disk (`syncfs`), on a Mac it gives the disk all files and lets it write them down once (`F_FULLFSYNC`).

**A file that is neither the old one nor the new one is somebody's work.** Rampe merges it with the new version, as git would. If that isn't possible, the new version stays, and theirs goes into the folder `<branch> (kept)` next to the worktree, under the same name. The command says so, and `status` does until somebody has removed it from there. It also says that putting the whole file back undoes what the branch has changed in it.

- **After an interruption** the next command goes on with the plan, by the same rules, and says how many files came. Before a plan is written nothing has changed, so there is nothing to do.
- **Git's lock on the index is Rampe's** for as long as files change, so nobody commits, switches or merges in between. After a kill it is still there. The next command of Rampe's takes it over, and git says what it always says about it.
- **If somebody uses git all the same** while the files are half way, what they did counts. But their commit can have old versions of some files on top of the new commit. `send` compares each file of that change, and `get` does before it merges, because nobody could tell afterwards. If a commit would undo something, it names the files and the command that brings back the newer ones, or says which ones to delete because the newer commit doesn't have them, and does nothing.
- **An editor that saves its old version after `get`** can't be told from a person who means it, so Rampe sends that like any other change and says nothing. A remark about it was built and taken out again: it came in the most ordinary round, in which the agent sets a value and the person tunes it.
- **`close`** renames the whole folder first and looks at it once more. If somebody has saved something in that moment, the folder comes back. What a program saves in the old place after that stays there and is named.

The tests kill Rampe before and after every call of git and at every point where it changes files. They save files at these points in the ways that editors do. A random run with fixed seeds mixes a person, an agent, plain git and kills, and looks after each step for every line that somebody has written.

- **A lock file of git's that was left behind** is named, with what to do. Rampe removes only its own, because it can't know that no other git is at work.
- The program goes on when Rampe ends, by Ctrl-C or otherwise. It holds a lock, so a second `open` is refused for as long as it runs. Its output goes straight into the log.

### Git

Everywhere else Rampe shields git from the computer's settings, because [a release must not depend on them](#source-payloads). **Here it is the other way round on purpose**: it runs the git of the person with their configuration, because that has their name, their login and their filters. It takes git 2.38 or newer, and Apple's is 2.39. Whether git works is tried once and not at every look, because on a Mac without the command line tools each call of `git` opens a dialog. There Rampe asks `xcode-select -p` first, and says that `xcode-select --install` brings them.

- **It asks nobody anything.** No terminal, no window for a password, and `ssh` in batch mode. What needs a login fails with what to do about it and then git's own words, and logins in addresses are masked in them.
- **The limit is on silence.** A clone or a push may take as long as it gets on, and git is stopped with everything it started when nothing was heard for two minutes. `project add` shows git's progress. Opening a worktree that is there asks the remote for 20 seconds at most, and another Rampe is waited for 30 seconds.
- **Git never tidies up a clone.** By itself it would do that in the background after some commands, and git 2.54.0 loses commits then: in 17 of 18 repositories with nothing but plain git, and in none without the tidying. So a clone has `maintenance.auto = false` and `gc.auto = 0`, which counts for everybody who uses git in it. One from an earlier Rampe gets them before the first command that writes. The price is that **a clone only grows**. `project remove` and `project add` make a small one.
- **Every commit is on the disk before git goes on.** By itself git doesn't wait for that. After a crash some seconds after `send` there were empty files in the clone, and git could do nothing with it any more. So a clone also has `core.fsync = all`, and `core.fsyncMethod = batch`, which waits once for all files of a commit. Without the second, a commit with 1,000 files took 24 seconds on a slow disk, and 0.4 with it.
- **If git can't read a clone all the same**, every command says that the files in the folders are all there and how to go on: give the project's directory in the store another name, add the project again and open the branch, which makes a new folder next to the old one. Nothing is removed on that way, so it can't take away the only copy of something. `project remove` can't do it, because nobody can tell then what was sent.
- **Submodules are left alone.** Changes in one belong to another remote, so `send` refuses, names it and says what to do. It also refuses a commit in which somebody has put a repository as it lies there: git takes only its name, and the agent would get an empty directory.

### What the first version doesn't do

- **Branches whose names differ only in upper and lower case**, on a disk that takes them for the same, as a Mac's does. Git can't keep both, and newer versions refuse to fetch then. Rampe passes that on or says which name is the trouble. One of the two needs another name.
- **Keep the person's hooks out altogether.** `send` skips the ones that check a commit, but `prepare-commit-msg`, `post-commit` and `pre-push` run if the person has them.
- **Speak of stashes and other branches in `close`.** They stay in the clone and nothing is lost, but it doesn't say that they are there. `remove`, which would take them away, refuses.
- **Tidy up clones.** It needs a moment in which nobody else uses the clone, or a git that is known to do it right.
- **Know a person's deletion from a missing file.** If they delete a file while a change is interrupted, the next command brings the new version.
- **Notice an old version of a file** that a program had open during `get` and saves later. It looks like the person's change. One that is older than the last change and is saved while files change is merged like any other, so what came before that change can be missing from it.
- **Tell what the app can make again from what is only here.** Git ignores both, such as an editor's cache of a gigabyte and a drawing that nobody has added. So `close` asks about the cache each time. An idea for later: a list in the manifest of what the app rebuilds, which `close` then leaves out of the question.
- **Protect a program that keeps a file open for longer** and goes on writing into it after the last look. Most editors open a file, write it and close it.
- **Send to an address that is only for pushing** (`remote.origin.pushurl`) and is another repository. Rampe looks for the side branch where it fetches from, and says that it isn't there.

### For the window

`Watcher::look` in `rampe-core` is for a timer. It says how all worktrees are, and does at most one thing over the network: it asks one remote for news, each once a minute, or sends one worktree where `project auto` is on and no file has changed for 15 seconds. It waits for no lock. A remote that is silent costs a minute, and what gets on may take longer, so it needs a thread of its own. If many files have a new time without new content, git would read all of them at every look, so a slow look lets git write the times down, at most every five minutes. A project whose `project.toml` can't be read stops no other: `Projects::unreadable` names it. After a failure it waits longer each time, up to a quarter of an hour. While something is in the way, such as a large file, it says so and sends nothing. **Without a window nothing is sent by itself.**

**For a release that names a branch**: `Projects::standings` says for many releases at once whether a project has the commit, the label of its button, the folder with everything that isn't sent, and how many commits opening would bring in. `Standing::in_folder` says that the folder has the commit: then `Projects::open` opens it, also if the release itself is `OnNoBranch` or `NotOnBranch`. After a `Conflict` or `Rewritten`, `Worktree::gone` says that `again` has nothing to start from. It asks no remote, and takes the worktrees that the `Watcher` has just seen. `Projects::open_release` opens one. Its result has no program if there is a conflict or the branch was rewritten. `Worktree::release` is the release that a folder is at. The `Watcher` reads the records again only if a release came or went.

**For what is set aside**: `Worktree::aside` has it for each branch, the newest first, with its files, its time and `Aside::until` for what was discarded. The `Watcher` and `standings` fill it in. Its names come with the one call that lists the branches, and git is asked about each only once. `Projects::set_aside`, `discard_aside`, `bring_back` and `send_aside` do the rest, and `Getting::aside` and `Opening::aside` set aside first. `Projects::asides` also has what was discarded in a folder that is closed by now. If opening doesn't work, `Error::aside` is what is set aside and not in the folder, from now or from an earlier try, and `aside_text` the line about it in the message.

`Projects::how_to_open` reads the label of `[checkout]` from a commit, before there is a folder. It checks out nothing and starts nothing. `new_commits` says what `get` would bring. `sent_at` says when something last went. It is read from a file of git's that git may tidy away, so sometimes nobody knows.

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
                                    which address or repository and keys
github/<source>.toml                signed releases on GitHub: repository, address and keys
github/rename.json                  only while one of these gets another name
tokens/<source>                     what reads a private repository: address, repository and token.
                                    0600 in a directory with 0700
building/<source>.toml              only while building is allowed for it: for which address or
                                    repository and keys
rename.json                         only while a source gets another name
keys/publish.key, publish.pub       only where something is published
releases/<source>/<app>/<release>/  release.json, release.sig, and the markers `pinned`,
                                    `lease` (its time says when somebody last fetched or ran it),
                                    `expired` (the server lost the files) and `prepared`
                                    (got unasked, and not fetched or run since), and `opened`
                                    (somebody opened its branch as this release). Also
                                    `repository`, if it came from one on GitHub: which one. And
                                    `checkout.json`, if it was published here and names a branch:
                                    which release has each of its compiled files
releases/<source>/<app>/<release>.removed
                                    somebody removed it here, so it isn't downloaded unasked
blobs/<sha256>                      payloads as published or downloaded
partial/<sha256>                    downloads that aren't complete
builds/<sha256>/                    the same, unpacked
made-here/<id>/                     made on this computer from a release's source: `tree`, `lock`,
                                    and `made.json` when it is finished
unsigned/<name>/                    not built: an unsigned branch with all that is of it
runs/<run>/                         run.json, output.log, files/, lock. Also received reports.
                                    `repository` as for a release, and `made-here` with the id
                                    of what was built here, if this was in there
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
- **A build stays as long as a release that stays needs it.** One that [names a branch](#a-release-that-is-a-branch) and was published here can have its compiled files in the build of an earlier release. `checkout.json` beside its record says in which. If several have the same file, the pinned one or the newest stays for it. If that note is gone, all builds of the app stay with the release. The one that is needed says `needed`. On a launcher there is no note, because it can download the build again. Whoever removes a release by hand removes its build, whoever needs it.
- **A release without a build pushes none out.** `keep_newest` counts the releases with a build among themselves. One without is kept, and keeps what it needs, if it is among the newest of all or young enough.
- **An old release whose files all belong to one that stays** stays with it and isn't counted as expired. If only its source does, its builds go and it has expired. The source can still be unpacked as long as the other one keeps it.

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
