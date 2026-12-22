# The window

`rampe` built with the feature `ui`, or `Rampe.app`. It shows the same store as the commands, and what a command changes appears by itself.

```sh
nix develop -c cargo run -p rampe --features ui                      # your store
nix develop -c cargo run -p rampe --features ui -- --store /tmp/x    # another one, in its own window
nix develop -c scripts/demo-store /tmp/x target/debug/rampe          # fills an empty directory to look at
```

## Structure

`crates/rampe-ui` has no logic of its own about releases, trust or storage. That is in `rampe-core`.

| File | Task |
| --- | --- |
| `model.rs` | What there is to show, as plain data and words (`Snapshot`), and what a person can ask for (`Intent`). Knows neither GPUI nor files |
| `load.rs` | Makes the model from a store |
| `engine.rs` | Does what was asked for on its own threads, watches the store, follows the build servers, and sends a new `Snapshot` when something changed. Knows no GPUI either |
| `view/` | Draws a `Snapshot` and sends `Intent`s. Holds only what belongs to looking: selection, search, typed notes and when to save them |
| `app.rs` | One instance, menus, links, appearance, closing |

The window never waits for the engine. A release becomes something to start only through core's chain from `TrustedSource` to `Running`, and only the engine does that.

**Changes** are noticed by comparing cheap marks of the store once a second. A thread per build server waits for news there and goes slower while the server is away.

**State of the window** (lock, socket, `ui.log`) is in `~/.local/state/rampe`, on a Mac in `~/Library/Application Support/dev.rampe.Rampe`, never in the store. `ui.log` says which links arrived.

## Behaviour worth knowing

- **Links start nothing.** `rampe://release?…` selects a release, and waits for its build server if it isn't here yet. `rampe://source?…` shows address and fingerprint and asks. Enter only closes that question, because it can come up while somebody types. On a Mac the app registers for links. On Linux nothing is installed, `rampe 'rampe://…'` does the same.
- **A refused release** shows its id and the reason, and nothing it says about itself.
- **Variants belong to actions.** Only those for the action are shown, and its default is picked. If one is required and none is the default, Play waits for a pick. Buttons with the same variants share one choice, others have their own below. "Default" is offered only where an action also runs without a variant. Hidden actions are not shown.
- **The revision** of the app, if the release has one, comes first. After it, each with its word, come the version if it says more than the commit, and the packaging commit if there is one.
- **Download comes before Play**, and nothing starts by itself when a download ends. A stopped download goes on where it was.
- **A run that ends asks for a note.** Its release comes to the front with the cursor in the note, and nothing waits or counts down. But the window never takes the page or the keyboard away from somebody: not while a text field has the cursor, not while a question is open, and not within five seconds of a key, a click or scrolling anywhere in it. Then the bar at the top says that the run has ended, and a click there leads to its note. Pressing Play or Stop is no reason to wait, because that is about the run. Each run is asked about once, however often the store is read again.
- **The report goes at once, the note whenever it is saved**, also days later from the Runs page. The line below the note says whether the build server has it. A note that was typed and left alone for a minute is saved by itself, and so are all when the window closes, also what is typed while it waits for an app to end. What can't be sent then goes the next time, and while the window is open as soon as the server answers again. A note that the server is [too old for](architecture.md#reports) says so and goes after the update. One thing at a time goes to each build server.
- **Closing** with something running asks first, because its log would end there.
- **Removing and cleaning up** say what goes and what stays before they do it.

## Tests

All of them are in `scripts/check` and need no display.

- `src/model.rs` tests words and decisions.
- `tests/engine.rs` runs the engine on temporary stores and against a real build server on loopback.
- `tests/window.rs` clicks and types in the real window on GPUI's test platform. Elements are found by the ids they are drawn with (`.test_support()`).

## Pictures

```sh
nix develop -c scripts/shot dist/shots             # every state, light and dark, without a display
nix develop -c scripts/shot --window dist/shots    # the real program in a virtual X server
```

`scripts/demo-store` fills two stores with the real command, one of them is served on loopback, and `examples/shot.rs` draws the window. A new state gets a scene there. Look at both modes before a visual change goes into a PR.

## Mac app

`scripts/bundle-macos` builds `dist/Rampe.app` and `dist/Rampe-macos-arm64.tar.gz` on a Mac with Apple Silicon. Without a Mac, the workflow *macos* does it, builds and tests the workspace there, and uses the app like a person would (`scripts/prove-macos`, only for throwaway machines). It runs by hand from the Actions page, or for a push whose last commit message contains `[macos]`. Its artifacts are the archive, a report and pictures.

The app is signed ad hoc and not notarised. To get it onto a Mac, offer the archive on the build machine:

```sh
rampe server offer Rampe-macos-arm64.tar.gz
```

Then open the build server's page on the Mac and paste the line it shows into a terminal. macOS doesn't ask about an app installed like this, because only browsers mark what they download:

```sh
curl -fsSL https://build.example.com:8449/downloads/Rampe-macos-arm64.tar.gz | tar -xz -C /Applications
```

This first download is not covered by Rampe's signatures, only by the tailnet and the login. [server.md](server.md#hand-out-the-launcher) says how to compare its SHA-256.

After a download with a browser: `xattr -dr com.apple.quarantine /Applications/Rampe.app`. The command line is in the app too, at `/Applications/Rampe.app/Contents/MacOS/rampe`.
