# Roadmap

Each wave ends with something to try. The current one is specified, later ones are intentions.

## Before wave 1 · two questions

- **UI on a Mac.** Does a GPUI app build on a hosted macOS runner, open, take `rampe://` links and run from an ad-hoc signed bundle without the user installing Xcode or Rust?
- **Games from Linux.** Does a Godot project packaged on the Linux VM, including a Rust extension, run on an Apple Silicon Mac?

## Wave 1 · from an agent to Play

An agent publishes the game from the VM with one command. It appears in the launcher on the MacBook, signed and verified. Pick a variant, press Play, and the log and a note come back to the agent.

Core model, manifest, signatures, store with cleanup, build server, CLI, first UI with Releases, Runs and Storage.

**Done when** the user has done that on their own Mac.

## Wave 2 · other ways in

Source payloads and opt-in local builds, background preparation, GitHub releases and git branches as sources.

## Wave 3 · working copies

Open a release in its editor on a separate copy and send changes back as a branch. Rampe updates itself as an app in its own list. Retire the earlier game launcher once this covers its daily use.
