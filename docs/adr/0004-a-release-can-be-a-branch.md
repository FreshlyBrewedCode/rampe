# 0004 · A release can be a branch

2026-12-29 · accepted for a first version, the user tries it before more is built. Goes on from [0003](0003-projects-are-git-checkouts.md) and changes none of its rules about trust, folders and side branches.

## Context

Projects were tried for two days. Opening a branch and sending changes back works, and felt quicker than releases. What was missing is what releases do well: saying what is new, what it is about, and that somebody put it there to be tried. A list of branches says none of that. The subject of the last commit is often a remark about bookkeeping, and most branches are nobody's invitation.

One round showed how the two ways miss each other. A person sent changes from a branch. The agent took them over, went on in a *new* branch, and published each round as a release, as before. The branch that the person had open never got anything, and nothing pointed to the new one. So they went back to releases, where nothing they change is kept by git.

## Decision

**The list of releases is the one place where something new appears. Git is how it is opened.**

1. **A release can name the branch that it was made from.** `rampe publish` writes it into the signed record if the manifest has a `[checkout]`. It first makes sure that the commit is on that branch at the remote, and otherwise refuses and says what to do. So whoever publishes needs no new command, and learns the one new rule from the command itself.
2. **On a computer that has the project, such a release opens as a folder.** Its main button is the app's own label from `[checkout]`. It opens the branch in its worktree, with everything up to the commit of the release, and changes go back as in 0003, on the page of the release.
3. **Up to the commit of the release, not to the tip.** A release says "this state is ready". What an agent pushes afterwards can be half done.
4. **A release never adds trust.** It is matched to a project that the person added, by the app and by its commit being on that branch at the project's own remote. Without such a project it is what it was, and its page says how to add one.
5. **It needs no build if there is nothing new to compile.** If each file of `[[checkout.file]]` can come from an earlier release that fits, `publish` builds nothing, and the release has only a title, notes, a commit and a branch. It is there within seconds. `--build` makes the builds all the same.
6. **The page of projects stays for the rest**: the folders on this computer, their changes, the settings, and any branch by search. It no longer opens with a list of everything that exists.

## Consequences

- The record gets a new field and may have no build, so this is format 4. Every other release is written as before, byte for byte. An older Rampe says "update Rampe" about such a release, also if it has a build. So everybody who should open it is updated before the first one is published, and `--no-branch` helps until then.
- A build that other releases take a compiled file from must not be cleaned up before them.
- A release without a build can't be opened by a computer without the project. The publisher decides that, with `--build`.
- A new branch for each round costs a new folder and a first opening each time. Going on in the same branch while somebody tries it is better, and Rampe can only say so.
- Still open from 0003: the editor's log and a note without changes. With a release to hang them on there is a place for them, after the first try.
