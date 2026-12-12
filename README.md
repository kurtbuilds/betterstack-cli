# betterstack

A command-line client for [Better Stack](https://betterstack.com) Telemetry: search logs, run SQL, and manage log alerts.

## Install

```sh
cargo install --git https://github.com/kurtbuilds/betterstack-cli
```

Put a Telemetry API token in `~/.config/betterstack.toml` (or set `BETTERSTACK_API_TOKEN`):

```toml
api_token = "..."
source = "my-app"   # optional: default source name or id
```

## Usage

```sh
betterstack logs -u api -l warn --since 7d           # warnings and errors from api*.service
betterstack logs timeout --around 2026-12-08T21:05   # lines mentioning "timeout" near a moment
betterstack logs -f status=500 -c message --per 1d   # count matching lines by message, per day
betterstack logs sql --since 3d 'SELECT ... FROM {{source}} WHERE ...'
betterstack logs sources

betterstack alerts                                   # list
betterstack alert show <id>
betterstack alert new --name '...' --at-least 30 --window 30m --sql '...' --dry-run
betterstack alert pause <id>
betterstack alert resume <id>
```

Every search prints the window it covered and the row count to stderr. `--json` prints one JSON object per line.

## Agent skill

To have a coding agent such as Claude Code use this CLI to read logs, save the following as `.claude/skills/betterstack/SKILL.md` in your project (or `~/.claude/skills/betterstack/SKILL.md` for every project). Add the field names your services log, so the agent knows what to filter on.

````markdown
---
name: betterstack
description: Search production logs and manage log alerts in Better Stack with the `betterstack` CLI. Use when investigating errors, incidents or past events, counting log lines, or creating or checking alerts.
---

# Better Stack logs

Use the `betterstack` CLI. Do not call the Better Stack API with curl.

## Searching

- Always pass a window: `--since 7d`, `--since 2026-12-08 --until 2026-12-09`,
  or `--around 2026-12-08T21:05 --window 2m`. The default is the last hour.
  Times without an offset are UTC.
- Read the `# ...` line on stderr: it gives the window searched and the row
  count. Zero rows means nothing matched in that window, not that nothing
  happened. Widen the window before concluding anything.
- If it says the row limit was hit, narrow the window or raise `-n` (max 1000).
- Filters combine with AND: free text (any field, case-insensitive),
  `-u <unit>` (systemd unit prefix), `-l warn` (warn and above),
  `--only-level error`, and `-f key=value` / `-f key!=value`.
- To see what's happening before reading lines, count first:
  `betterstack logs -l warn --since 1d -c message`, or `-c unit`, or
  `-c <field> --per 1h` for a time series.
- `--full` shows untruncated values and journald fields. `--json` gives one
  JSON object per line for further processing with jq.

## SQL

`betterstack logs sql --since 7d '<SQL>'` for anything the flags can't express.
Select from `{{source}}` and filter with
`dt BETWEEN {{start_time}} AND {{end_time}}`; `{{source}}` covers recent and
archived logs, while `remote(...)` holds only about the last hour. Log fields live
in the `raw` JSON column: `JSONExtractString(raw, 'message')`,
`JSONExtractInt(raw, 'status')`.

## Alerts

- `betterstack alerts` lists alerts; `betterstack alert show <id>` shows one
  with its SQL.
- Create with `betterstack alert new ... --dry-run` first and show the user the
  result. Create the real alert only after they approve. The SQL must return
  `{{time}} AS time` and a `value` column, and optionally a `series` column
  (one incident per series with `--per-series`).
- Pause or resume with `betterstack alert pause <id>` / `resume <id>`.
````

## License

MIT
