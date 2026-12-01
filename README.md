# vibecoderstats

Query subscription usage limits for installed Codex, Claude Code, OpenCode Go, and Ollama Cloud CLIs. Uses local login credentials or environment overrides. Runs on a Tokio `current_thread` runtime.

```sh
cargo install --path . --locked
vibecoderstats
vibecoderstats --provider codex,opencode --window five-hour,weekly --format json
vibecoderstats -p ollama -w monthly -f pretty
```

Providers and windows default to all. Repeat `--provider` or `--window`, pass several values, or separate them with commas. Provider aliases include `claude-code` and `ollama-cloud`; window aliases include `5h` and `5hr`.

The default output is a box-drawn table with a ten-cell remaining-usage meter, rounded down, and reset times rendered as the locale's `%x %X` local time. Providers that return no usage windows are omitted from the table. JSON output is an array of provider reports with `provider`, `status`, `windows`, and an optional `message`. Each window contains its name, usage percentage, and reset time. Reset times preserve the API format: Unix seconds for Codex, timestamp strings for the others. An absent window means the account did not expose that limit. It does not mean zero usage or unlimited usage.

A provider must have an executable on `PATH`, even when you supply environment credentials. Missing providers get `not_installed` reports without reading credentials or making requests. One provider's failure does not prevent the others from returning results.

## Credentials

Nonempty environment credentials take precedence over saved logins.

| Provider | Environment | Saved login |
| --- | --- | --- |
| Codex | `CODEX_ACCESS_TOKEN`, optional `CODEX_ACCOUNT_ID` | `$CODEX_HOME/auth.json`, default `~/.codex/auth.json` |
| Claude Code | `CLAUDE_CODE_OAUTH_TOKEN` | `$CLAUDE_CONFIG_DIR/.credentials.json`, default `~/.claude/.credentials.json`; default Claude Code keychain service on macOS |
| OpenCode Go | `OPENCODE_API_KEY`, optional `OPENCODE_ORG_ID` | Active `opencode-go` or `opencode` credential from `opencode auth export` on v2; `$XDG_DATA_HOME/opencode/auth.json` on v1, default `~/.local/share/opencode/auth.json` |
| Ollama Cloud | `OLLAMA_API_KEY` | `~/.ollama/id_ed25519`, signed requests using Ollama's SSH authentication format |

Codex and Claude require subscription OAuth access tokens. Their ordinary API keys do not grant access to subscription usage endpoints. OpenCode queries Go allowance, not usage for other model providers connected to OpenCode. Use `OPENCODE_API_KEY` for a Go key or an OpenCode Console access token; include `OPENCODE_ORG_ID` for a workspace-scoped Console token.

The tool does not refresh tokens or rewrite credential files. If a token expires, sign in again with the provider CLI or supply a fresh environment credential. Codex OS-keychain storage is not supported. OpenCode v2 credential export may start its own background service.

## Provider windows

| Provider | Reported limits |
| --- | --- |
| Codex | 5-hour and weekly windows when returned; additional model-specific limits retain their names. Window durations determine their classification. |
| Claude Code | 5-hour and weekly limits, including model-specific weekly limits when returned. |
| OpenCode Go | 5-hour, weekly, and monthly limits. |
| Ollama Cloud | Monthly included credits on current plans, or 5-hour and weekly limits on legacy plans. Purchased credits are separate from the subscription allowance. |

The CLI sends usage metadata requests only, with a 20-second timeout and no redirects. It does not generate model responses, print credentials, or include raw API error bodies in output. It does not retry rate-limited endpoints. Avoid rapid polling.

Exit code 0 means all requested providers were either queried, skipped because not installed, or had no requested windows. Exit code 1 means at least one credential or request failed; partial results remain available. Clap uses exit code 2 for invalid arguments.

## Development

```sh
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo fmt --check
```

Live-tested on Linux with Codex, OpenCode Go, and Ollama SSH auth. Claude's missing-login error was verified; a successful Claude account query and macOS keychain lookup were not live-tested.

Request contracts follow [Codex's backend client](https://github.com/openai/codex/blob/main/codex-rs/backend-client/src/client/rate_limit_resets.rs), [OpenCode's usage client](https://github.com/anomalyco/opencode/blob/dev/packages/core/src/usage-limits.ts), and [Ollama's API schema](https://github.com/ollama/ollama/blob/main/docs/openapi.yaml) and [SSH signing code](https://github.com/ollama/ollama/blob/main/auth/auth.go). Claude's OAuth usage endpoint is an internal API. Provider endpoint and credential formats can change.
