#!/usr/bin/env python3
"""A via driver for terminals in Rex. Each agent has a pane of its own, which you
can watch and type in, and `read` returns only what is new.

    via add term --driver python3 drivers/rex.py [--host HOST] [--session LABEL] [--wait SECONDS]
    via term open
    via term send "make test"
"""
import argparse
import json
import subprocess
import sys
import time

HELP = """open [COMMAND...]  start a shell, or a command, in a pane of your own
send TEXT          type TEXT and press Enter, then read
key KEY            press a key such as ctrl+c, up or enter, then read
read               print what is new since the last read
screen             print everything in the pane
close              close the pane"""
SHELL = ["sh", "-c", 'exec "${SHELL:-sh}" -l']

options = argparse.ArgumentParser()
options.add_argument("--host", help="a Rex host; this machine by default")
options.add_argument("--session", default="via-term", help="the label of the session that holds the panes")
options.add_argument("--wait", type=float, default=10, help="the longest wait for output to rest, in seconds")
options = options.parse_args()
host = options.host
panes = {}  # agent -> [block, lines already read]


def rex(*args):
    r = subprocess.run(["rex", *(["-S", host] if host else []), *args], capture_output=True, text=True, stdin=subprocess.DEVNULL)
    if r.returncode:
        raise ValueError(r.stderr.strip().removeprefix("Error: "))
    return r.stdout


def session():
    for s in json.loads(rex("ls", "--json"))["sessions"]:
        if s.get("label") == options.session:
            return s["session_id"]
    return json.loads(rex("new", options.session, "--json"))["session_id"]


def capture(block):
    return rex("capture", "-s", session(), "-b", block, "--trim", "--unwrap").rstrip("\n").split("\n")


def settle(block):
    """Waits until the output rests for 0.4 s, for at most --wait seconds."""
    end, last, quiet = time.time() + options.wait, None, 0
    while time.time() < end and quiet < 2:
        time.sleep(0.2)
        now = capture(block)
        quiet, last = quiet + 1 if now == last else 0, now
    return last


def new(pane, lines):
    old, same = pane[1], 0
    while same < min(len(old), len(lines)) and old[same] == lines[same]:
        same += 1
    pane[1] = lines
    return "\n".join(lines[same:]).strip("\n") or "(nothing new)"


def run(agent, args):
    verb, rest = args[0], args[1:]
    if verb == "open":
        if agent in panes:
            raise ValueError("you have a pane already; close it first")
        made = json.loads(rex("run", "-s", session(), "--label", agent, "--keep-open", "--focus=false", "--json", "--", *(rest or SHELL)))
        pane = panes[agent] = [made["block_ids"][0], []]
        return new(pane, settle(pane[0]))
    if verb not in ("send", "key", "read", "screen", "close"):
        raise ValueError(f"unknown command {verb!r}; run help")
    pane = panes.get(agent)
    if not pane:
        raise ValueError("no pane: start with open")
    where = ("-s", session(), "-b", pane[0])
    if verb == "send":
        rex("send", *where, "--", " ".join(rest))
        rex("send-key", *where, "enter")
        return new(pane, settle(pane[0]))
    if verb == "key" and rest:
        rex("send-key", *where, *rest)
        return new(pane, settle(pane[0]))
    if verb == "close":
        del panes[agent]
        rex("block", "close", "-s", session(), pane[0])
        return "ok"
    lines = capture(pane[0])
    text = new(pane, lines)
    return text if verb == "read" else "\n".join(lines)


def say(message):
    print(json.dumps(message), flush=True)


say({"driver": "rex terminal", "help": HELP})
for line in sys.stdin:
    q = json.loads(line)
    agent = q["agent"]
    try:
        ok, text = True, run(agent, q["args"])
    except (ValueError, KeyError, OSError) as e:
        ok, text = False, str(e)
        # The person may have closed the pane.
        if agent in panes and "not found" in text:
            del panes[agent]
    screen = "\n".join(panes[agent][1]) if agent in panes else text
    say({"id": q["id"], "ok": ok, "text": text, "view": {"title": "Terminal", "where": host or "local", "text": screen}})
