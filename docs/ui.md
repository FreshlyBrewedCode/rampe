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
| `settings.rs` | The same for the Settings page: its words, and which numbers and names it accepts |
| `repository.rs` | The same for a repository on GitHub: how it stands, in words, and what is said about its token |
| `project.rs` | The same for projects and their branches |
| `load.rs` | Makes the model from a store |
| `engine.rs` | Does what was asked for on its own threads, watches the store, follows the build servers and repositories, and sends a new `Snapshot` when something changed. Knows no GPUI either. `engine/projects.rs` does it for projects |
| `view/` | Draws a `Snapshot` and sends `Intent`s. Holds only what belongs to looking: selection, search, typed notes and when to save them |
| `app.rs` | One instance, menus, links, appearance, closing |

The window never waits for the engine. A release becomes something to start only through core's chain from `TrustedSource` to `Running`, and only the engine does that.

**Changes** are noticed by comparing cheap marks of the store once a second. A thread per build server waits for news there and goes slower while the server is away. A thread per repository asks GitHub [as often as it should be asked](architecture.md#github-releases), every five minutes, and not at all once the window is closed. Projects have [two threads of their own](#projects).

**State of the window** (lock, socket, `ui.log`) is in `~/.local/state/rampe`, on a Mac in `~/Library/Application Support/dev.rampe.Rampe`, never in the store. `ui.log` says which version started and which links arrived.

## Behaviour worth knowing

- **Links start nothing.** `rampe://release?…` selects a release, and waits for its source if it isn't here yet. `rampe://source?…` shows the address of a build server or the name of a repository, and the fingerprint, and asks. Enter only closes that question, because it can come up while somebody types. On a Mac the app registers for links. On Linux nothing is installed, `rampe 'rampe://…'` does the same.
- **A repository on GitHub** has a line below the list of releases while something about it is worth knowing. If its token is missing or refused, a click there leads to Settings. That it rests because GitHub wants that is no error and is said without colour.
- **A refused release** shows its id and the reason, and nothing it says about itself.
- **Variants belong to actions.** Only those for the action are shown, and its default is picked. If one is required and none is the default, Play waits for a pick. Buttons with the same variants share one choice, others have their own below. "Default" is offered only where an action also runs without a variant. Hidden actions are not shown.
- **The revision** of the app, if the release has one, comes first. After it, each with its word, come the version if it says more than the commit, and the packaging commit if there is one.
- **Source** that a release carries is a line in Details with its size. The window gets it only for a build that somebody asked for. A release without a build for this computer is *Needs building* if its source can be built here. What that needs is quoted below, as the words of its publisher. Otherwise it is not for this computer, and says where the source can be built or that the release doesn't say how, and which command tells how to get the source.
- **Building** has to be [allowed](architecture.md#local-builds) for the source of a release first. Until then its page has *Allow building…*, and that asks. Then it has *Build*, and below it the two commands that this and Play after it are going to start, with each argument told from the next. A press gets the source if it isn't here, builds, and shows the log while that runs, with *Stop*. Whoever scrolls up in the log stays there. Nothing starts when it has ended: then there is *Play*, with "built on this computer" beside it, and *Build again* in the menu. After a build that failed, the end of its log is on the page, and *Show run* leads to the rest. The engine asks core for the permission each time, so what the page shows never decides that.
- **The `PATH` for building** comes from the [login shell](architecture.md#the-path-of-a-person), because an app from the Finder has none of a person's own programs. The log says which one it was.
- **A run that was a build, or started what one had made, says so** in the lists and on its page, and whether that was on this computer or on the one that sent it. Otherwise a build would read as somebody who tried the app.
- **Download comes before Play**, and nothing starts by itself when a download ends. A stopped download goes on where it was.
- **A run that ends asks for a note**, unless it was a build. Its release comes to the front with the cursor in the note, and nothing waits or counts down. But the window never takes the page or the keyboard away from somebody: not while a text field has the cursor, not while a question is open, and not within five seconds of a key, a click or scrolling anywhere in it. Then the bar at the top says that the run has ended, and a click there leads to its note. Pressing Play or Stop is no reason to wait, because that is about the run. Each run is asked about once, however often the store is read again.
- **The report goes at once, the note whenever it is saved**, also days later from the Runs page. The line below the note says whether the build server has it. A note that was typed and left alone for a minute is saved by itself, and so are all when the window closes, also what is typed while it waits for an app to end. What can't be sent then goes the next time, and while the window is open as soon as the server answers again. A note that the server is [too old for](architecture.md#reports) says so and goes after the update. One thing at a time goes to each build server.
- **What the window does by itself** is quiet: it says nothing, moves nothing and never touches the keyboard. It downloads what Settings says before anybody asks ([rules](architecture.md#states)). The list has "preparing, 40%", "unpacking" or "prepared" behind the age of such a release, and its page says so too, or why it isn't prepared: no room, too little free space, stopped by somebody, or an error. Download and Play stay where they are and come first. With the switch in Settings on, it also cleans up: at the start, when something new has arrived, and every hour. Storage says when that last was and what it freed. If it fails, Storage says so, and it is tried again ten minutes later.
- **Closing** with something running or being built asks first, because its log would end there. `rampe quit` closes the window from outside in the same way, with the same question, and waits until it is gone.
- **Which version runs** is the last line under the list of releases, and in `rampe --version`. The revision comes from `RAMPE_REVISION` at build time. A build without it says "unknown revision".
- **Removing and cleaning up** say what goes and what stays before they do it.

## Releases that are a branch

For a person who opens what agents made in an editor, changes something and sends it back ([ADR 0004](adr/0004-a-release-can-be-a-branch.md)). **Releases is the inbox, and all they need for a normal round.** In their steps:

1. Something new is in the list like every other release, with its branch behind its age. Its title is bold until it was opened.
2. The main button has the app's own words, for example *Open in Godot*. The line below says in a few words what will happen: it gets a folder of its own, which takes longer the first time, it is in its folder already, or so many new commits come in first. If something is changed in the folder, it says that instead: "2 changed files are set aside first. You can bring them back." While it works, that line has each step, and the button is *Stop*.
3. What they save in the editor shows up on the same page, between the button and the notes: the files, *What is this about?* and *Send*. When the editor ends, this page comes to the front with the cursor in the words, by the rules of [a run that ends](#behaviour-worth-knowing).
4. After that the name of the side branch is there, with a button to copy it. That is what whoever works on the branch needs.
5. The next release of the branch opens in the same folder, with what they have changed.

What was decided:

- **One set of parts.** What a folder has to say is drawn by the same code on the page of a release and on that of its branch. A release's page shows it if the folder isn't at a newer release already, or if this one was opened there last. An error is shown only on the release that was opened.
- **The mark on the right** of the list answers "what have I still to send?": it is being opened, it is open now, it has changes that weren't sent, a folder has it, or nothing is here yet. What goes on in a folder is marked once, at the release that was opened there. If it opens as a branch, a build of it that is here doesn't change the mark.
- **A merge that Rampe has made isn't something to send.** After opening the next release, the folder can have a commit that joins it with what was sent before. The person didn't make that, and everything in it is at the remote. So neither the list nor the page asks for it.
- **"Not opened yet" is a bold title**, for all releases in the same way. For each branch, and for an app without branches, it is what came after the last one that was opened here. Where none was ever opened, only the newest is bold, because a whole list in bold says nothing. After two weeks nothing is new any more. *Opened* means that it ran here, that its branch was opened as this release, or that a folder has it. The second is a [marker in the store](architecture.md#storage), so it doesn't depend on a folder that is gone.
- **What is in the way** is said on the same page, with the way out: close the editor first, *Open anyway* where no release has the compiled file. An error of git or the network is there in its words, and the button stays for another attempt.
- **What was changed in the folder never keeps a newer release out** ([ADR 0005](adr/0005-changes-can-be-set-aside.md)). It is [set aside](#changes-that-are-in-the-way) by the same press, and there is no question, because nothing is lost and the line below the button has said it.
- **Neither do commits that don't fit, or a branch that was rewritten.** The folder starts again then with what the release is. The line can say that beforehand only for a rewritten branch. Afterwards the page says what became of the person's work: what was sent is on its side branch, whose name can be copied, and what wasn't is set aside below. That stays there until the folder is opened, sent or brought forward again.
- **One case is left where nothing comes in**: the branch was rewritten, and nobody can tell which of the commits in the folder were sent. Then nothing is touched and the page says that the work is still in the folder and what to do.
- **What is in its folder opens, whatever became of the branch.** After a merge with squash or a rewritten branch, the repository doesn't have the commits of a release any more. If the folder has them, the main button opens it as it is and nobody asks the repository. For a rewritten branch the page also offers to start again.
- **An older release** says that there is a newer one of its branch, and the title of that leads there. If neither the branch nor the folder has its commits any more, there is *Open the branch as it is now* in place of the button. That is somebody's own choice on the page of the branch, because it isn't what the release says.
- **Without the project**, the page says that this is a branch of a repository that isn't added here. *Add project…* leads to [the same question](#projects) as always, with the address from the release in it. Nothing is asked or added before that. The page then shows how far it is, and has the main button as soon as it is there. A release without an address says whom to ask for it.
- **A build stays beside it** with its own buttons, and a download says that it is about the build. One that is called like the main button is left out. A release without a build has no Download, no size and no platform.
- **The branch stands where others have their commit.** The commit is in Details, with the folder.

## Projects

Cmd-2. The folders of [branches of an app](architecture.md#projects) on this computer, their settings, and the way to branches that have no release.

1. With no project the page is one field for an address. *Add…* checks it and shows core's question about what adding means, word for word. Enter only closes that. While it is cloned, the page says so and has *Stop*.
2. The list has the branches with a folder here. Quiet marks say which are open now, have changes that weren't sent, or have new commits. A branch with a release is called by the title of its newest one, with its name below, and its page leads there.
3. A branch has one main button, with the app's own words from its `rampe.toml`. The page has them before the first opening, because core reads them from the commit. The first time it makes the folder, says each step and can be stopped.
4. What is saved in the editor shows up below as a list of files. When the editor ends, the branch comes to the front with the cursor in *What is this about?*. *Send* or Cmd-Enter sends.
5. Then the page has the name of the side branch with a button to copy it. That is what whoever works on the branch needs.
6. New commits are listed with their subjects, and *Get new commits* brings them in.

What was decided:

- **Few words of git.** The page says *commit* and *branch*, because the agents do. It doesn't say push, pull, merge, worktree or conflict.
- **Only folders are listed.** Everything else waits behind a line "31 other branches", because what is new appears under Releases. With no folder yet, the page says that. A search goes through all, by title, by name and by the subject of the last commit.
- **A changed file is "changed"**, and nothing says by whom. Some editors rewrite much of a file when somebody only saves it.
- **Get waits until the editor is closed.** The editor still has the older files in memory and would write them back over the new ones. The page lists the new commits all the same, and says to close it first. It once allowed this and named the files to reload, but that is something nobody should have to remember. The button is there as soon as the editor has ended.
- **Get sets changes aside**, with the same line beside it as the main button of a release.
- **When the branch was rewritten**, the page says on which side branch the changes are, and what to do: have somebody take them over, or *Start again*, or *Remove folder…* if the branch is gone. *Start again* sets aside what wasn't sent, and its question says so. That is no error and is said without colour.
- **Typed words are kept as a draft** one second after the last key and when the window closes, beside what Rampe knows of that folder. They are there again on every way back to the branch, and go when they are in a commit or the folder is removed. Words that were typed while others were on their way stay. With *Send by itself* the field isn't there, and nothing that nobody sees goes along.
- **When no release has the compiled file**, that is no error of whoever wants to open the branch, so it looks like the page of new commits that don't fit. It says which file the branch needs and whom to ask for a release, small below what the file is made from, and has *Open anyway* with the release that it would come from. Files over the limit are named with their sizes, and *Send it too* sends them.
- **Nothing is sent, fetched into a folder or removed without a press**, except with *Send by itself*. That is a switch on the project's page, behind the button beside its name. With it there is no field for words, the page says when something went last, and a closed editor brings nothing to the front. What stands in the way of sending is on the branch's page.
- **Removing a folder or a project looks first.** Files that git ignores were never sent, and can be somebody's all the same. So the press asks core what would go and is nowhere else, and only then comes the question, with each file or directory and its size, the largest first. A repository inside whose commits are all at its own remote is listed apart, because that one is somewhere else too. **It doesn't ask anybody to send first**: changes that weren't sent come first in the list, and what is set aside after them. The changes are discarded then, so whoever opens the branch again within 14 days can bring them back. What was set aside goes with the folder. Only a commit that was never sent keeps the folder, because there is no way back for that. What is agreed to is exactly that list: if there is more by then, nothing goes, and the page names it. Enter only closes the question, because it opens a moment after the press. Whoever has gone to another page by then isn't asked.
- **Files that Rampe has put beside a folder**, because the branch and the person changed the same, are named on the branch's page as long as they are there. What a removal has left behind is a message that stays until somebody closes it.
- ***Start again…*, *Remove folder…*** and the log are in the menu, with *Show in Finder*. The first two ask. They are off with the reason beside them while the editor is open or a commit wasn't sent, and *Start again…* also with changes, unless the branch was rewritten, and if the branch is gone.
- **An editor that closes** follows the rules of [a run that ends](#behaviour-worth-knowing). If somebody is busy in the window, the bar at the top says "Softer light changed, not sent", and a click there leads to it.
- **Closing the window leaves the editor open** and asks nothing. It isn't a run: its log doesn't end with the window and nothing is lost, because the next window finds the changes. Changes made meanwhile don't go by themselves. Cloning and opening are broken off, and what is just being sent is waited for, as with a report. Words that were typed stay for the next window.
- **Files are looked at every second and a half** by one thread, which never uses the network. A second one asks the repositories and sends what goes by itself. So a repository that doesn't answer hides nothing that happens here. Each press has a thread of its own, and several branches can be busy at once.
- **How far a clone or a send is** stands beside it, in git's percent and size. What goes by itself doesn't show that.
- **When git's words include a command to run**, for example for a login, the page gives core's advice first, then the command with a button to copy it, and git's own line in small below.
- **A project whose settings can't be read** hides no other. The page says which one it is and why.

## Changes that are in the way

Built on [what core does](architecture.md#changes-that-are-set-aside). It looks the same on the page of a release and on that of its branch, because the folder is the same.

| What somebody wants | Where it is |
| --- | --- |
| To see what is new, whatever was changed here | The main button of the newer release, or *Get new commits*. The line beside it says how many files are set aside first |
| To get rid of what the editor or they have changed | *Discard all* beside the heading of the list, and *Discard* on each line for the pointer and the keyboard. Then one line says "2 files discarded", with *Undo* |
| To have it back | *Set aside* on the page: from when, which files, the words that were typed about them, and *Bring back* |
| To give it to whoever works on the branch without having it here | *Send as it is*, beside that. The name of its side branch is there afterwards, to copy |
| To have it out of the way without opening anything | *Set changes aside* in the ••• menu |

What was decided:

- **Sending stays the main thing.** *Send* is the only button with colour in that part. *Discard* is grey and small, and *Set changes aside* isn't on the page at all. Whoever looks for the normal way must not meet three.
- **Discarding asks nothing**, because it can be undone. *Undo* is there until the next thing happens with the folder, and only for the last press. After that, and in another window, *Show what was discarded* in the menu has everything for 14 days, with how long it is still kept.
- **If it doesn't fit**, the page names the files, says that nothing was touched and that it is still here, and *Send as it is* stays. Nobody has to solve anything here.
- **If a release doesn't open**, what somebody has changed mostly didn't leave the folder: core looks first whether the program and the compiled files are there. *Open anyway* then sets aside and opens, and the line below the main button says so. If something fails only later, such as a server that is away, the page says that the changes are set aside, next to what went wrong. An error alone would look like lost work.
- **All of it is off while the editor is open**, with the reason. The editor has the files in memory and would write them back. *Send* works all the time, as before.
- **Typed words go along** with what is set aside or discarded as a whole. They come back into the field with it, unless something else has been typed there by then. A single discarded file takes none, because they are about the rest too.
- **The list has no mark for it.** Its mark says what somebody has still to send, and something that is set aside is out of the way on purpose.
- **Large files** ask again when something is sent as it is, as with *Send*.
- The page says *set aside*, *bring back* and *discard*. It doesn't say stash, reset, merge or conflict.

## Settings

Cmd-5 or Cmd-comma, on Linux Ctrl. Each group says in a sentence what a setting does and what Off means.

- **Build servers.** Name, address, fingerprint of the key, and whether it answers. A link from `rampe server invite` can be pasted here. That asks the same question as a link from outside. *Rename* changes only what this computer calls it. *Remove…* says what goes and what stays, and wants pinned releases to be unpinned first. A switch says whether reports and notes go there, and another one whether its releases [may be built here](architecture.md#local-builds). Switching that on asks first, switching it off doesn't.
- **Other sources** are repositories on GitHub and what was published on this computer. For the latter, building is all that can be decided.
- **A repository** has its name, `OWNER/REPO`, the fingerprint of its key, and how it stands: when GitHub last answered, until when it rests, what is wrong with its token, or that a build server has its name. Its link goes into the same field as that of a build server. *Look now* asks at once, *Rename*, *Remove…*, building and what is downloaded before anybody asks are as for a build server. There is no switch for reports: a line says that they stay on this computer.
- **The token** of a repository is a line below that. It says whether there is one and since when, and never shows it. *Set…* opens a field that shows dots, with what kind of token to make and that every program that this person starts can read the file. A classic token gets a warning as soon as its beginning is there, and is taken all the same. It counts at once, also while the repository rests because of the one before. If it can't be saved, a message says so and it has to be pasted again, because the window doesn't keep it.
- **Apps.** What is downloaded before anybody asks: nothing, the newest, or all, with real sizes. The page says that this happens only while the window is open and nothing is running, and that `rampe sync --prepare` does it once without the window. New apps start with what the last row says, *Nothing* at first.
- **Cleanup**, once for this computer and once for each build server. A server that [doesn't allow changes](server.md) shows its numbers and says so, and so does one that is too old. Below is what a cleanup would remove now under the numbers that are saved. If the store stays over its limit, it says by how much and what keeps it there. If nothing can go because of a record that can't be read, it says that and what to do. Storage says the same and lists such a release first.
- **This launcher.** Version, where the store is, and the links it opens.

There is no button to save. Switches count at once. A number counts when nobody has typed for a second, with Enter, or when the field, the page or the window is left. One that isn't allowed says what is, and changes nothing. New data never replaces what somebody is typing, and a run that ends doesn't take the page away. What is asked of a build server can take a moment and can fail. Then the page says that it wasn't saved and why, keeps what was typed, and offers *Try again*. Whoever has left the page gets that as a message.

On a computer without a store the page is there too. It is the way to the first build server.

## Tests

All of them are in `scripts/check` and need no display.

- `src/model.rs` and `src/project.rs` test words and decisions.
- `tests/engine.rs` and `tests/building.rs` run the engine on temporary stores and against a real build server on loopback. `tests/repositories.rs` does it with the GitHub on loopback that core's tests have, which writes down every question: the token may only be in those to its API. `tests/projects.rs` does it with git repositories in a temporary directory, an agent who pushes, and a script in place of the editor.
- `tests/window.rs` clicks and types in the real window on GPUI's test platform. Elements are found by the ids they are drawn with (`.test_support()`).

## Pictures

```sh
nix develop -c scripts/shot dist/shots             # every state, light and dark, without a display
nix develop -c scripts/shot --window dist/shots    # the real program in a virtual X server
```

`scripts/demo-store` fills two stores with the real command, one of them is served on loopback, and `examples/shot.rs` draws the window. The scenes of the Projects page and of releases that are a branch are in `examples/scenes/`, with data made up for them. `SHOT_ONLY=branch,project` draws only the scenes with one of these words in their name. A new state gets a scene there. Look at both modes before a visual change goes into a PR.

## Mac app

`scripts/bundle-macos` builds `dist/Rampe.app` and `dist/Rampe-macos-arm64.tar.gz` on a Mac with Apple Silicon. Without a Mac, the workflow *macos* does it, builds and tests the workspace there, and uses the app like a person would (`scripts/prove-macos`, only for throwaway machines). That includes a project with a repository on that machine and a release that is a branch, from the press that opens it to the next release in the same folder, what is set aside for that and brought back, and a file that is discarded and undone, because its git, its `sh` and a disk that ignores case are different there. The machine has Homebrew's git first in its `PATH`, and most people have only Apple's, so this part puts Apple's first, also for the window. The tests of projects run with both, and with Apple's in a debug build: only that has the points at which a test interrupts Rampe. The log lists those tests once more. The workflow takes long, so it runs only by hand from the Actions page, or for a push whose last commit message contains `[macos]`. Its artifacts are the archive, a report and pictures. What failed is listed once more at the end of the report.

The script clicks at places in the window. A new setting moves those below it, so whoever adds one looks at the Settings part of the script too.

The app is signed ad hoc and not notarised. There are two ways onto a Mac: a line in Terminal **for the first time**, and a release **for every new version** after that.

### A new version

Rampe is an app like any other, with a [`rampe.toml`](../rampe.toml) of its own. On the build machine, when a run of the workflow is green:

```sh
gh workflow run macos.yml --ref main               # if main has no run yet
nix develop -c scripts/publish-self                # the newest successful one on main
```

The release appears in the launcher. **Download**, then **Install and restart**: the window closes and opens again as the new version. The log of that comes back as a report like any other, with the old and the new version in it.

`scripts/publish-self` takes only `Rampe.app` from GitHub. It refuses a run of another repository or workflow, one that failed, one of a commit that isn't on main (unless `--commit` names it), and an app that doesn't say it was built from that commit. The manifest and the install program come from the commit itself. `--artifact DIR --commit ID --store DIR` publishes what is in a directory already. Without `--store` it takes the store that `rampe` itself takes, and it always says which one before it publishes. The release says its revision, so it has record format 2. For a launcher from before that, `--no-revision` makes one that it can still read and install.

`packaging/macos/install-rampe` is the action:

- It checks the signature of the new app, copies it next to the old one, checks the copy and that it starts, and swaps the two by renaming. If anything fails, the old one is in its place. If the process is killed between the two renames, the next install puts the old one back first, and until then it is in `/Applications`, as `old.app` in a hidden folder `.Rampe-install-…`. If the old one can't be deleted after the swap, the log says where it is, and the install counts all the same.
- It always installs to `/Applications/Rampe.app`. A Rampe that runs from somewhere else stays there, and the log says so.
- Older versions can be installed the same way. The very first ones don't know `rampe quit`. Those have to be quit and opened again by hand, once, as the log says.
- When its run is over and recorded, a process that it left behind calls `rampe quit` and opens the new app on the same store. If an app is running, the window asks as always. If somebody is already writing a note about the install, what is there is saved and sent, and can be changed later on the Runs page. After *Cancel*, or a minute without an answer, everything stays as it is, and the new version runs from the next start on. A window that wasn't open isn't opened. A Rampe that is started while the old window still sends its last reports and notes, up to about 18 seconds, is handed to that window and closes with it. `~/Library/Logs/Rampe-install.log` has what this process did.

`scripts/test-install` and `scripts/test-publish-self` test both without a Mac, also everything they refuse.

### The first time

A computer without Rampe can't install a release. Offer the archive on the build machine:

```sh
rampe server offer Rampe-macos-arm64.tar.gz
```

Then open the build server's page on the Mac and paste the line it shows into a terminal. macOS doesn't ask about an app installed like this, because only browsers mark what they download:

```sh
curl -fsSL https://build.example.com:8449/downloads/Rampe-macos-arm64.tar.gz | tar -xz -C /Applications
```

This first download is not covered by Rampe's signatures, only by the tailnet and the login. [server.md](server.md#hand-out-the-launcher) says how to compare its SHA-256.

After a download with a browser: `xattr -dr com.apple.quarantine /Applications/Rampe.app`. The command line is in the app too, at `/Applications/Rampe.app/Contents/MacOS/rampe`.
