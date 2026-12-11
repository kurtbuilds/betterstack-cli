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

## License

MIT
