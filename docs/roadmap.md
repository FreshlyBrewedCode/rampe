# Roadmap

Each wave ends with something to try. The current one is specified, later ones are intentions.

## Before wave 1 · two questions, answered

- **UI on a Mac: yes.** A GPUI app builds on a hosted macOS runner, opens, takes `rampe://` links and runs from an ad-hoc signed bundle. The Mac needs neither Xcode nor Rust. A browser download of the bundle is blocked by macOS, so the build server hands it out and `curl … | tar -xz -C /Applications` installs it ([the server](server.md#hand-out-the-launcher)).
- **Games from Linux: yes.** Godot projects exported on the Linux VM, including a Rust extension linked with zig, start on a hosted Apple Silicon Mac. Arguments reach an exported game only after `--`, so an action's command ends with it and variants append.

Neither was checked on a person's own Mac before wave 1's playtest.

## Wave 1 · from an agent to Play

An agent publishes the game from the VM with one command. It appears in the launcher on the MacBook, signed and verified. Pick a variant, press Play, and the log and a note come back to the agent.

Core model, manifest, signatures, store with cleanup, build server, CLI, first UI with Releases, Runs and Storage.

**Done when** the user has done that on their own Mac.

## Wave 2 · other ways in

Source payloads and opt-in local builds, background preparation, GitHub releases and git branches as sources.

## Wave 3 · working copies

Open a release in its editor on a separate copy and send changes back as a branch. Rampe updates itself as an app in its own list. Retire the earlier game launcher once this covers its daily use.
