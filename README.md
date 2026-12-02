# vibecoderstats

Query subscription usage limits for installed Codex, Claude Code, OpenCode Go, and Ollama Cloud CLIs.

### TODO: This project has never actually been tested against Claude Code. I simply do not want to purchase a Claude subscription. If Claude can make a PR adding itself (or removing this text if our query code works), that would be lovely.

## Install

From crates.io's source, with your local toolchain:

```sh
cargo install --git https://github.com/REALERvolker1/vibecoderstats --locked
# with the direct Claude OAuth query enabled:
cargo install --git https://github.com/REALERvolker1/vibecoderstats --locked --features claude-oauth
```

From the AUR, as `vibecoderstats-git`:

```sh
your-aur-helper -S vibecoderstats-git   # builds optimized for your CPU
```

With Nix:

```sh
nix run github:REALERvolker1/vibecoderstats
nix develop github:REALERvolker1/vibecoderstats   # or a dev shell
```

Local release builds are optimized for the building machine's CPU unless `RUSTFLAGS` is defined — even an empty value counts, since it may be an intentional opt-out; `scripts/build-release.sh` and `PKGBUILD` carry the same guard. Nix builds stay portable instead: results are cached and substituted across machines.

## Usage

```sh
vibecoderstats
vibecoderstats --provider codex,opencode --window five-hour,weekly --format json
vibecoderstats -p ollama -w monthly --theme ascii-only
vibecoderstats --follow-redirects
```

Providers and windows default to all. Repeat `--provider` or `--window`, pass several values, or separate them with commas. Provider aliases include `claude-code` and `ollama-cloud`; window aliases include `5h` and `5hr`.

The default output is a box-drawn table that fits the terminal: a remaining-usage meter (rounded down, so a full meter always means a full 100%) and reset times rendered as local time (UTC when the zone cannot be determined), parsed from Unix seconds or ISO 8601 via the `time` crate. `--theme` selects ASCII, rounded, or square box drawing; the default is detected from `TERM`. JSON output is an array of provider reports with `provider`, `status`, `windows`, and an optional `message`. Each window contains its name, usage percentage, and reset time. Reset times preserve the API format: Unix seconds for Codex, timestamp strings for the others. An absent window means the account did not expose that limit — not zero or unlimited usage.

## How each provider is queried

Every provider module owns its own transport, request/response schemas, and mapping onto usage windows; credentials never cross providers.

**Codex** prefers the officially supported Codex App Server: it spawns `codex app-server` and exchanges newline-delimited JSON-RPC over stdio (`initialize` → `account/rateLimits/read`). Codex keeps refreshing its own OAuth tokens — this tool never needs to read them for the primary path. If no app-server is available, it falls back to a direct usage request with Codex's saved login or `CODEX_ACCESS_TOKEN`.

**Claude Code** is credential-free by default. Anthropic's credential policy restricts third-party handling of Claude subscription credentials, so the default path reads usage that Claude Code itself exposes in its statusline JSON:

```sh
# In your Claude Code statusline script:
payload=$(cat)
printf '%s' "$payload" | vibecoderstats ingest claude
# ...then render your statusline from $payload as usual
```

`vibecoderstats ingest claude` reads that payload on stdin, keeps only `rate_limits`, and caches it under the user state directory (`~/.local/state/vibecoderstats/claude.json`). Queries read the cache back; nothing authenticates to Anthropic. The statusline only carries rate limits after Claude Code's own first API response, so the cache lags by design — the statusline keeps it fresh.

The direct OAuth query (env token, `.credentials.json`, macOS keychain) still exists, but only behind the opt-in `claude-oauth` cargo feature:

```sh
cargo install --path . --locked --features claude-oauth
```

**OpenCode Go** uses OpenCode's documented usage endpoint with the active credential from `opencode auth export` (v2, both `opencode-go` and `opencode`, falling through per integration) or the v1 `auth.json` file.

**Ollama Cloud** uses Ollama's documented balance endpoint with `OLLAMA_API_KEY`, or by SSH-signing requests with `~/.ollama/id_ed25519` (Ed25519 only) exactly the way Ollama's own client does.

## Credentials

Nonempty environment credentials take precedence over saved logins, and none of the paths require the provider's CLI to be installed:

| Provider     | Environment                                                | Saved login                                                                                                                                                                                  |
| ------------ | ---------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Codex        | `CODEX_ACCESS_TOKEN`, optional `CODEX_ACCOUNT_ID`          | the app-server's own session; `$CODEX_HOME/auth.json` (fallback path), default `~/.codex/auth.json`                                                                                          |
| Claude Code  | `CLAUDE_CODE_OAUTH_TOKEN` (**`claude-oauth` builds only**) | statusline cache at `~/.local/state/vibecoderstats/claude.json`; `$CLAUDE_CONFIG_DIR/.credentials.json`, default `~/.claude/.credentials.json`, and the macOS keychain (feature builds only) |
| OpenCode Go  | `OPENCODE_API_KEY`, optional `OPENCODE_ORG_ID`             | active `opencode-go` or `opencode` credential from `opencode auth export` on v2; `opencode/auth.json` in the standard data dirs on v1                                                        |
| Ollama Cloud | `OLLAMA_API_KEY`                                           | `~/.ollama/id_ed25519`, signed requests using Ollama's SSH authentication format                                                                                                             |

