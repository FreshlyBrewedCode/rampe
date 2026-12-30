# The build server

`rampe serve` shows one store to launchers on other computers. [The architecture](architecture.md#build-server) has the reasons.

## Run it

It listens on this machine only. `tailscale serve` in front of it brings TLS and says who is asking.

```sh
rampe key create                                           # once, if nothing was published yet
cat > ~/.local/share/rampe/server.toml <<'END'
public_url = "https://build.example.com:8449"              # how other computers reach it
allow_logins = ["someone@example.com"]
END
rampe serve                                                # 127.0.0.1:7960, or `listen`
tailscale serve --bg --https=8449 http://127.0.0.1:7960
rampe server invite                                        # the link for `rampe source add`
```

| `server.toml` | |
| --- | --- |
| `public_url` | How other computers reach it |
| `allow_logins` | Whom it answers |
| `listen` | Where it listens, `127.0.0.1:7960` if missing |
| `remote_policy` | `true` lets linked launchers [change how it cleans up](architecture.md#storage). Off if missing |

It is read when the server starts. `--public-url`, `--allow-login` and `--listen` do the same on the command line of `serve` and win over the file. Prefer the file: `server invite` reads it too, so the link can't name an address that the server doesn't answer to. `server invite --url` with another address than the file's is refused.

```ini
# ~/.config/systemd/user/rampe.service
[Unit]
Description=Rampe build server

[Service]
ExecStart=%h/.local/bin/rampe serve
Restart=on-failure
UMask=0077
# It never needs the key that signs releases, and writes nothing but the store.
InaccessiblePaths=%h/.local/share/rampe/keys/publish.key
ProtectSystem=strict
ProtectHome=read-only
ReadWritePaths=%h/.local/share/rampe
PrivateTmp=yes
PrivateDevices=yes
NoNewPrivileges=yes
RestrictAddressFamilies=AF_INET AF_INET6
RestrictSUIDSGID=yes
LockPersonality=yes
MemoryDenyWriteExecute=yes
SystemCallFilter=@system-service

[Install]
WantedBy=default.target
```

The paths are those of the default store, and it must exist, with its key, before the service starts. In a user unit they need unprivileged user namespaces, which some distributions switch off. They are in force if this prints a line: `grep publish.key /proc/$(systemctl --user show rampe -P MainPID)/mountinfo`.

It can be stopped at any time. Publishing needs no restart and works without it. It prints its address when it starts, and errors that are its own fault. It keeps no access log.

**Put nothing but `tailscale serve` in front of it.** That removes a `Tailscale-User-Login` header that the client made up, other proxies pass it on. Users with an account on the build machine itself can reach the port and claim any login.

## Keep it from filling up

```sh
rampe storage policy --automatic on                        # and --keep-newest, --keep-days, --max-total-mb
rampe storage show                                         # the last cleanup, and what keeps it over its limit
```

The running server notices this by itself. From then on it [cleans up by the policy](architecture.md#storage) after something was published and about every hour, but not in the first ten minutes after the policy was changed. What it removed is in [`changes.log`](#what-the-log-holds). If it can't do its work, or the store stays larger than `max_total_mb`, it prints why, once. It only writes into the store, so the unit above needs no change.

**What launchers download doesn't keep a release here.** "Fetched or run in the last 24 hours" is about this machine. A release that expires while a launcher downloads it still arrives, but if the download breaks off it can't be resumed. Pin what others should be able to get for longer.

With `remote_policy = true` in `server.toml`, and after a restart, launchers can change these four values too, within [limits](architecture.md#storage). A value that you set beyond them on this machine stays as long as nobody changes it. So a launcher can also switch `automatic` on while `max_total_mb` or another value is lower than a launcher could set it, and then the server cleans up by your value.

**Update Rampe here, and restart the server, before the first release that says [how its source is built](architecture.md#source-payloads).** That is record format 3. An older server can't read such a release and shows it as refused. And while one record can't be read, no cleanup removes anything in the whole store, because Rampe can't tell which files that release needs.

**The same before the first release that [names a branch](architecture.md#a-release-that-is-a-branch)**, which is record format 4. There the launchers come before the server: an older one can't open such a release, also if it has a build.

**A launcher can build such a release itself**, if a person there allowed it. When that fails, its log arrives here as a report with the action `build` and `made_here: "build"`. A run of something that was built there has `made_here: "run"`. A server from before this leaves the field out, but the first line of the log says it too.

**A clock that is wrong by a year makes everything look old.** Then all goes that isn't pinned, running or among the `keep_newest` of its app, also what was fetched yesterday. If the clock seems to have jumped, the server waits ten minutes, which is enough for a computer that sets its clock from the network. It can't tell a clock that stays wrong from a computer that was off for a year, and cleans up then. Only its output says that it waits, `storage show` doesn't. Where the clock can't be trusted, leave `automatic` off, or set `keep_newest` to what you can't do without.

**After an update of Rampe, restart the server before you switch this on.** An older `rampe` refuses what it doesn't know in these files:

- With `automatic` in `policy.toml`, `storage show` and `storage clean` fail. A server that is still running answers `/v1/storage` with 500 and refuses reports.
- **Reports refused that way are not sent again by themselves.** `rampe runs send RUN` on the computer where it ran sends one again.
- With `remote_policy` in `server.toml`, `rampe serve` doesn't start.

To go back to an older version, run `rampe storage policy --automatic off`, which takes the line out of `policy.toml`, and take `remote_policy` out of `server.toml` by hand.

## Hand out the launcher

A computer without Rampe has to get it from somewhere. This is for that first time only. **A computer that has Rampe gets a new version as a release**, signed and checked like every other: `scripts/publish-self`, see [the window](ui.md#a-new-version).

The server hands out files besides the releases, each under a plain name:

```sh
rampe server offer dist/Rampe-macos-arm64.tar.gz           # copies it into the store. Again replaces it
rampe server offers                                        # names, sizes, dates and SHA-256
rampe server withdraw Rampe-macos-arm64.tar.gz
```

The first page lists them. For a name that ends in `-macos-arm64.tar.gz` it shows the line that installs the app on a Mac. So does `server offer`. The address in it is `public_url`, never what a request says:

```sh
curl -fsSL https://build.example.com:8449/downloads/Rampe-macos-arm64.tar.gz | tar -xz -C /Applications
```

**Rampe's signatures don't cover these files.** Nothing on the other computer checks them, because nothing of Rampe is there yet. What protects this first download is the tailnet with its TLS and the allowed login, and whoever controls the build machine controls the file. To check one by hand, download it to a file first, and compare `shasum -a 256 FILE` with what `rampe server offers` says on the build machine. The page shows the same hash, but it comes from the same server as the file, so it only finds accidents.

They lie in `downloads/` in the store. Only plain files there count, no links and no directories. Cleanup never removes them, but they count towards `max_total_mb`, because only somebody on this machine can add them. `rampe storage show` has a line for them.

## Routes

All of them are checked in this order:

1. **The name.** `Host` must be that of `public_url`, or `127.0.0.1`, `[::1]` or `localhost` with the port that it listens on. Otherwise the answer is 421 and says nothing else. Without this, a web page could point a name of its own at this server (DNS rebinding) and read everything as if it were the page's own server.
2. **The login.** Exactly one `Tailscale-User-Login` header with an allowed login, otherwise 403.
3. **Where it comes from.** Under `/v1/`, the header `Sec-Fetch-Site` must be missing or `none`, otherwise 403. Browsers send this header and launchers don't. A page of another site can't read the answers, but its requests carry the user's login, and enough of them would keep the server busy or a download running. `/downloads/` also allows `same-origin`, so the link on the first page works in a browser, as do `curl` and a typed address. A page of another site can't start a download, but can link to the first page. The pages at `/` can be linked to from anywhere.

Reading, with GET:

| Path | Answer |
| --- | --- |
| `/` | A page with all releases and downloads |
| `/releases/APP/RELEASE` | A page with title, notes, variants, targets, whether it has source, revision, commit and a `rampe://release?…` link. Hidden actions, and variants only for them, are left out |
| `/health` | `{"ok": true}` |
| `/v1/releases` | `{token, releases: [{app, release}], payloads: [sha256]}`. Only names |
| `/v1/releases?after=TOKEN` | The same as soon as it differs from what `TOKEN` stands for, or 204 after 25 seconds |
| `/v1/releases/APP/RELEASE/release.json` | The signed bytes |
| `/v1/releases/APP/RELEASE/release.sig` | The signature |
| `/v1/blobs/SHA256` | A payload file, a build or [source](architecture.md#source-payloads). Understands one `Range` |
| `/downloads/NAME` | An offered file, to be saved and not shown. Understands one `Range` |
| `/v1/storage` | Usage and policy, like `rampe storage show --json`, and `remote_policy`: whether launchers may change the policy |

Changing, with POST:

| Path | Body |
| --- | --- |
| `/v1/releases/APP/RELEASE/runs/RUN` | A [report](architecture.md#reports), `application/x-rampe-report` |
| `/v1/releases/APP/RELEASE/runs/RUN/note` | `{"note": "…", "written": "2026-12-22T10:40:12.345Z"}`, `application/x-rampe-note+json`. Changes the note of a report that is here, an empty one removes it. `written` orders the versions: one from before the note that is here is refused, and one from more than five minutes ahead counts as from now |
| `/v1/releases/APP/RELEASE/pinned` | `{"pinned": true}` or `false` |
| `/v1/releases/APP/RELEASE/remove` | `{}` |
| `/v1/storage/clean` | `{"dry_run": true}` or `false`. Answers like `rampe storage clean --json` |
| `/v1/storage/policy` | `{"keep_newest": 5, "keep_days": 14, "max_total_mb": 20000, "automatic": true}`, all four and [within limits](architecture.md#storage). Answers `{policy, automatic, planned}`. `planned` is a dry run under the new policy, nothing was removed. Without `remote_policy = true` the answer is 403 with the kind `refused` |

There is room for 200 connections at once, others wait. A client that is silent for 30 seconds has to go. Four reports can arrive at the same time, more get 503 and are sent again later. The answer to a report has `new`, which is `false` if it was here already. Equal questions that arrive together for `/`, `/v1/storage` and the list of releases share one look at the store, and measuring the store doesn't lock it.

A change also needs the header `Rampe-Request: 1`, exactly the content type of its body (`application/json` if not said otherwise), a `Content-Length`, and no `Origin` or `Sec-Fetch-Site`. A JSON body must be an object, a list with the right values is refused. Errors are `{"error": {"kind", "message"}}`. No route publishes or offers a file, changes the limits for reports or reads runs.

The note has a content type of its own because of older servers: they refuse one they don't know before they look at anything else, so a launcher can say "that Rampe is older" instead of guessing. For a run whose report isn't here the answer is 404, for a run of this machine or of another release 400.

What is served are the releases published into this store, not those synced from other servers. Whoever knows the hash of a payload gets it, whatever its source. So whoever may use the server can read the source of a release that carries it.

## What the log holds

`changes.log` in the store has two JSON lines per change over the network, and per automatic cleanup that removed something, one before it and one after it. Nothing removes old lines.

```json
{"time":"2026-12-22T10:20:00Z","login":"someone@example.com","state":"begun","change":"report","source":"local","app":"clock","release":"…","run":"…","bytes":5120}
{"time":"2026-12-22T10:20:01Z","login":"someone@example.com","state":"done","begun":"2026-12-22T10:20:00Z","change":"report","source":"local","app":"clock","release":"…","run":"…","bytes":5120}
```

- `change` is `report`, `note`, `pin`, `unpin`, `remove`, `clean` or `policy`. `login` is `null` in development mode.
- `state` is `begun`, then `done` or `failed` with `error`. `begun` in the second line is the time of the first.
- `note` has `run` and `bytes`, and never what the note says.
- A report that made older ones go has their ids in `pushed_out`. `clean` has `expired`, a list of releases, and `freed` bytes in its second line, and no release.
- `policy` has the values before and after as `old` and `new`, each with `keep_newest`, `keep_days`, `max_total_mb` and `automatic`.
- `"by": "server"` marks an automatic cleanup. Nobody asked for it, so `login` is `null`. It has `expired` and `freed` in both lines.
- If the first line can't be written, for example on a full disk, nothing is changed. If only the second can't, the change stands and the server prints an error. So a `begun` without a second line may have happened.
- Lines from before this format have no `state`. They were written after the change.

Dry runs, requests that are refused before they reach the store, repeated reports and notes, a policy that is so already, automatic cleanups that found nothing and everything that `rampe` does on the machine itself are not in it.

## Try it

To look at it without Tailscale, use a temporary store and `--unauthenticated-for-development`.
