# Spike: Godot games packaged on Linux for a Mac

Run on 2026-12-22. Question: can the Linux VM make ready-to-run Apple Silicon builds of the co-op repo's two Godot projects, so that the player's Mac needs no Rust, Godot or checkout?

**Yes for both.** Official export templates, Godot's own ad-hoc signer, zig as the linker for the Rust extension. Both packages started on a hosted Mac (macOS 26.7.3, arm64 VM), were driven over their control port, drew pictures and quit with 0. What a virtual Mac cannot show is [below](#what-only-a-real-mac-can-answer).

| | Climb | Sunward |
| --- | --- | --- |
| Engine | 4.5.1, Compatibility, Rust extension | 4.8, Forward+, generated `court.bin` |
| `codesign --verify --deep --strict` | valid, library too | valid |
| Extended attributes after `gh` and `tar` | none | none |
| Rust extension | loaded, an anchor was placed | has none |
| Renderer on the runner | OpenGL 4.1, Apple Software Renderer | Metal 4.0, Forward+, Apple Paravirtual device |
| Looks | | garden and noon drew. The default look and dusk **crashed** in Forward+ on this virtual GPU and drew in Compatibility |
| Size, raw / zstd -10 / zstd -19 | 95.9 / 26.4 / 23.4 MB | 78.4 / 25.4 / 22.3 MB |

The crash: the default look uses SDFGI, dusk fails in the same way. Godot reports `Format 'R32_Uint' does not support usage as atomic storage image`, then segfaults. The virtual GPU reports family Apple5. An M1 is Apple7, so this is probably the runner and not the package. The stock engine was not tried with those two looks on the runner, so that is a conclusion and not a measurement.

## Export or stock Godot.app

Export. The stock app with the project folder ran as well and drew the same garden pictures.

| | Export | Stock app + folder |
| --- | --- | --- |
| Sunward, raw / download | 78 / 25 MB | 140 / 68 MB, or 1.3 MB per release if the engine is shared |
| Climb, raw / download | 96 / 26 MB | about 362 / 161 MB for the universal engine alone (not run) |
| First Sunward start on the runner | 21 s in both runs | 21 s in both runs |
| Next start | 4–7 s | not measured |
| Launcher must know Godot | no | yes, to share the engine |
| Payload | read-only | the editor binary may write `.godot` into it (not checked) |

First starts include shader compilation and whatever a fresh VM does. Headless both exports are up in 0.5–0.8 s.

## What survives an export

- `court.bin` and `fill.bin` through `FileAccess` on `res://`: only with `include_filter="*.bin,*.json"`. Godot does not see them as resources.
- The `.gdextension` registration: yes, as `Contents/Frameworks/libislands.dylib`. The exporting editor runs on Linux and needs the **Linux** library as well, otherwise scripts that use `Anchor` do not parse.
- Writing under `res://`: no. The climb logs an error and keeps no timeline. Sunward writes to `../project/playtests` relative to the working directory, which is wrong anywhere and impossible from `/`.
- User arguments: yes, **after `--`**. Without the separator an export ignores them. Engine flags such as `--headless`, `--audio-driver`, `--max-fps` and `--rendering-method` work before it. `--path` and `--main-pack` are not in official 4.8 templates, says their help, and a pack in the working directory was not found either. So the engine cannot be shared by keeping the pack outside the app.

So the separator belongs at the end of the action's command and variants only append:

```toml
[action.run.macos-arm64]
command = ["Sunward.app/Contents/MacOS/Sunward", "--max-fps", "60", "--"]

[[variant]]
id = "garden"
label = "Painted garden"
args = ["look=garden"]
```

## Changes the game repo needs

1. `games/islands/project/main.gd` and `games/islands/sunward/walk.gd` choose the timeline's directory like this. Tested in all packages here.

   ```gdscript
   var folder := OS.get_environment("RAMPE_RUN_DIR")
   if folder.is_empty():
       folder = "user://playtests" if OS.has_feature("template") else "res://playtests"
   ```

   Sunward keeps `res://../project/playtests` in place of the last path and passes the result through `ProjectSettings.globalize_path`.
2. `tools/package` and `tools/zig-macos-link` from here, plus a pinned zig 0.16.
3. `rampe.toml` with one app per project, as above.
4. Commit the `.uid` files. Without them every fresh staging copy invents new ones, scenes print an "invalid UID" warning, and packages of one commit can differ between machines.
5. Optional: `textures/vram_compression/import_etc2_astc=true` in both `project.godot`. The script sets it in its copy, because the arm64 export refuses to run without it.

The script renames the project to `Climb` and `Sunward` in its copy. The project name becomes the executable's name and the `user://` directory, and `Sunward Court · C2` would change both with every study.

## Times on this VM

| | Cold | Warm |
| --- | ---: | ---: |
| Climb | 63 s for Linux: templates 5, Rust toolchain and build 51, export 6. The Mac target compiles the extension once more, not timed cold | 6–10 s |
| Sunward | 18 s: templates 4–14, generator 0.3–9, export 4–5 | 5–6 s |

Cold does not include the Linux engines, which were already there. Waiting for the shared build lock is not counted either and was often longer than the work. The script fetches only two members of each 1.35 GB template archive with range requests. Their hashes come from archives checked against Godot's `SHA512-SUMS.txt`.

## Is file-level deduplication worth it?

Compared: four Sunward packages of different commits on the same engine.

- **Linux: yes.** The 75.8 MB engine is the same file every time. Only the 7.5 MB pack changes, 1 MB compressed.
- **Mac: no.** The signature inside the executable covers the resources, so every release has a different 70.7 MB executable. Two of them differ in **52 bytes**.
- A delta against the previous release fixes that: `zstd -19 --patch-from` took a whole Sunward package from 22.3 MB to **45 KB**. Fixed-size or content-defined chunks would find the same thing.

Whole files keyed by hash are enough for wave 1, at about 25 MB per Mac release. If downloads or disk use matter later, build chunks or deltas, not more file-level work.

Two Sunward packages of one tree are byte-identical. The climb is not: Godot's signer gives the library a random identifier, 54 bytes. `rcodesign` does not and also passed every check here, so it is the alternative if reproducible packages matter.

## What only a real Mac can answer

- Sunward's default look and dusk in Forward+, and every frame rate. The runner's rates say nothing about an M1.
- The climb on real OpenGL. The runner used Apple's software renderer.
- Start time on a normal Mac, window focus when a launcher starts the executable, mouse capture, Retina scaling, sound (`Dummy` here).
- That a launcher's own download leaves no quarantine attribute. `spctl` rejects the packages as expected for ad-hoc signatures, so a browser download would be blocked.
- Whether macOS asks for local network access once the climb joins a room.

## Runs

[Run 1](https://github.com/FreshlyBrewedCode/rampe/actions/runs/51036812184) failed on the two crashes and on a control timeout of ours that was too short. [Run 2](https://github.com/FreshlyBrewedCode/rampe/actions/runs/51038139292) passed with those two looks in Compatibility. About 12 runner minutes together. The packages travelled in a pre-release that has been deleted with its tag, so running the workflow again needs a new one.

```sh
# from the root of a game checkout
PACKAGE_CACHE=/big/disk ZIG=/path/to/zig-0.16 …/package sunward macos-arm64 dist/sunward-macos-arm64
…/drive.py sunward evidence garden --headless --arg look=garden --expect light=A -- "$PWD/dist/…/Sunward"
```
