# Rampe

Read [the concept](docs/concept.md) before changing anything, then [the architecture](docs/architecture.md) and [the roadmap](docs/roadmap.md). Decisions go into [docs/adr/](docs/adr/) or those docs, never only into a chat or PR.

Machine setup lives in `LOCAL.md` in the main checkout (git-ignored): ports, services and what must not be touched. Never copy anything from it into the repository.

## Gate

NixOS dev machine, no global Rust. Everything runs in the dev shell.

```sh
nix develop -c scripts/check     # fmt, clippy with warnings denied, tests. Before every commit and in CI
```

## Layout

- `crates/rampe-core` · model, manifest, signatures, store, sources, runs, cleanup. No UI, no HTTP server
- `crates/rampe-server` · the build server
- `crates/rampe-ui` · the GPUI launcher
- `crates/rampe` · the `rampe` command that joins them. The UI is behind the `ui` feature

## Rules

- Rampe knows nothing about a particular app, engine or language. App-specific knowledge belongs in that app's `rampe.toml` and scripts.
- Code that decides trust (signatures, paths, archives, requests) gets tests for the refused cases, not only the accepted ones.
- Tests use temporary directories and loopback. They never touch a real store, key, tailnet or GitHub.
- No real names, emails, tokens or tailnet hostnames in the repository, issues or PRs.
- Pin exact versions of pre-1.0 dependencies. Read the installed version's docs instead of assuming an API.
- Visual changes: render them, look at the screenshots in light and dark, attach them to the PR.
- Hosted macOS minutes are limited. Run macOS jobs on demand, not on every push.
