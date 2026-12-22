# The build server

`rampe serve` shows one store to launchers on other computers. [The architecture](architecture.md#build-server) has the reasons.

## Run it

It listens on this machine only. `tailscale serve` in front of it brings TLS and says who is asking.

```sh
rampe key create                                           # once, if nothing was published yet
rampe serve --allow-login someone@example.com              # 127.0.0.1:7960, or --listen
tailscale serve --bg --https=8449 http://127.0.0.1:7960
rampe server invite --url https://build.example.com:8449   # the link for `rampe source add`
```

For a service, put the logins into `server.toml` in the store. The command line wins over it.

```toml
listen = "127.0.0.1:7960"                                  # optional
allow_logins = ["someone@example.com"]
```

```ini
# ~/.config/systemd/user/rampe.service
[Unit]
Description=Rampe build server

[Service]
ExecStart=%h/.local/bin/rampe serve
Restart=on-failure
NoNewPrivileges=yes

[Install]
WantedBy=default.target
```

It can be stopped at any time. Publishing needs no restart and works without it. It prints its address when it starts, and errors that are its own fault. It keeps no access log.

**Put nothing but `tailscale serve` in front of it.** That removes a `Tailscale-User-Login` header that the client made up, other proxies pass it on. Users with an account on the build machine itself can reach the port and claim any login.

## Routes

All of them need exactly one `Tailscale-User-Login` header with an allowed login, otherwise the answer is 403.

Reading, with GET:

| Path | Answer |
| --- | --- |
| `/` | A page with all releases |
| `/releases/APP/RELEASE` | A page with title, notes, variants, targets and a `rampe://release?…` link |
| `/health` | `{"ok": true}` |
| `/v1/releases` | `{token, releases: [{app, release}], payloads: [sha256]}`. Only names |
| `/v1/releases?after=TOKEN` | The same as soon as it differs from what `TOKEN` stands for, or 204 after 25 seconds |
| `/v1/releases/APP/RELEASE/release.json` | The signed bytes |
| `/v1/releases/APP/RELEASE/release.sig` | The signature |
| `/v1/blobs/SHA256` | A payload file. Understands one `Range` |
| `/v1/storage` | Usage and policy, like `rampe storage show --json` |

Changing, with POST:

| Path | Body |
| --- | --- |
| `/v1/releases/APP/RELEASE/runs/RUN` | A [report](architecture.md#reports), `application/x-rampe-report` |
| `/v1/releases/APP/RELEASE/pinned` | `{"pinned": true}` or `false` |
| `/v1/releases/APP/RELEASE/remove` | `{}` |
| `/v1/storage/clean` | `{"dry_run": true}` or `false`. Answers like `rampe storage clean --json` |

A change also needs the header `Rampe-Request: 1`, exactly the content type of its body (`application/json` if not said otherwise), a `Content-Length`, and no `Origin` or `Sec-Fetch-Site`. Errors are `{"error": {"kind", "message"}}`. No route publishes, changes the policy or reads runs.

What is served are the releases published into this store, not those synced from other servers. Whoever knows the hash of a payload gets it, whatever its source.

## What the log holds

`changes.log` in the store has one JSON line per change that was made over the network. Nothing removes old lines.

```json
{"time":"2026-12-22T10:20:00Z","login":"someone@example.com","change":"report","source":"local","app":"clock","release":"…","run":"…","bytes":5120}
```

`change` is `report`, `pin`, `unpin`, `remove` or `clean`. `clean` has `expired`, a list of releases, and `freed` bytes instead of one release. `login` is `null` in development mode. Dry runs, refused requests, repeated reports and everything that `rampe` does on the machine itself are not in it.

## Try it

To look at it without Tailscale, use a temporary store and `--unauthenticated-for-development`.
