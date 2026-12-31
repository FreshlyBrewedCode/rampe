# Roadmap

Each wave ends with something to try. The current one is specified, later ones are intentions.

## Before wave 1 · two questions, answered

- **UI on a Mac: yes.** A GPUI app builds on a hosted macOS runner, opens, takes `rampe://` links and runs from an ad-hoc signed bundle. The Mac needs neither Xcode nor Rust. A browser download of the bundle is blocked by macOS, so the build server hands it out and `curl … | tar -xz -C /Applications` installs it ([the server](server.md#hand-out-the-launcher)).
- **Games from Linux: yes.** Godot projects exported on the Linux VM, including a Rust extension linked with zig, start on a hosted Apple Silicon Mac. Arguments reach an exported game only after `--`, so an action's command ends with it and variants append.

Neither was checked on a person's own Mac before wave 1's playtest.

## Wave 1 · from an agent to Play · done 2026-12-22

An agent publishes the game from the VM with one command. It appears in the launcher on the MacBook, signed and verified. Pick a variant, press Play, and the log and a note come back to the agent.

Built: core model, manifest, signatures, store with cleanup, build server, CLI, the first window with Releases, Runs and Storage, and the Mac app handed out by the server.

**Playtest on the user's Mac:** install without a macOS warning, the server trusted through its link, two releases, five runs with three variants, all reports back. A release published during the session appeared by itself. The name Rampe stays for now.

What it taught:

- **Notes get lost.** A report went out two minutes after a run, and a note written later stayed on the Mac. Four of five reports arrived without one. A note has to be able to follow its report.
- **Settings are missing**, in the user's words for "apps, build servers, auto download and build, cleanup".
- **The manifest is too thin for real apps**: no default or required variant, no action meant only for agents, no extra arguments for one run, and the recorded commit is the packaging commit and not the app's revision.
- **A new version of the launcher needs a Terminal line again.** That is one step too many for every change.

## Wave 2 · settings and other ways in

Roughly in this order. The first group is small and goes first.

1. **Notes that arrive.** The report goes back at once, a note follows whenever it is written, and the window asks for one when a run ends. *Built.*
2. **A better manifest**, with a new record format: default and required variants, variants limited to actions, hidden actions, `rampe run … -- ARGS`, the app's own revision in the release. *Built.* A release that uses none of this is still written as format 1, so launchers that weren't updated keep reading it.
3. **Rampe as a release of itself**, so a new launcher arrives like any other release. *Built*: its action replaces the app and restarts it ([how](ui.md#a-new-version)). That a person still presses it stays until wave 3.
4. **Settings**: sources (add by pasted link, rename, remove), per app what is prepared in the background (nothing, the newest release, all), the cleanup policy with an automatic mode, whether reports are sent. The same for a linked server where the server allows it. *Built.*
5. **Background preparation** of builds, as the setting says. *Built.*

Items 1 to 5 are built and reviewed, and the build server runs them. They wait for the second playtest on the user's Mac, which decides whether Settings does what was asked for.

6. **Other sources**: [GitHub releases that carry Rampe signatures](architecture.md#github-releases), of public repositories, with a token for private ones, and in the window. *Built*: `releases export`, `scripts/publish-github`, `source add --repository`, `source token`, and the same in Settings.
7. **[Source payloads](architecture.md#source-payloads) and opt-in [local builds](architecture.md#local-builds)**, including the fallback when a release has no build for this platform. A release can carry its source, and `releases unpack` puts it into a directory: *built*. With record format 3 it says how to build it: *built*. `rampe build` and `run --build` build and start it where a person allowed that: *built*. The same in the window: *built*.

Item 7 goes first, because wave 3 starts from its source payloads too. First a release carries its source without a new record format, then format 3 says how to build it, then the commands that build, then the window. **A Rampe that knows format 3 has to be on the build server and on the Mac before the first release uses it.** An older one on the build server shows such a release as refused, and cleans up nothing in its store while it is there.

**Proposed to leave out of wave 2, the user decides:**

- **Unsigned git branches.** They are [designed](architecture.md#unsigned-branches), small and last. On a computer without the app's tools they are only a list, so they wait until local builds are in use and somebody still asks for them.
- **GitHub releases made without Rampe.** Nothing says how to start them. A browser downloads them.
- Other git hosts, GitHub Enterprise, signed commits, building in the background, releases with source only.

## Wave 3 · working copies

**What works without it, since 2026-12-22:** an app can bring its own editor action. The first one is a game's workshop: its release carries a script that copies the project to a folder of the person's own, opens the editor on it and waits, and puts the changed files into the run's report when the editor closes. Rampe has no part in it beyond starting an action and sending a report. What it can't do is what this wave is for: Rampe knowing the working copy, changes as a branch, and opening a build server's work in progress.

**Decided on 2026-12-27:** [ADR 0003](adr/0003-projects-are-git-checkouts.md). A project is a git repository that Rampe clones and looks after, with a worktree for each branch, and changes go back on a side branch. The first version is [`rampe project`](architecture.md#projects) and [a page in the window](ui.md#projects), both *built*.

**Decided on 2026-12-29, after the first try:** [ADR 0004](adr/0004-a-release-can-be-a-branch.md). The list of releases stays the place where something new appears, and a release can be opened as a branch of a project. *Built* in core and on the command line: `publish` [names the branch](architecture.md#a-release-that-is-a-branch) and builds only what is needed, and `project open --release` [opens it](architecture.md#opening-a-release). The [window](ui.md#releases-that-are-a-branch) does all of that from the page of the release. **Before the first release that names a branch, everybody who should open it needs a Rampe that knows record format 4**, because an older one refuses the release, also if it has a build. Launchers can be updated first: nothing else changes for them. Until all have it, publish with `--no-branch`.

**Decided on 2026-12-31, after the first day with it:** [ADR 0005](adr/0005-changes-can-be-set-aside.md). What somebody has changed in a folder doesn't keep a newer release out: it can be [set aside, discarded, brought back or sent as it is](architecture.md#changes-that-are-set-aside). *Built* in core, on the command line and in the [window](ui.md#changes-that-are-in-the-way), where the button of a newer release does it by itself.

What was asked for: the user asked for "Open in Godot" as a secondary action, also for a build server's work in progress, "then handing changes back". Rampe stays ignorant of Godot: the app's manifest declares the editor action and what it needs. Rampe replaces itself when a newer release of it is there. Retire the earlier game launcher once this covers its daily use.
