# 0002 · Working copies come from the release, and changes go back as a report

2026-12-23 · not accepted. On 2026-12-27 the user chose git on their computer: [0003](0003-projects-are-git-checkouts.md) replaces this, except for the part "Rampe replaces itself with one press", which still waits for the user

## Context

The user asked for "Open in Godot" as a secondary action, also for a build server's work in progress, "then handing changes back", through git and GitHub. Since 2026-12-22 one app does this by itself: its release carries a script that copies the project to a folder, opens the editor and puts the changed files into the run's report. Rampe only starts an action and sends a report. It doesn't know the copy, can't open it a second time, can't say what changed, and the changed files end as loose files on the build machine.

Three things are fixed already. The launcher's computer needs neither a toolchain nor a checkout for the normal path. Nothing unverified runs. Rampe knows nothing about a particular app or editor.

The user also asked that Rampe replaces itself when a newer release of it is there. Today a person presses Download and "Install and restart".

## The question

Where does the copy that an editor opens come from, and how do its changes become a branch?

**A · The app does it, as today.** Each app carries its own scripts for copying and for collecting changes. Nothing to build. Every app solves the same problem again, and Rampe can't show a copy, reopen it or clean it up.

**B · A git checkout on the launcher's computer.** Rampe clones the repository at the release's commit, and pushes a branch when the person is done. This is what "through git and GitHub" says literally. It needs git and credentials for the repository on every computer that edits, and on a Mac git comes with Xcode's tools. It can't open work in progress that was never pushed. And a clone isn't covered by the release's signature: what the editor opens would be whatever the remote says that commit is.

**C · The release carries its source, and the build machine makes the branch.** A release can have a *source payload*: the project's files as they were when it was published, signed like a build. The launcher unpacks it into a folder of the person's own and runs the editor action there. When the action ends, Rampe itself compares the folder with the signed payload and sends what changed with the run's report. On the build machine a command turns such a report into a branch on top of the commit that the release names, and pushes it. Git and its credentials stay where the repository is.

## Decision (proposed)

**C.** It keeps all three fixed things, and it is the only one that opens work in progress.

1. **A working copy is made from a release's source payload**, verified like a build before anything is unpacked. It lies outside the store, in a folder that the person chooses once (default `~/Rampe/<app>/<copy>`), because an editor and a person work in it and no cleanup may ever take it. The store keeps a small record of each copy: where it is, and from which source, release and payload it was made.
2. **An action can say that it works on a copy** (`on = "copy"` in the manifest, a new record format). Its program is a file of the source payload, as an action's program is a file of the build today. Which editor that starts and how it is found is the app's business, in its own script. Rampe gives it the copy's folder and waits.
3. **A copy can be opened again.** The window lists the copies of an app with the release they came from. "Open in …" on a release offers to go on with a copy of it or to start a new one. A copy is never updated to another release by Rampe: a newer release means a new copy, and merging is git's work on the build machine.
4. **Rampe says what changed**, not the app: files added, changed and removed against the signed payload, by content. They go with the report, under the limits and the name rules that report files have already. What doesn't fit is named and stays on the person's computer. The manifest can name paths that never count, such as an editor's cache.
5. **A branch is made by a command on the build machine**, `rampe changes branch RUN`, run by an agent or a person, never by the server. It writes two commits without checking anything out and without running a hook: the payload as it was published on top of the release's commit (empty if the tree was clean), then the person's changes, with the note as the message. The branch is `rampe/<app>/<run>`. Pushing it is `--push`, a deliberate step with the repository's own credentials. The server stays as it is: it stores a report and runs nothing.
6. **Changes are data from another computer**, like every report. The command refuses the paths that a report refuses, and anything that git would run or read as configuration (`.git`, `.gitattributes`, `.gitmodules`, hooks) unless the manifest allows that file by name. Nobody is asked to trust a branch more than the person who wrote it.
7. **GitHub is one more place where releases can come from** (wave 2, item 6), not the way changes travel. A computer that has git and wants to push by itself can do that from the copy's folder by hand. Rampe doesn't need it.

**Rampe replaces itself with one press.** When a release of the app that this launcher was installed from is ready, from the same source and key, the window says so in one line with a button, "Restart to update". It never happens unasked: a signed release is still a program that starts with the person's rights, and "a person presses" is the rule that holds everywhere else. A switch in Settings, off by default, makes it happen when the window is closed. What tells a launcher which app it is, is a file that the install action writes, so the crates still know no particular app.

**The earlier game launcher** goes when the user says that this covers its daily use. Rampe removes nothing of it.

## Consequences

- Item 7 of wave 2, source payloads, becomes the base of wave 3 and is built first. A source payload is as large as the project. An app can leave out paths, and whether a release carries its source is the publisher's choice per release.
- A release without a source payload has no "Open in …". For a GitHub release made elsewhere that is the common case.
- Changes arrive as a report, so they have a report's limits: 256 MiB and 1000 files. A larger change needs git on the person's computer, by hand.
- Two people who change the same release make two branches. Nothing merges them.
- The record format rises once more, for the action on a copy and for what a source payload leaves out. Launchers that weren't updated say "update Rampe".
- The script that the first app carries today becomes a few lines: find the editor and start it.

## What the user decides

1. **C, or git on the Mac (B)?** C is recommended. B is the answer if pushing from the Mac itself matters more than opening unpushed work and keeping the Mac free of git.
2. **One press for a new Rampe, or silently?** One press is recommended, with the switch for "when I close the window".
3. **Where copies live.** `~/Rampe` is the proposal. The first app uses `~/RampeWorkshop`.