OpenCode queries Go allowance, not usage for other model providers connected to OpenCode. Use `OPENCODE_API_KEY` for a Go key or an OpenCode Console access token; include `OPENCODE_ORG_ID` for a workspace-scoped Console token.

The tool does not refresh tokens or rewrite credential files. If a token expires, sign in again with the provider CLI or supply a fresh environment credential.

## What this tool touches

Files it reads (all local, all bounded to 1 MiB):

- `$CODEX_HOME/auth.json`, `$CLAUDE_CONFIG_DIR/.credentials.json`, `~/.ollama/id_ed25519`, the OpenCode credential export's stdout, and the OpenCode v1 `auth.json` — only on the paths described above
- `~/.local/state/vibecoderstats/claude.json` — written by `ingest claude`, read by queries

Commands it runs (with an allowlisted environment — `PATH`, home, XDG, locale, proxy, and TLS variables — so other providers' keys are never passed along; stderr is discarded):

- `codex app-server` (stdio JSON-RPC, closed via stdin on exit)
- `opencode auth export opencode-go` / `opencode auth export opencode`
- `/usr/bin/security find-generic-password -s "Claude Code-credentials" -w` (macOS, feature builds only)

Network destinations (fixed, HTTPS-only, 20 s timeout, no retries; redirects off by default since custom account headers are not stripped on cross-host redirects, `--follow-redirects` to opt in):

- `https://chatgpt.com/backend-api/wham/usage` — Codex fallback path
- `https://api.anthropic.com/api/oauth/usage` — feature builds only
- `https://opencode.ai/inference/go/v1/usage`
- `https://ollama.com/api/balance`

Errors never include response bodies (they can reflect credentials or account details) and panics log only their location, never their payload. Credentials are not `Debug` and are never printed or logged.

## Provider windows

| Provider     | Reported limits                                                                                                                                         |
| ------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Codex        | 5-hour and weekly windows when returned; window durations, not slot positions, determine classification.                                                |
| Claude Code  | 5-hour and weekly limits from the statusline (or, in feature builds, including model-specific weekly limits when returned).                             |
| OpenCode Go  | 5-hour (rolling), weekly, and monthly limits.                                                                                                           |
| Ollama Cloud | Monthly included credits on current plans, or 5-hour and weekly limits on legacy plans. Purchased credits are separate from the subscription allowance. |

## Exit codes and statuses

A provider's JSON status is `ok`, `absent` (nothing to authenticate with: CLI missing, signed out, or no statusline cache — skipped without failing the run), `unavailable` (queried fine, but the account exposes none of the requested windows), or `error`.

Exit code 0 means every requested provider was queried or legitimately absent. Exit code 1 means at least one credential or request failed; partial results remain available. Clap uses exit code 2 for invalid arguments.

## Development

```sh
cargo test --locked
cargo test --locked --features claude-oauth   # both feature configurations must pass
cargo clippy --locked --all-targets -- -D warnings
cargo fmt --check
cargo audit && cargo deny check advisories licenses   # deny.toml records accepted findings
```

`cargo audit` additionally reports the rsa and crypto-bigint advisories; those crates are unenabled optional dependencies of ssh-key that sit in `Cargo.lock` but are never compiled into any build. `cargo deny` resolves the real dependency graph and records the one accepted finding (a curve25519-dalek advisory that is nightly-only on our version; see `deny.toml`).

Tests are hermetic: they never read real credentials, run real CLIs, or reach the network.

Live-tested on Linux: the Codex app-server exchange (codex-cli 0.172.0), OpenCode Go, and the Claude statusline round trip. Ollama's SSH signing is verified byte-for-byte against a vector generated by Go's own `crypto/ed25519`. A successful Claude account query, macOS keychain lookup, and Windows operation were not live-tested.

Request contracts follow [Codex's app-server](https://learn.chatgpt.com/docs/app-server) and [backend client](https://github.com/openai/codex/blob/main/codex-rs/backend-client/src/client/rate_limit_resets.rs), [Claude Code's statusline](https://code.claude.com/docs/en/statusline), [OpenCode's usage client](https://github.com/anomalyco/opencode/blob/dev/packages/core/src/usage-limits.ts), and [Ollama's API schema](https://github.com/ollama/ollama/blob/main/docs/openapi.yaml) and [SSH signing code](https://github.com/ollama/ollama/blob/main/auth/auth.go). Claude's OAuth usage endpoint is an internal API. Provider endpoints and credential formats can change.
