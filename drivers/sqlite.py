#!/usr/bin/env python3
"""A via driver for a SQLite file. Each agent has a connection of its own, so a
transaction stays open between commands.

    via add db --driver python3 drivers/sqlite.py notes.db
    via db sql "select * from notes"
"""
import json
import os
import sqlite3
import sys

HELP = """sql QUERY    run one statement and print its rows, tab-separated
tables       list tables and their columns
begin | commit | rollback"""
LIMIT = 200

path = os.path.abspath(sys.argv[1])
connections = {}


def rows(cursor):
    if not cursor.description:
        return f"ok {max(cursor.rowcount, 0)} rows changed"
    out = ["\t".join(c[0] for c in cursor.description)]
    out += ["\t".join("" if v is None else str(v) for v in r) for r in cursor.fetchmany(LIMIT)]
    if cursor.fetchone():
        out.append(f"… more than {LIMIT} rows: add a limit")
    return "\n".join(out)


def run(agent, args):
    db = connections.get(agent)
    if db is None:
        db = connections[agent] = sqlite3.connect(path, isolation_level=None, timeout=5)
    verb, rest = args[0], " ".join(args[1:])
    if verb == "sql" and rest:
        return rows(db.execute(rest))
    if verb == "tables":
        found = db.execute("select name from sqlite_master where type = 'table' order by name").fetchall()
        columns = lambda t: ", ".join(r[0] for r in db.execute("select name from pragma_table_info(?)", (t,)))
        return "\n".join(f"{t}({columns(t)})" for (t,) in found) or "no tables"
    if verb in ("begin", "commit", "rollback"):
        db.execute(verb)
        return "ok"
    raise ValueError(f"unknown command {verb!r}; run help")


def say(message):
    print(json.dumps(message), flush=True)


say({"driver": f"sqlite {sqlite3.sqlite_version}", "help": HELP})
for line in sys.stdin:
    q = json.loads(line)
    try:
        ok, text = True, run(q["agent"], q["args"])
    except (sqlite3.Error, sqlite3.Warning, ValueError) as e:
        ok, text = False, str(e)
    db = connections.get(q["agent"])
    state = " (in transaction)" if db and db.in_transaction else ""
    view = {"title": " ".join(q["args"]), "where": os.path.basename(path) + state, "text": text}
    say({"id": q["id"], "ok": ok, "text": text, "view": view})
