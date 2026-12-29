# via

One stateful command between your agents and everything they drive.
[taituo.github.io/via](https://taituo.github.io/via/)

```text
$ via web open example.com
ok t1 "Example Domain" https://example.com/
$ via web snap
t1 "Example Domain" https://example.com/
e1 link "Learn more"
$ via web click e1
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

Runs on macOS and Linux. You need Rust and Chrome or Chromium. [Rex](https://www.superlogical.com/rex) is
optional: it adds remote hosts, terminals and the side pane. Version 0.1 is
young, and commands may still change.

## Browsers

`web` is headless Chrome or Chromium on this machine. Add others:

```sh
via add vps --rex rex.example.ts.net   # headless, on a Rex host
via add show --headed                  # with a window, here
via add desk --rex rex.example.ts.net --headed --env DISPLAY=:1   # on the host's desktop
```

On a Mac, install Chrome for Testing or Chromium for local use, or run the browser on a host. Via
falls back to your Chrome with a profile of its own, but while that runs, the Dock opens it in
place of yours.

`via help` lists the options for size, timeout, session, browser and arguments.
They are stored in `~/.via/config.toml`.

A browser on a Rex host runs in a pane of the host's `via` session. Its
debugging port listens on the host's loopback only, and `rex forward` carries it
to a Unix socket here. The host needs Chrome or Chromium, and curl.

Via also runs on the host itself, with browsers of its own. `via share HOST` is for
the other direction: agents on the host reach this machine's browsers with
`VIA_SOCK=~/.via/shared.sock via web open example.com`.

## Follow and take over

Put a browser on a remote desktop and give the address of the desktop:

```sh
via add desk --rex rex.example.ts.net --headed --env DISPLAY=:1 --view https://desk.example/
via watch desk
```

Your own browser opens the desktop. Via doesn't touch its picture or input, so it is
as smooth as the desktop is; [voxl](https://github.com/tembo/voxl) gives 60 pictures a second.

To take over, use the page. A click, a key or the wheel stops the agent. It waits until you have
been still for 10 seconds (`--hold`), is told that the page may have changed, and must look at it
before it can act again.

## Scripts

`click` and `type` take an element's whole name as well as a ref. Refs change when a
page loads again, but names seldom do, so a script can be saved and run anywhere:

```sh
via web open https://en.wikipedia.org
via web type "Search Wikipedia" "$1" --enter
via web text
```

If several elements have the name, via lists their refs instead of guessing.

## Anything else

A target can be any program that speaks a small line protocol, in any language.
See [docs/DRIVERS.md](docs/DRIVERS.md). Two are included:

```sh
via add term --driver python3 drivers/rex.py              # terminals in Rex
via add db --driver python3 drivers/sqlite.py notes.db    # transactions stay open
```

## Panels

`via show` takes a page apart and draws its lists in the terminal, so you never see the
browser. It finds the lists by their shape and needs no rules for each site:

```sh
via show https://news.ycombinator.com
via show https://github.com/trending --on vps --every 600
```

If most rows have a price, you get the market template with a price chart, otherwise the
news template. `s` sorts by price, time or name. What has come since you last had the panel
open is marked and goes first. The preview reads the page behind the row you stop at (`p`
hides it), `Enter` opens that text in full, `o` opens the page in your own browser, `/`
filters, and `t` moves the panel to the next browser, here or on another host.
`via web rows` gives agents the same lists as text or `--json`. Pages without lists of
links, and some unusual ones, come out empty or in odd pieces; `via web text` still works.

## Add-ons

An add-on is a folder in `~/.via/addons`:

| File | Use |
|---|---|
| `panel.toml` | `via show NAME [WORDS]`: `title`, `url` with `{q}` for the words, `target`, `every`, and `after`, the line on a row's page after which the preview starts |
| `SCRIPT.sh` | `via run NAME/SCRIPT [ARG...]`: plain via commands |
| `SKILL.md` | tells an agent when to use them |

A script runs as one unit. The overview shows its steps as they happen, and `x` stops it.
[`addons/`](addons) has examples: `cp -R addons/* ~/.via/addons/`. Scripts run with your
account's rights, so read them first. Via doesn't learn or choose skills; that is the
agent's job.

## Agents

An agent with a shell needs one line in its instructions: "Use `via` for the
browser; run `via help` first." For clients without a shell, `via mcp` serves the
same commands as one MCP tool:

```json
{"mcpServers": {"via": {"command": "via", "args": ["mcp"]}}}
```

## In the terminal

In Rex, `via pane` opens the overview beside the pane you are in. `via` or `via ui` shows a live picture of the page, the agents, and what they
did. In a terminal with
the Kitty graphics protocol, such as Rex, Ghostty or Kitty, the picture has real pixels;
others get colored half blocks. The browser sends a picture only when the page changes,
and only the changed parts go to the terminal.
`z` gives the picture the whole pane, and `v` switches to a text outline, which suits slow
connections. `Tab` picks an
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
