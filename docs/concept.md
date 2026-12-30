# Concept

## Why

Work in progress lives on a dev machine, often made by agents. The person who judges it sits at another computer. Between the two there should be one step: publish there, press Play here. Trying something must not need a merge, a tag, a toolchain or a terminal.

The first user is a Godot game explored by agents on a Linux VM and played on a MacBook. Rampe knows nothing about Godot or games.

## Words

- **App** · anything that can be launched. A small manifest in the app's repository, `rampe.toml`, describes it. One repository may hold several apps.
- **Source** · where an app's releases come from, as registered in a launcher. A *build server*, *GitHub releases* or a *git branch*.
- **Release** · one immutable version. Notes, a source commit, variants and what it offers per platform.
- **Payload** · what a release offers. A *build* is ready to run on one platform. *Source* can be built by whoever is allowed to. A release that names a branch may have none: it is opened as a *project* ([ADR 0004](adr/0004-a-release-can-be-a-branch.md)).
- **Action** · something you can do with a release, such as Play or Open in Godot.
- **Variant** · a named set of arguments or environment for an action. Three looks of one scene are one release with three variants.
- **Project** · a git repository that a person added, to open its branches in an editor and send changes back. It stands next to releases ([ADR 0003](adr/0003-projects-are-git-checkouts.md)).
- **Run** · one launch. Its log, the files the app left and your note form a *report* that goes back to the source.

## Principles

1. **The normal path is a ready-made build.** The build server prepares it, the launcher downloads and starts it. The launcher's machine needs no toolchain.
2. **Building locally is an explicit choice.** When a release has no build for this platform, the launcher offers its source, only if the user allowed building for that source. It never falls back silently.
3. **Nothing unverified runs.** Every release from a build server is signed. Registering a source also registers the key to trust. A bad or unknown signature is refused before anything is downloaded or shown as playable. A project is the one exception and a decision of its own: whoever adds it trusts everybody who can push there.
4. **Files have a lifetime.** Launcher and server both show what they keep, clean up by a visible policy and let the user pin what matters.
5. **Feedback comes back by itself** from releases that came from your own server. Sending anything to a third party stays a deliberate press.
6. **Agents are first-class users.** Everything the UI does has a CLI form with `--json`.
7. **No link starts anything.** A link opens the launcher on a release. A person presses Play.

## Not now

Multiplayer rooms, accounts, several users per server, publishing over the network, Windows, notarized distribution to strangers. Keep the design open for them.
