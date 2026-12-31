# The `rampe` command

For agents and scripts. `rampe COMMAND --help` has the rest.

```sh
nix develop -c cargo build --release -p rampe     # target/release/rampe
```

Built with `--features ui`, `rampe` without a command opens [the window](ui.md), and `rampe 'rampe://…'` opens a link in it. `rampe --version` says which revision it was built from, if whoever built it set `RAMPE_REVISION`.

## Publish something

Once per machine:

```sh
rampe key create
```

Write a `rampe.toml` ([format](architecture.md#manifest)). The smallest useful one, for an app that a script puts into `dist/`:

```toml
[app]
id = "clock"
name = "Tiny Clock"

[build.linux-x86_64]
command = ["tools/package"]
output = "dist"

[[action]]
id = "play"
label = "Show the time"
[action.run.linux-x86_64]
command = ["clock.sh"]           # dist/clock.sh, must be executable
```

Then:

```sh
rampe publish --dry-run                                    # checks the manifest, builds nothing
rampe publish --title "Bigger hands" --notes "Is it readable from the sofa?"
rampe run clock --note "smoke test"                        # the newest release
rampe runs show 20261222-1015                              # the start of an id is enough
```

- Commit first, and git-ignore the output directory. Otherwise the release is marked as made from uncommitted changes.
- What build commands print goes to standard error, and so does the app's output during `rampe run`. Standard output has only the result.
- Say in `--notes` what to look at. Publish several looks of the same thing as variants of one release.
- If the app can't start without a variant, give the action a `default_variant`, or `requires_variant = true` if people should choose.
- An action for agents, such as a smoke test, gets `hidden = true` and is started with `--action`.
- If the manifest is in another repository than the app, say what the app was: `--revision "$(git -C ../game describe --always)"`.
- To let other computers see how it was made, add an empty `[source]` to the manifest. Then each release carries the [files that git tracks](architecture.md#source-payloads), as they are now. A file that is neither tracked nor ignored stops publishing, so `git add` it or ignore it in `.gitignore`: a rule in your own git settings hides it from everybody without a word. `--no-source` publishes without.
- `exclude = ["art/raw"]` in `[source]` keeps files or directories out of it, and `build`, `needs` and `[source.run]` [say how to build it](architecture.md#source-payloads). A program in the project has a `/` in its name, or is started through another one, such as `["sh", "build.sh"]`. The release then has record format 3, also if the manifest is below the top of its repository. **Update Rampe everywhere before the first such release, the build server first.** A launcher from before format 3 says that Rampe has to be updated, and gets the release with the first sync after that. On the build machine, an older Rampe shows it as refused, and while its record is there, cleanup removes nothing in the whole store.
- If the manifest has a [`[checkout]`](architecture.md#checkout), the release is also a branch that people can open. Commit and push first. [More below](#for-agents-show-somebody-a-branch).
- To try something once, pass arguments instead of publishing again: `rampe run clock -- --seed=7`. They are in the run and in its report.

## Use another machine's releases

On the build machine, with the [server](server.md) running:

```sh
rampe server invite                                        # prints a link with the public key
```

On the other computer:

```sh
rampe source add 'rampe://source?url=…&key=…&name=build'   # shows the fingerprint and asks
rampe sync                                                 # what is there, verified
rampe run clock --fetch                                    # downloads the newest if needed, then runs it
rampe watch --json                                         # one line per release as it appears
```

When the run ends, its log, files and note go back to the build machine. There, an agent waits for them:

```sh
rampe runs wait --release 20261222-1015 --timeout 3600 --json
```

It returns the first report for that release, also one that is there already. `--after RUN` gives the next one.

The report comes as soon as the run ends, so its `note` is often still `null`. The person writes it a minute or a day later. Wait for it in a second step:

```sh
run=$(rampe runs wait --release 20261222-1015 --timeout 3600 --json | jq -r .run)
rampe runs wait --note "$run" --timeout 86400 --json       # returns at once if the note is there
```

A note can be changed. `--since` with `received.note.at` from the last answer waits for the next change, also for its removal:

```sh
rampe runs wait --note "$run" --since 2026-12-22T10:40:12.345Z --timeout 86400 --json
```

Agents: use `--json`, open the files by the paths in it, and don't change into their directory. [They come from another computer](architecture.md#reports). In the text output, lines that start with `|` go on with a note, an error or a log, and are not from Rampe.

The network is used by `project` except `list`, `auto`, `close`, `remove` and with `--offline`, by `sync`, `watch`, `fetch`, `build`, `run --fetch`, `run --build`, `run` for a release from a build server, `runs send`, `runs note` for a run of one, and with `--source` or `--on-server`.

## Build a release here

A release can have no build for this computer and [carry its source](architecture.md#source-payloads) instead. Then it can be built here, if a person allows that for where it comes from:

```sh
rampe source set build --build on                          # says what that means and asks
rampe build 20261222-1015                                  # gets the source, shows the commands, builds
rampe run clock                                            # starts what was built
rampe run clock --build                                    # or all of it at once
```

- **Agents: this permission is the person's to give.** It lets releases of that source run programs here with all their rights. Don't answer the question with `--yes` unless they said so.
- Rampe installs nothing. `releases show` has what the publisher says is needed.
- If the build fails, its log is in `rampe runs show`, and goes to the build server like the report of a run. There, `made_here` is `build`.
- What was built goes when the files of its release go.

## Give releases away through GitHub

A repository can stand in for the build server. It only keeps the files: a launcher trusts [the key and not GitHub](architecture.md#github-releases). Reports don't come back this way.

On the build machine, with `gh` logged in:

```sh
rampe releases export 20261222-1015 export                 # record, signature and files, into a new directory
scripts/publish-github export --repo someone/games         # a script in Rampe's own repository
rampe key invite --repository someone/games                # prints a link with the public key
```

On the other computer:

```sh
rampe source add 'rampe://source?repository=…&key=…&name=games'
rampe sync games
```

Or paste the link into Settings in [the window](ui.md#settings), which also takes the token.

- **Everybody who can read the repository can read all of it.** `export` warns if the source of the app is among the files.
- GitHub answers 60 questions an hour for all computers behind one address, and each new release takes two. `sync` says if it has to wait and until when, and goes on with the rest later. It ends with 0 then. With a token it answers 5,000.

**A private repository** needs a token on each computer that reads it:

```sh
rampe source token games                                   # asks for it and doesn't show it
rampe source token games < file                            # or reads it from standard input
rampe sync games                                           # shows whether it works
```

- Make a [fine-grained personal access token](https://github.com/settings/personal-access-tokens/new) for this one repository with the permission *Contents: read-only* and no other. It can then read this repository and what is public, and change nothing.
- **It is a file in the store that every program of yours can read**, also an app that Rampe starts. So don't use a classic token or that of `gh`: whoever has one that reads a private repository can also write to all of yours. Rampe warns about those and takes them, because in somebody else's repository a classic one can be the only kind that works.
- A token ends some day, after 30 days if you don't choose. Then `sync` says so, and you set another one. To take one back, delete it on GitHub too: `--remove` only forgets it here.
- Agents: a token is the person's to give. Never put one into a command, a link or a variable.

## Open a branch and send changes back

For people who work on an app in an editor. A [project](architecture.md#projects) is a git repository whose [`rampe.toml` has a `[checkout]`](architecture.md#checkout):

```sh
rampe project add https://github.com/someone/game          # says what that means and asks
rampe project branches game                                # the newest first
rampe project open game look/warm                          # makes a folder, opens the editor, waits
rampe project send game look/warm -m "Warmer, and a lamp"  # to the side branch rampe/look/warm/1
rampe project get game look/warm                           # the agent's new commits
rampe project open --release 20261229                      # a release that names a branch: finds the project by itself
```

- **Agents: adding a project is the person's decision.** Whoever can push to that repository can then run programs on this computer. Don't answer the question with `--yes` unless they said so.
- `--release` opens the branch with everything [up to the commit of the release](architecture.md#opening-a-release), and not what was pushed after that. A folder that is behind is brought there first, by the rules of `get`.
- **Changes that nobody needs don't have to be sent.** `project discard game look/warm` throws them away, and `project set-aside` keeps them out of the way. `project bring-back` gets either back. `--set-aside` on `get` and on `open --release` does it in one go, so that a new round always opens. [How that works](architecture.md#changes-that-are-set-aside).
- **Agents: what somebody has changed is theirs.** Don't discard it or set it aside unless they said so.
- Rampe uses the git of this computer with the person's own login, and never asks for a password. If `git clone` works there without a question, so does this.
- Files that git ignores aren't sent, so they are only on this computer. `project close` lists them and asks. **Agents: that yes is the person's too.**

**On the other side, an agent needs only git.** What a person sent for the branch `look/warm`:

```sh
git fetch && git branch -r --list 'origin/rampe/look/warm/*' --sort=-committerdate   # find it
git log -p origin/look/warm..origin/rampe/look/warm/1                                # read it
git switch look/warm && git merge origin/rampe/look/warm/1 && git push               # take it over
```

Then `get`, or the next release, brings the person what the agent did after that. Keep their commits as they are. If they are squashed or rebased, git sees the same change twice, `get` can conflict, and the person has to start again with `again`. Don't push to `rampe/…`. The side branch can be deleted once it is merged.

### For agents: show somebody a branch

For an app whose `rampe.toml` has a `[checkout]`. **Before the first release that names a branch, everybody who should open it needs a Rampe that knows record format 4**, because an older one refuses the release, also if it has a build. Launchers can be updated first: nothing else changes for them. Until all have it, publish with `--no-branch`. You work in your own clone on the branch `look/warm`, and somebody should open it, try it and change it.

```sh
git add -A && git commit -m "Warmer light"
git push origin look/warm                                  # first: a release is refused without it
rampe publish --title "Warmer light" --notes "Is the lamp too bright? Move it if you like."
```

The title and the notes are what the person sees, so say there what to look at. `publish` refuses what nobody could open and names the command that fixes it. It builds only if something that has to be compiled has changed, so most rounds take seconds. It prints how the person opens the release, with the name of the button that they press in the window. Tell them that something is there. They need the project once: `rampe project add URL`, and that is their decision.

What they change comes back on `rampe/look/warm/<n>`, at any time:

```sh
git fetch && git branch -r --list 'origin/rampe/look/warm/*' --sort=-committerdate   # is there anything new?
git log -p origin/look/warm..origin/rampe/look/warm/1                                # read it
git merge origin/rampe/look/warm/1                                                   # take it over as it is
```

- **Go on in the same branch**, also while they try it. Commit, push and publish the next round there. They get it into the same folder with one press. A new branch for each round costs them a new folder, a first opening of the editor and what git ignores in the old one.
- Look for their changes before each round, and merge them before you go on. Don't squash or rebase them, and don't rewrite the branch: then they have to start again.
- What you push after the release doesn't reach them with it. They get the state that you published.
- Don't push to `rampe/…`, and don't answer a question of `rampe project` for them.
- Rampe builds again if something in `made_from` has changed, or what the manifest says about the build. **The scripts that make a compiled file belong in `made_from`.** If you have changed something that isn't there, publish with `--build`: whoever opens that release gets its file.
- Leave the files alone while it builds. A release whose build could have something else in it than the commit is refused.
- `--build` also makes builds for somebody who should run it without having the project. `--no-branch` publishes only builds, for the rare case that the branch can't be pushed.

## Commands

| Command | Does |
| --- | --- |
| `key create`, `key show` | The key that signs releases on this machine |
| `key invite --repository OWNER/REPO [--name NAME]` | Prints the link that adds what this machine signed in a GitHub repository. Asks nobody whether that exists |
| `publish [--manifest PATH] [--title T] [--notes N] [--version V] [--revision REV] [--target T]… [--no-source] [--no-branch] [--build] [--dry-run]` | Builds and adds a release, with its source if the manifest has `[source]`. `REV` is the [app's own revision](architecture.md#manifest), one line. With a `[checkout]` in the manifest the release [names its branch](architecture.md#a-release-that-is-a-branch), so everything has to be committed and pushed, and nothing is built if an earlier release has every compiled file, made from the same and in the same way. `--build` builds all the same, `--target` too. `--no-branch` leaves the branch out |
| `server invite [--url URL] [--name NAME]` | Prints the link that adds this machine as a source. The address is `public_url` in `server.toml`, or `--url` if there is none |
| `server offer FILE [--name NAME]` | Hands out a [file besides the releases](server.md#hand-out-the-launcher), unsigned. Replaces one of the same name |
| `server offers`, `server withdraw NAME` | What is handed out, and ending that |
| `serve [--listen ADDR] [--allow-login LOGIN]… [--public-url URL]` | [The build server](server.md) |
| `source add LINK [--name NAME] [--no-reports] [--yes]`, `source add --url URL --key KEY` | Trusts a build server. Asks unless `--yes` is given |
| `source add LINK`, `source add --repository OWNER/REPO --key KEY` | The same for the [signed releases in a GitHub repository](architecture.md#github-releases). A private one also needs `source token` |
| `source list`, `source show NAME`, `source remove NAME` | `show local` works too. Removing takes its key, its token and releases, and keeps the runs. `list` warns about a repository that counts for nothing, because its file can't be read or a build server has its name |
| `source rename NAME NEW_NAME` | Gives it another name on this computer. [Releases and runs go with it](architecture.md#sources). Not while one of its releases runs or is being fetched |
| `source set NAME [--reports on\|off] [--prepare APP=WHAT]… [--prepare-new-apps WHAT]` | Whether reports and notes go there, and which releases the window downloads by itself: `nothing`, `newest` or `all`, for an app and for those that appear later. A repository has only the last two, because its reports stay here |
| `source set NAME --build on\|off [--yes]` | Whether releases of it may be [built on this computer](architecture.md#local-builds), and started after that. Off until somebody says otherwise. `on` says what it means and asks unless `--yes` is given. Without a terminal to ask on it ends with 2 and changes nothing. Also for GitHub and for `local` |
| `source token NAME [--remove]` | Asks for the [token](architecture.md#github-releases) that reads a private repository, without showing it, or reads it from standard input. Replaces the one before, says what it should be able to do, and warns if it looks like more. It is never an argument, and one that is given as NAME is refused without repeating it. Asks nobody whether it works. `--remove` forgets it here, also one that is left of a source that is gone |
| `sync [SOURCE] [--prepare]` | Asks sources what they have and keeps the verified records. With `--prepare` it then downloads and unpacks what `source set --prepare` says, once, as the window [does by itself](architecture.md#states) while it is open. If a server can't be reached or the disk can't be written, it doesn't try what that would stop too. Starts nothing |
| `watch [SOURCE]` | Prints releases as they appear, until interrupted. Survives a server that is away, and ends when no source that it watches has its name any more |
| `fetch RELEASE [--source]` | Downloads the build for this platform, or with `--source` only the source that the release carries. Goes on where an earlier attempt stopped. Warns when that leaves little free space on the disk |
| `build RELEASE [--again] [--no-report]` | Builds a release from its source, if it has no build for this platform, says how to build it here, and `source set --build on` has allowed that. Gets the source first and prints the commands before it starts one. Starts nothing after that. Does nothing if it was built already, unless with `--again`. The build is recorded as a run. If it fails, its log goes to the build server like the report of a run, unless `--no-report` is given. Ctrl-C stops it, and then it doesn't count, however it ended |
| `releases list [APP]` | Of all sources, newest first, and what is refused |
| `releases show RELEASE` | One release with its revision, notes, actions, also hidden ones, variants, and whether it carries source |
| `releases unpack RELEASE DIR` | Checks the source of a release and puts it into `DIR`, a new directory outside of the store. Needs `fetch --source` first if the release is from a build server or GitHub. Runs nothing. Ctrl-C leaves nothing behind |
| `releases verify [RELEASE]` | Checks signatures and reads all files |
| `releases export RELEASE DIR` | Writes the signed record and all files into the new directory `DIR`, checked on the way, and says the tag for GitHub. All of them must be on this computer |
| `releases pin\|unpin RELEASE` | Keeps the files through cleanup, or no longer |
| `releases remove RELEASE` | Removes files and record, keeps the runs |
| `releases pin\|unpin\|remove RELEASE --on-server` | The same on the build server that the release is from, and only there. The next `sync` shows here what is gone |
| `run APP [RELEASE] [--source S] [--action A] [--variant V] [--note N] [--fetch] [--build] [--no-report] [-- ARGS…]` | Starts it and waits for its end. Without `--variant` it uses the action's default, and if there is none and one is required, it lists them and ends with 2. `ARGS` go to the app after its own. Downloads only with `--fetch`. With `--build` it first does what `rampe build` does, if the release needs that and it was allowed. What was built here starts without it. Sends the report back unless `--no-report` is given |
| `runs list [APP]`, `runs show RUN` | What happened, here and in reports from other computers. `list` warns about each run that it can't read and leaves it out |
| `runs note RUN TEXT` | Changes your note about a run that has ended here, an empty one removes it. Also sends it to the build server that gets the report, at any time later. If that is away, the note goes with the next `run`, `sync` or `runs send`, and if the Rampe there is too old for it, with the first `sync` or `runs send` after the update |
| `runs send [RUN]` | Sends the reports and notes that are waiting, also those that a server was too old for, or those of this run in any case. Not a build here that went well: there, it would pass for somebody who tried the app |
| `runs wait [--app A] [--release R] [--after RUN] [--timeout SECONDS]` | Waits for a report from another computer. With `--release` or `--after`, one that is here already counts too |
| `runs wait --note RUN [--since TIME] [--timeout SECONDS]` | Waits for the note about a report that is here. One that is here already counts, with `--since` only one that changed after that time |
| `project add URL [--name NAME] [--dir DIR] [--yes]` | Clones a git repository, to open its [branches](architecture.md#projects) here. Says what that means and asks unless `--yes` is given. The folders go to `DIR`, or to `~/Rampe/NAME` |
| `project list` | The projects and what is open of them. One whose file can't be read is named on standard error and stops no other |
| `project branches NAME [--offline]` | The branches, the newest first, without side branches. `--offline` asks nobody and shows what is known |
| `project status --release RELEASE` | How a release that names a branch stands to the projects here, and what opening it would do. Asks nobody |
| `project status [NAME [BRANCH]] [--offline]` | What was changed and not sent, what is new on the branch, and what git ignores in the folder, which is only on this computer |
| `project open --release RELEASE [--anyway] [--set-aside]` | Opens the branch that a release names, [up to its commit](architecture.md#opening-a-release). Finds the project by itself, and never adds one. Brings a folder that is behind to that commit, by the rules of `project get`, also with `--set-aside`. If the commit already says that it can't be opened, nothing is set aside. If it fails later, the error says what is set aside and how to get it back |
| `project open NAME BRANCH [--anyway]` | Makes the folder if there is none, with the compiled files of a release that fits, starts the program of `[checkout]` and waits for its end. A folder that is there is opened as it is, without new commits. `--anyway` also opens it if no release fits. Ctrl-C ends the waiting and not the program |
| `project send NAME BRANCH [-m TEXT] [--large]` | Commits everything that was changed and pushes it to the side branch. `TEXT` says what it is about, otherwise it names the files. If there is nothing new to commit, it says that `TEXT` was not used. `--large` also sends files over 50 MB. Refused for changes in submodules, and if a commit by hand would undo what is new on the branch or has a repository in it |
| `project get NAME BRANCH [--set-aside]` | Brings in new commits of the branch. The program has to be closed, and changes have to be sent first. With `--set-aside` they are [set aside](architecture.md#changes-that-are-set-aside) in the same step, and commits that can't be merged stay behind on their side branch: the folder starts again on the next one. If nothing can be got, nothing is set aside. What somebody saves meanwhile is merged, or goes to `<folder> (kept)` and is named. If both sides changed the same, it names the files, changes nothing and ends with 8 |
| `project set-aside NAME BRANCH [FILE…] [-m TEXT]` | Takes changes out of the folder and [keeps them here](architecture.md#changes-that-are-set-aside), all or those in these files and directories. `FILE` is a name in the folder, as `status` shows it. `TEXT` is the message if they are sent later. The program has to be closed |
| `project discard NAME BRANCH [FILE… \| --aside ID]` | The same for what nobody needs: it can come back for 14 days, and is forgotten after that. `--aside` discards something that is set aside already |
| `project aside NAME [BRANCH]` | Lists what was set aside or discarded, the newest first |
| `project bring-back NAME BRANCH [ID]` | Puts it into the folder again, as changes that weren't sent, together with what is there now. Without `ID` the newest that was set aside, or else the newest that was discarded. If it doesn't fit, it names the files, changes nothing and ends with 8 |
| `project send-aside NAME BRANCH [ID] [-m TEXT] [--large]` | Pushes it as it is to a side branch of its own. The folder stays as it is, and it isn't set aside any more. Without `ID` the newest that was set aside. Something that was discarded needs its `ID` |
| `project again NAME BRANCH` | Starts where the branch is now, on the next side branch. The one before stays at the remote |
| `project auto NAME on\|off` | Whether the window sends changes by itself when files have been quiet for 15 seconds. Off until somebody says otherwise |
| `project close NAME BRANCH [--yes]` | Removes the folder. Refused while something in it was never sent, or there is a submodule in it, or a repository with something that its own remote doesn't have. If there is something that git ignores or that was set aside, it is nowhere else: `close` lists it and asks. It also asks about a repository whose commits are all at its own remote. Without a terminal it ends with 8, unless `--yes` is given |
| `project remove NAME [--yes]` | Removes the project with its clone and all folders, by the same rule. Nothing changes at the remote |
| `quit [--timeout SECONDS]` | Only with the window: asks the one that is open on this store to close, as its menu does, and waits up to 60 seconds for that. The window asks first if an app is running. 3 if none is open, 8 if it is still open |
| `storage show`, `storage clean [--dry-run]` | Space, and the [cleanup policy](architecture.md#storage) |
| `storage policy [--keep-newest N] [--keep-days N] [--max-total-mb N] [--automatic on\|off]` | Shows the policy, or changes what is given and keeps the rest. Removes nothing, and says what a cleanup would remove now. With `--automatic on`, `rampe serve` [cleans up by itself](architecture.md#storage). Comments in `policy.toml` are lost |
| `storage policy --source NAME […]` | The same on a build server. Changing needs `remote_policy = true` in its [`server.toml`](server.md#keep-it-from-filling-up), and there are limits |
| `storage show\|clean --source NAME` | On a build server. `clean` shows what would go and asks, unless `--dry-run` or `--yes` is given |

`RELEASE` and `RUN` are ids or the unique start of one, and a whole id always means that one. `APP/RELEASE` and `SOURCE/APP/RELEASE` work too. If several sources have an app, `run` without a release needs `--source`. What was published on this machine is the source `local`.

`--store DIR` or `RAMPE_STORE` chooses another store with its own key. **Use a temporary one for tests.** The default is `~/.local/share/rampe`, on a Mac `~/Library/Application Support/Rampe`.

## Exit codes

| Code | `error.kind` | Meaning |
| --- | --- | --- |
| 0 | | Done. For `run`: the app exited with 0 |
| 1 | `io` | The operating system refused something |
| 2 | `invalid` | The command line or the manifest is wrong |
| 3 | `not-found` | No such app, release, run, action, variant, key, download, project or branch |
| 4 | `refused` | A signature, hash, archive or stored report failed its check, or a build server doesn't allow this. Or a manifest wants a file from a release where it may not go |
| 5 | `unavailable` | No build for this platform, building it here isn't allowed or wasn't done, no source in the release, its files expired or aren't downloaded, or it couldn't be started. Or a build server is too old for this. For `project open`: nothing says how to open it here, or no release has files that fit |
| 6 | `build-failed` | A build command failed or was stopped. Nothing was published, or for `build` and `run --build` nothing was started |
| 7 | | The app, or the program of `project open`, ran and ended badly. The result is printed as usual |
| 8 | `busy` | The release is pinned, in use or being built, or the window is still open. For `project`: something wasn't sent or is in the way, the program is still open, or `get` or `bring-back` can't merge. The last one prints its result as usual, with `done` |
| 9 | `unreachable` | A build server, GitHub or the remote of a project didn't answer, broke off or doesn't accept the login or the token. Or a repository isn't found, or its token can't be used |
| 10 | `timeout` | `runs wait` saw no report or note in time |

## JSON

With `--json`, standard output is one JSON document (only `watch` prints one per line), also after an error: `{"error": {"kind", "message"}}`. If changes of the person's are set aside although a `project` command failed, `set_aside` next to `error` is that *aside*. Only mistakes in the command line itself are plain text. Fields may be added, but are not renamed or removed. Times are RFC 3339 in UTC, sizes are bytes.

| Command | Document |
| --- | --- |
| `key create`, `key show` | `{key, id}`. `id` is the fingerprint |
| `publish`, `releases show`, `fetch` | A *release*. For `publish`, if it names a branch, also `checkout_files` as below |
| `build` | A *release* and `done`, which is `built`, or `unchanged` if it was built before, and `run`: the id of the run with the log, or `null` if nothing had to run |
| `server invite`, `key invite` | `{link, key, id}` |
| `server offer` | A *download*: `{name, path, size, offered, sha256}`. `path` comes after the address of the server |
| `server offers` | `{downloads: [download]}` |
| `server withdraw` | `{name, done}` |
| `serve` | `{listening}`, then nothing more |
| `source list` | `{sources: [source]}`, a *source* is `{name, kind, url, repository, keys: [{key, id}], reports, prepare, prepare_new_apps, build}`. `kind` is `build-server`, or `github` with `repository` instead of `url` and also `api` and `token`. `token` is `null` or `{set, problem}`: when it was set, and `null` or why it isn't sent. Nothing shows the token itself. `build` says whether its releases may be built here. `source show` and `source set` have `local` too, with the `kind` `local` and neither address. `prepare` has an entry per app, such as `{"hello": "newest"}`. Also `unusable: [{name, repository, problem}]`: repositories that count for nothing now |
| `source show` | A *source* |
| `source token` | `{source: source, done}`, `done` is `set`, `removed` or `unchanged` |
| `source add\|remove\|rename\|set` | `{source: source, done}`, for `rename` with the old name as `before` |
| `sync` | `{sources: [{source, new: [release], refused: [{source, app, release, reason}], error: {kind, message} or null, unfinished}]}`. The exit code is that of the first error. `unfinished` is `null`, or if something is left for a later sync `{why, message}`, with `why` one of `asked-too-often` (also `until`), `too-many`, `out-of-time`, `unsteady` and `missing` (GitHub lists a release and doesn't find its files). That is no error. With `--prepare` also `prepared: [release]` and `not_prepared: [{source, app, release, error: {kind, message}}]`. A release that the size limit or the disk leaves no room for is among the latter and is no error for the exit code. So is one that wasn't tried after another failed: its message starts with `not tried after that:` |
| `watch` | A *release* per line, or `{refused: {source, app, release, reason}}`. Connection trouble goes to standard error |
| `publish --dry-run` | `{dry_run, app, version, title, notes, commit, revision, builds: [{target, command, output}], source_payload, source_build, checkout, checkout_files}`. `builds` is empty if nothing has to be built. `checkout` is that of a release, or `null`. `checkout_files` are the compiled files that somebody needs who opens the branch: `[{target, file, release, changed, why}]`. `release` is the earlier one that has it, or `null`. Then `why` says why there is none, and `changed` has the `made_from` paths that differ from the newest release, if that is the reason. A change in the manifest is only in `why`. What says nothing is missing: `why` if there is a release, `changed` if it is empty, and `repository` in `checkout` if the publisher's git has no address that others may have. `source_payload` is `null` or `{files, bytes, unpublished}`. `unpublished` has the fields of `[source]` that the release won't have, because none of its actions can be built. `source_build` is that of a release |
| `releases list` | `{releases: [release], refused: [{source, app, release, reason}]}` |
| `releases verify` | `{releases: [{source, app, release, ok, reason, files: [{kind, target, sha256, state}]}]}`. `kind` is `build` or `source`, which has no `target`. `state` is `ok`, `expired` or `damaged` |
| `releases unpack` | `{source, app, release, done, dir}` |
| `releases pin\|unpin\|remove` | `{source, app, release, done, on_server}` |
| `releases export` | `{source, app, release, tag, dir, files: [{name, size}], has_source}` |
| `run`, `runs show`, `runs note`, `runs wait` | A *run* |
| `runs list` | `{runs: [run], unreadable: [{run, reason}]}` |
| `runs send` | `{runs: [run]}`, those that it tried |
| `project add` | A *project*, and `done`: `added` |
| `project list` | `{projects: [project]}`, a *project* is `{name, url, dir, auto}`. Here also `open`, the names of the branches. And `unreadable: [{project, reason}]`, the ones that are left out |
| `project branches` | `{project, branches: [{branch, commit, subject, author, committed, open, release}], error}`. `release` is `null` or `{source, app, release, title}`, the newest that names this branch and is on it, or that was made from this commit. `error` says why the remote could not be asked, and then the rest is what was known |
| `project status` | `{projects: [project]}`, each with `worktrees: [worktree]` and `error`. A worktree also has `ignored: [{branch, path, size, repository}]` here, what git ignores in it. `repository` is always `false` in this list. Without `NAME` also `unreadable`, as above |
| `project status --release` | `{release: {source, app, release}, branch, commit, project, worktree, brings, in_folder, repository, label, why_not}`. `commit` says where the commit of the release is: `on-branch`, `not-on-branch` (the branch is there without it), `on-no-branch` (only on side branches), `not-here` (opening asks the remote) or `no-project`. `worktree` is `null` without a folder. `brings` is how many commits opening would bring into it. `in_folder` says that the folder has the commit, so that `project open NAME BRANCH` opens it, also if the release can't be opened any more. `repository` is the address in the release, or `null`. `label` is what the app calls opening, `why_not` why it can't be opened on this computer |
| `project open` | A *worktree*, `outcome` like that of a run, and `remarks`: what a person should know about the files from releases. With `--release` also `done`: `made` for a new folder, otherwise as for `project get`, and `set_aside`. If that is `conflict` or `rewritten`, nothing was started, there is no `outcome`, and the exit code is 8 |
| `project send` | `{project, branch, side, commit, files, pushed, done}`. `files` is how many this put into a commit, `done` is `sent` or `unchanged`. `message_unused` is true if there was nothing to commit with `TEXT`. `remarks` are for the person: new files of the branch have come, because getting them was interrupted before. `kept` as for a worktree |
| `project get` | A *worktree*, `set_aside`, which is an *aside* or `null`, and `done`: `unchanged`, `moved`, `merged`, `conflict` with `files`, or `rewritten`. With `--set-aside` also `again`, with the side branch `before`, in place of the last two |
| `project set-aside`, `project discard` | A *worktree*, `set_aside` as above, and `done`: `set-aside`, `discarded`, or `unchanged` if there was nothing |
| `project aside` | `{project, aside: [aside]}` |
| `project bring-back` | A *worktree*, `brought`, the *aside*, and `done`: `back`, or `conflict` with `files`, the ones that don't fit |
| `project send-aside` | `{project, branch, aside, side, commit, done}`, `done` is `sent` |
| `project again` | A *worktree*, `done`, which is `started` or `unchanged`, and the side branch `before` |
| `project auto` | A *project* |
| `project close` | `{project, branch, dir, ignored, saved_since, kept, aside, was_there, done}`. `ignored` is what went with it that git ignores, and `aside` what was set aside: `[aside]`. `saved_since` is what somebody has saved in the same place meanwhile and is still there. `kept` as for a worktree. `was_there` is false if the folder was gone already |
| `project remove` | `{project, done, closed: [{branch, dir, ignored, saved_since, kept, aside, was_there}]}` |
| `quit` | `{closed: true}` |
| `storage show` | `{store, policy, automatic, last_cleanup, blocked_by, over, total, payloads, builds, made_here, runs, reports, temporary, downloads, releases: [{source, app, release, pinned, in_use, bytes, only_branch}]}`. `made_here` is what was built there from source. `reports` are those from other computers, and are part of `runs`. `downloads` are what `server offer` put there. `last_cleanup` is `{at, automatic, expired, freed}` or `null`, `expired` is a number of releases. `blocked_by` is that of `storage clean`. `over` is `null`, or if there is more than `max_total_mb` allows `{limit, by, goes, pinned, in_use, newest, used_lately, blocked, other}`, all in bytes: how much more, what a cleanup now would free, and what keeps the rest |
| `storage show --source` | The same with `source` instead of `store`, and `remote_policy`: whether the server lets launchers change its policy. Missing if it is too old for that |
| `storage policy` | `{store, policy, automatic, last_cleanup}`. After a change also `changed`, which is `false` if it was like that already, and `planned`, a document like that of `storage clean --dry-run` |
| `storage policy --source` | The same with `source` instead of `store`, and `remote_policy`, which is `null` if the server is too old |
| `storage clean` | `{dry_run, policy, releases: [{source, app, release, keep, reason, detail, explanation, frees}], blocked_by, unreferenced, total_before, total_after, over_limit, over}`, and `source` if given. The totals are without work in progress. `detail` is only there for a release that stays although its age, number or size say otherwise: `used-lately`, `shared`, `needed` (another one that stays takes compiled files from it) or `blocked`, with the `reason` `in-use`. `blocked_by` are the releases whose record can't be read, `[{source, app, release}]`. While there is one, nothing goes. `over` is that of `storage show`, for the time after the cleanup |

A **release** is the [signed record](architecture.md#release-and-signature) and `source`, `repository` (on GitHub, or `null`), `key`, `pinned`, `source_payload` and `state`. `state` says what this computer can do with it: `ready`, `available` (on its build server, not here yet), `expired`, `building-not-allowed` (no build for this computer, but source that can be built on it, and nobody has allowed that), `needs-building` (the same, and allowed), `built-here` (that was done, `run` starts it), `not-for-this-platform`, also if the release has source, or `only-branch`: it has no build at all, and `project open --release` opens it. `checkout` is there only if the release [names a branch](architecture.md#a-release-that-is-a-branch): `{branch, repository}`. `source_payload` is `null`, or `{size, unpacked_size, here}` if the release carries source, and `here` says whether that is on this computer. `source_build` is `null`, or [what the record says about it](architecture.md#source-payloads) if it has format 3: `{dir, left_out, targets, needs, build, run}`, each only if it is said. In the record itself this is called `source`. Here `source` is where the release is from, as everywhere. What came with format 2 (`revision`, `default_variant`, `requires_variant`, `hidden`, and `actions` of a variant) is there only if the release uses it.

A **worktree** is `{project, branch, dir, side, commit, changed: [{path, kind}], own, unsent, unsent_work, new, rewritten, gone, release, running, trouble, files, log, kept, aside}`. `release` is the newest release of the branch that is in it, as for `project branches`. `kind` is `added`, `changed` or `removed`. `own` is the number of commits that the branch doesn't have, `unsent` how many of those `send` would send, `unsent_work` how many of them have something of the person's and aren't only Rampe's merge of what is at the remote, `new` how many the branch has and the worktree doesn't. `rewritten` and `gone` are about the branch at the remote. `trouble` is `null`, or why Rampe can't work with the folder. `kept` are files of the person's that could not stay in the folder and that Rampe has put next to it, mostly because the branch has changed the same. `files` are those from releases by their path: `{release: {source, app, release}, from, fit, sha256, made_from, recipe}`, with `from`, the file in the build, and `fit`, one of `same`, `uncommitted` and `other`. `recipe` is the same for two files whose manifests say the same about building them, and missing if that isn't known.

An **aside** is something that was set aside or discarded: `{id, branch, at, discarded, words, files: [{path, kind}], commits, commit, base}`. `discarded` is `null`, or when that was. `words` are those of `-m`, or `null`. `commits` is how many commits went with it that were never sent. `commit` is what it is in the clone, and `base` what its files are compared with. The `aside` of a worktree has those of its branch, the newest first.

A **run**:

```json
{
  "run": "20261222-101530-d4e5f6",
  "source": "local", "app": "clock", "release": "20261222-101500-a1b2c3", "key": "9f86d081…",
  "target": "linux-x86_64", "action": "play", "variant": null, "args": [], "note": "smoke test",
  "started": "2026-12-22T10:15:30.120Z", "ended": "2026-12-22T10:15:31.480Z",
  "outcome": { "status": "exited", "code": 0 },
  "output_bytes": 24, "output_dropped": 0,
  "files": [{ "path": "result.txt", "bytes": 5 }], "files_dropped": [],
  "report": { "state": "off" }, "received": null,
  "note_report": { "state": "off" }, "note_written": "2026-12-22T10:15:30.120Z",
  "log": "/…/output.log", "files_dir": "/…/files"
}
```

A run of something that was built from source on the computer where it ran also has `made_here`: `build` if this was the build, with the action `build`, or `run` if it started what that made. `runs wait` gets reports of both, so look at it before you take one for somebody who tried the app.

`args` are the extra arguments, always as a list. In the text output of `runs show`, those with anything but plain characters are quoted and escaped.

`outcome.status` is `running`, `exited` with `code`, `killed` with `signal`, `failed` with `error` if it never started, or `lost` if the launcher was killed and nobody saw the end. `run` prints the document when the app has ended.

A run of a release from GitHub also has `repository`, and both reports are `off` with a `reason`. So are those of a build here that went well.

`report.state` is `off`, `unsent`, `sent` with `at`, or `failed` with `at`, `reason` and `retry`, which says whether it is tried again by itself. `note_report` says the same about the note as it is now. It is `off` if there never was one or if it stays here, and `unsent` while the report itself hasn't arrived, because it goes with that. It has one more state, `server-too-old` with `at` and `reason`: the build server has the report and can't take the note until Rampe is updated there. Both are `off` as well when something would still have to go but the source gets no reports any more or is gone. On the build machine a report from another computer has `received: {at, login, note: {at, login}}`. `note` in it says when the note last changed there, and is `null` if there never was one. `note_written` is the time by the clock of the computer where it was written, or that of its arrival if that clock was far ahead. A report that could not be sent doesn't change the exit code of `run`.
