#!/usr/bin/env python3
"""Start a packaged game, drive it over its loopback control port and report.

    drive.py climb|sunward EVIDENCE_DIR NAME [--headless] [--capture] [--no-separator]
             [--expect KEY=VALUE]... [--arg ARG]... -- COMMAND...

COMMAND is the executable plus engine flags. Everything the game gets from a
launcher is added here: RAMPE_RUN_DIR, the `--` separator and user arguments.
Prints one line of JSON and fails if a check does.
"""
import argparse
import json
import os
import socket
import subprocess
import sys
import time
from pathlib import Path


def ask(port, action="state", timeout=30.0):   # shaders may compile between two frames
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.bind(("127.0.0.1", 0))
        sock.settimeout(timeout)
        sock.sendto(action.encode(), ("127.0.0.1", port))
        return json.loads(sock.recv(65535))


def main():
    split = sys.argv.index("--")
    parser = argparse.ArgumentParser()
    parser.add_argument("app", choices=["climb", "sunward"])
    parser.add_argument("evidence", type=Path)
    parser.add_argument("name")
    parser.add_argument("--headless", action="store_true")
    parser.add_argument("--capture", action="store_true")
    parser.add_argument("--no-separator", action="store_true")
    parser.add_argument("--expect", action="append", default=[])
    parser.add_argument("--arg", action="append", default=[])
    options = parser.parse_args(sys.argv[1:split])
    command = sys.argv[split + 1:]

    run = (options.evidence / options.name).resolve()
    (run / "run").mkdir(parents=True)
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    user = [*options.arg, f"control={port}"]
    if options.capture:
        user.append(f"capture={run / 'climb.png' if options.app == 'climb' else run}")
    command += ["--audio-driver", "Dummy", "--max-fps", "60"]
    if options.headless:
        command.append("--headless")
    command += ([] if options.no_separator else ["--"]) + user
    report = {"name": options.name, "command": [Path(command[0]).name, *command[1:]]}

    log = (run / "output.log").open("w+")
    # `/` is the working directory a Finder start would have. Relative writes fail there.
    begin = time.monotonic()
    game = subprocess.Popen(command, cwd="/", stdout=log, stderr=subprocess.STDOUT,
                            env=dict(os.environ, RAMPE_RUN_DIR=str(run / "run")))

    def wait(condition, what, seconds=60):
        deadline, state = time.monotonic() + seconds, None
        while time.monotonic() < deadline:
            if game.poll() is not None:
                raise RuntimeError(f"exited with {game.returncode} during {what}")
            try:
                state = ask(port, timeout=0.2)
                if condition(state):
                    return state
            except (socket.timeout, ConnectionError):
                pass
            time.sleep(0.02)
        raise TimeoutError(f"{what}, last state {state}")

    def me(state):
        return state["players"][str(state["me"])]

    def picture(path, label):
        path.unlink(missing_ok=True)
        ask(port, "capture")
        deadline = time.monotonic() + 30
        while not (path.exists() and path.read_bytes().endswith(b"IEND\xaeB`\x82")):
            if time.monotonic() > deadline:
                raise TimeoutError(f"capture {label}")
            time.sleep(0.05)
        path.replace(run / f"{label}.png")

    try:
        state = wait(lambda s: s["tick"] > 0 and str(s["me"]) in s["players"], "startup")
        report["seconds_to_running_player"] = round(time.monotonic() - begin, 2)
        if options.app == "climb":
            # The anchor is a class of the Rust extension. Walk to the wall, climb, place it.
            ask(port, "move -1 0 20")
            wait(lambda s: abs(me(s)["position"][0] + 2) < 0.15 and not me(s)["moving"], "walk")
            ask(port, "move 0 -1 220")
            wait(lambda s: me(s)["surface"], "grip")
            ask(port, "climb 0 1 123")
            wait(lambda s: me(s)["surface"] and not me(s)["moving"] and me(s)["position"][1] > 4.5, "climb")
            ask(port, "anchor")
            state = wait(lambda s: s["anchors"] and me(s)["clip"] == 1, "anchor")
            report["anchor"] = state["anchors"]["1"]
            if options.capture:
                picture(run / "climb.png", "climb")
        else:
            state = wait(lambda s: s["players"]["1"]["on_floor"], "ground")
            for pair in options.expect:
                key, _, value = pair.partition("=")
                assert str(state[key]) == value, (pair, state[key])
            report["state"] = {k: state[k] for k in ("light", "clouds", "surface", "sdfgi", "gain")}
            if options.capture:
                for view in ("Approach", "Orchard", "Breach"):
                    start = ask(port, f"view {view}")
                    state = wait(lambda s: s["rendered"] >= start["rendered"] + 120, view, 240)
                    report[f"fps_{view}"] = round((state["rendered"] - start["rendered"]) * 1000
                                                  / (state["time_ms"] - start["time_ms"]), 1)
                    picture(run / f"{view}-baseline.png", view)
        events = ask(port, "events")
        written = [json.loads(line) for line in Path(events["file"]).read_text().splitlines()]
        assert Path(events["file"]).parent == run / "run" and written, events["file"]
        report["timeline_events"] = len(written)
        ask(port, "quit")
        report["exit"] = game.wait(timeout=20)
        assert report["exit"] == 0
        report["ok"] = True
    except Exception as error:
        report.update(ok=False, error=repr(error)[:600], exit=game.poll())
    finally:
        if game.poll() is None:
            game.kill()
            game.wait()
        log.seek(0)
        lines = log.read().splitlines()
        report["errors"] = [line[:300] for line in lines if "ERROR" in line][:12]
        report["engine"] = [line[:300] for line in lines if any(
            mark in line for mark in ("OpenGL", "Metal", "Vulkan", "godot-rust", "Sunward Court"))]
    print(json.dumps(report))
    sys.exit(not report["ok"])


main()
