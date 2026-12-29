# Drivers

A driver is a program that gives via a new kind of target. Any language will do.
It reads one JSON object per line on standard input and writes one per line on
standard output. Via starts it on first use and keeps it running, so whatever it
holds in memory (a connection, a cursor, a login) lasts between commands.

```sh
via add db --driver python3 drivers/sqlite.py notes.db
via db help
via db sql "select * from notes"
```

## Protocol

The driver speaks first, within 10 seconds:

```json
{"driver": "sqlite 3.51.0", "help": "sql QUERY  run one statement", "secret": ["login"]}
```

| Field | Meaning |
|---|---|
| `driver` | name and version, shown in the overview |
| `help` | what `via TARGET help` prints |
| `secret` | commands whose arguments stay out of the log |

Then via sends a request for every command:

```json
{"id": 1, "agent": "codex-81f2", "args": ["sql", "select 1"]}
```

and the driver answers with the same `id`:

```json
{"id": 1, "ok": true, "text": "1", "view": {"title": "select 1", "where": "notes.db", "text": "1"}}
```

| Field | Meaning |
|---|---|
| `ok` | `false` makes `via` exit with 1 |
| `text` | the answer, or the error. Keep it short: a model reads it |
| `view` | optional; what the overview shows for this agent |
| `file` | optional; `{"name", "data"}`, base64, written where the agent runs. MCP clients get it as a PNG, so send only PNG |

## Rules

- `agent` names who asks. Keep each agent's state apart.
- Requests from different agents can overlap. Answer in any order.
- When standard input closes, clean up and exit. Via kills the driver after 3 seconds.
- `help` and `quit` never reach the driver.
- A command may take 10 minutes. After that via gives up on the answer.
- Standard error goes to `~/.via/driver.err`.
- A driver runs with your account's rights. Read one before you add it.

## Included

- [`drivers/rex.py`](../drivers/rex.py): terminals in Rex, here or on another host
- [`drivers/sqlite.py`](../drivers/sqlite.py): a SQLite file, with transactions that stay open
