# 0003 · A project is a git checkout that Rampe looks after

2026-12-27 · accepted for a first version, the user tries it before more is built. Replaces the proposal in [0002](0002-working-copies.md), except its part about how Rampe replaces itself.

## Context

In five days the first app was opened in its editor 36 times and played as a build not once. Those 36 sessions made 30 separate folders, one for each release, and nothing carried over from one to the next. What a person changed came back as loose files that an agent copied over by hand, and parts of it were left out. 0002 kept git away from the launcher's computer. The user is comfortable with git there. What they don't want is to look after branches and commits by hand.

0002 also said that a checkout isn't covered by a release's signature. That is only half true: a signed release names its commit, and git checks content against that name. What nobody signed is a commit that is newer than the release.

## Decision

**A second way to use Rampe, next to releases.** A *project* is a git repository that a person added. Rampe clones it, shows its branches, opens each one in a folder of its own and sends the person's changes back. Releases, their signatures and their rules stay as they are.

1. **Adding a project is a decision about trust.** Whoever can push to the repository can run programs on this computer once its branch is opened. Rampe says so and asks. No link adds a project, and nothing is opened, fetched into a working tree or started unless a person presses it.
2. **One clone, a worktree for each branch**, in `~/Rampe/<project>/<branch>`, so that several can be open side by side. They are ordinary git worktrees: every other tool works in them.
3. **A person's changes never go to the agent's branch.** A worktree is on a side branch, `rampe/<branch>/<n>`, that starts at the tip of `<branch>`. Rampe pushes only to `refs/heads/rampe/`, and never with force. A side branch can be thrown away. An agent reads it and takes over what was agreed.
4. **Rampe finds changes by asking git**, while the window is open, whether or not the editor is. *Send* commits everything that isn't ignored, with the person's words as the message, and pushes. A switch for each project does it by itself when files have been quiet for a while. It is off at first.
5. **New commits on the branch are offered, not applied.** *Get* commits nothing and loses nothing: with unsent changes it asks to send first, and it waits until the program is closed, which would save its old files over the new ones. Without own commits it moves forward, otherwise it merges. A merge that conflicts is undone completely, and the page says which files. *Start again* makes the next side branch at the tip and leaves the old one where it is, also at the remote.
6. **What git doesn't have comes from a signed release.** A build may need files that are ignored because they are compiled. The manifest names them, where they are in a release's build, and which paths of the repository they are made from. Rampe takes them from a verified release whose commit has the same content at those paths. If there is none, it says so, and a person can open the branch with the nearest one.
7. **How to open it is the app's business**: a program in the repository, named in the manifest. Rampe knows no editor.

```toml
[checkout]
label = "Open in Godot"
[checkout.open.macos-arm64]
command = ["tools/edit"]                  # started at the top of the worktree

[[checkout.file]]                         # not in git
target = "macos-arm64"
from = "App/bin/libengine.dylib"          # in the build of a release
to = "engine/bin/libengine.dylib"         # in the worktree, has to be ignored by git
made_from = ["engine/native", "models", "tools/build"]   # it fits where these are the same, with the scripts that make it
```

## Consequences

- The computer needs git and access to the repository. Rampe uses what the person has set up, asks for no password and stores none.
- "Nothing unverified runs" holds for releases. For a project the person's trust in the repository takes its place, once, when it is added.
- The section is for people who open a branch. It isn't part of a release, so the record format and the wire don't change. A Rampe from before it refuses such a manifest, so the publishing machine is updated first.
- A round of work needs a new release only when the compiled files change.
- **Not in the first version:** the editor's log and a note without changes don't reach the agent on this way. An agent learns about a side branch by fetching. Both are for after the first try.
- An editor that rewrites files when it opens them shows up as changes. The app commits what its editor writes, once.
- Folders are the person's. No cleanup touches them. Removing one is a press, and refused while something in it was never sent. What git ignores is nowhere else, so it is listed and needs a yes of its own.
