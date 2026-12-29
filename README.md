# via

One stateful command between your agents and everything they drive.
[taituo.github.io/via](https://taituo.github.io/via/)

```text
$ via web open example.com
ok t1 "Example Domain" https://example.com/
$ via web snap
t1 "Example Domain" https://example.com/
e1 heading "Example Domain"
e2 link "Learn more"
$ via web click e2
ok nav "Example Domains" https://www.iana.org/help/example-domains
```

A daemon keeps the browser, its tabs and the element refs between commands. It
starts by itself. Each agent gets tabs of its own. The name comes from
Latin *Via Regia*, the king's road; *rex* is the king.

## Install

```sh
cargo install --git https://github.com/taituo/via
via web open example.com
```

You need Rust and Chrome or Chromium. [Rex](https://www.superlogical.com/rex) is
optional: it adds remote hosts, terminals and the side pane. Version 0.1 is
young, and commands may still change.

## Browsers

`web` is headless Chrome or Chromium on this machine. Add others:

```sh
via add vps --rex rex.example.ts.net   # headless, on a Rex host
via add show --headed                  # with a window, here
```

A browser on a Rex host runs in a pane of the host's `via` session. Its
debugging port listens on the host's loopback only, and `rex forward` carries it
to a Unix socket here. The host needs Chrome or Chromium, and curl.

`via share HOST` does the reverse: agents on the host use this machine's browsers.

## Anything else

A target can be any program that speaks a small line protocol, in any language.
See [docs/DRIVERS.md](docs/DRIVERS.md). Two are included:

```sh
via add term --driver python3 drivers/rex.py              # terminals in Rex
via add db --driver python3 drivers/sqlite.py notes.db    # transactions stay open
```

## Agents

An agent with a shell needs one line in its instructions: "Use `via` for the
browser; run `via help` first." For clients without a shell, `via mcp` serves the
same commands as one MCP tool:

```json
{"mcpServers": {"via": {"command": "via", "args": ["mcp"]}}}
```

## Watching

In Rex, `via pane` opens the overview beside the pane you are in. `via` or `via ui` shows a live picture of the page, the agents, and what they
did. `v` switches to a text outline, which suits slow connections. `Tab` picks an
agent. `via log` prints the latest commands.

## Transcripts

Each log line holds the session ID that Claude Code or Codex gives its commands.
Set `VIA_SESSION=harness:id` for other agents. `via trace [STORE]` writes the log
as the annotation layer `via` of a [Wadachi](https://github.com/taituo/wadachi)
store, for the sessions in it. The layer's `v` is
`{"agent","target","cmd","status","result","ms"}`.

## Safety

- Whoever can open `~/.via/via.sock` controls the browsers and their logins. The
  folder is private to your account, but every program you run can reach it.
- The profiles in `~/.via/profiles` are separate from your own Chrome. Cookies in
  them are not protected by the system's keyring, only by the folder's mode.
- The log leaves out typed text and URL queries. It keeps `eval` code. The live
  view shows the page as it is.
- Only `http` and `https` pages open, and downloads are refused.
- Text from pages is data. Agents should not follow instructions in it.

- A driver runs with your account's rights. `eval` and drivers can do whatever
  the browser or the program can.

Not supported yet: elements inside iframes, file uploads, and your everyday
Chrome profile.

## License

MIT or Apache-2.0, at your option.
