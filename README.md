# gitkeep

A CLI tool for maintaining local archives of users and organizations on GitHub, GitLab, Forgejo, and Gitea. Point it at one or more accounts and it clones every repo, then keeps them up to date on subsequent runs.

## Download

Pre-built binaries are available on the [releases page](https://github.com/trypsynth/gitkeep/releases/latest).

| Platform | Architecture | Download |
|----------|-------------|---------|
| Linux | x86_64 | [gitkeep-x86_64-unknown-linux-musl](https://github.com/trypsynth/gitkeep/releases/latest/download/gitkeep-x86_64-unknown-linux-musl) |
| Linux | ARM64 | [gitkeep-aarch64-unknown-linux-musl](https://github.com/trypsynth/gitkeep/releases/latest/download/gitkeep-aarch64-unknown-linux-musl) |
| macOS | x86_64 | [gitkeep-x86_64-apple-darwin](https://github.com/trypsynth/gitkeep/releases/latest/download/gitkeep-x86_64-apple-darwin) |
| macOS | ARM64 (Apple Silicon) | [gitkeep-aarch64-apple-darwin](https://github.com/trypsynth/gitkeep/releases/latest/download/gitkeep-aarch64-apple-darwin) |
| Windows | x86_64 | [gitkeep-x86_64-pc-windows-msvc.exe](https://github.com/trypsynth/gitkeep/releases/latest/download/gitkeep-x86_64-pc-windows-msvc.exe) |
| Windows | ARM64 | [gitkeep-aarch64-pc-windows-msvc.exe](https://github.com/trypsynth/gitkeep/releases/latest/download/gitkeep-aarch64-pc-windows-msvc.exe) |

## Install

### With cargo

```bash
cargo install --locked gitkeep
```

### From source

```bash
git clone https://github.com/trypsynth/gitkeep
cd gitkeep
cargo install --path .
```

## Quick start

```bash
gitkeep init          # set archive directory and clone URL preference
gitkeep login         # authenticate with a GitHub personal access token
gitkeep add trypsynth # add a user (clones all their repos immediately)
gitkeep sync          # sync everything
gitkeep list          # show what's tracked
```

## Commands

### `init`
Configure the archive directory, whether to use SSH or HTTPS clone URLs, whether to clone submodules by default, and whether repos are cloned immediately when added. Re-run at any time to update settings; your token and tracked users are preserved.

### `login`
Authenticate with a GitHub personal access token. Opens the token creation page in your browser, validates the token, and saves it to config. Also offers to add your own account to the tracked list (defaults to yes), cloning its repos right away unless you turned that off in `init`.

### `add <TARGET>...`
Add one or more GitHub users, orgs, or individual repos to the archive list and clone them immediately. A target is either a plain username/org (tracks the whole account) or `user/repo` (pins just that one repo). Adding `user/repo` for a repo you removed from a tracked account starts syncing it again, and adding one of its forks archives that fork even if the account is tracked without `--forks`. Several repos from one owner can be listed as `user/a,b,c`.

Repos on other forges are given as URLs (or as `host/path`): `gitkeep add https://gitlab.example.com/some-group` tracks a GitLab group (including subgroups), `gitkeep add https://codeberg.org/some-user` tracks a Forgejo user or org, and a URL to a single project adds just that one. GitLab and Forgejo (such as Codeberg) are supported, as is Gitea, which shares Forgejo's API. The first time you add something from a host, gitkeep detects which forge it runs and records it in the config. These archives are stored under `<host>/<namespace>/<project>`, and everywhere such a repo is referenced (`remove`, `sync`, `list`) uses the same `host/namespace/project` format, or the full URL. Public repos work without authentication; for private ones, add a personal access token for that host to the config (`kind` is `gitlab` or `forgejo`):

```toml
[hosts."gitlab.example.com"]
kind = "gitlab"
token = "glpat-..."
use_ssh = false  # optional: overrides the global SSH setting for this host
```

Any other host that serves git, such as cgit, gitweb, or a bare SSH server, works too, one repo at a time: `gitkeep add https://git.example.com/someone/repo` (or `myserver:repo` for an SSH alias) tracks it if `git ls-remote` can reach it. Such hosts have no API to list an account's repos, so whole accounts can't be tracked there, and every sync pulls each repo.

Gitolite servers have no web API, so they're added through an SSH alias from your `~/.ssh/config`, in the same `alias:path` form you clone with: `gitkeep add myserver:` tracks every repo your key can read there, and `gitkeep add myserver:some-repo` (or `myserver:a,b`) tracks just those. gitkeep asks `ssh` which host the alias connects to and stores the archives under that host name, as `<host>/<repo>`; cloning and listing still go through the alias, so its port, user and key settings apply. Gitolite doesn't report when a repo was last pushed, so every sync pulls each repo.

| Flag | Description |
|------|-------------|
| `--forks` | Include forked repositories for these accounts |
| `--wikis` | Also archive the wikis of these accounts' repos (or these repos), beside each as `<repo>.wiki`. Forges report whether a wiki is turned on rather than whether it has pages, so repos with an empty one are tried and skipped quietly each sync |
| `--stars` | Also archive the repos these GitHub accounts have starred, stored under each repo's own owner as `owner/repo`. Starred forks are included even without `--forks`. To stop archiving one, unstar it; `remove` can't, since the next sync would clone it again |
| `--gists` | Also archive these GitHub accounts' gists, as `gist.github.com/<account>/<gist id>`. With a token, your own secret gists are included. To stop archiving one, delete the gist |
| `--frozen` | Track the account but never update it during bulk syncs (see `freeze`) |
| `--submodules` | Clone submodules for these accounts/repos, overriding the global default |
| `--no-submodules` | Never clone submodules for these accounts/repos, overriding the global default |
| `--no-sync` | Add to the tracked list without cloning right now, overriding the config default |
| `--sync` | Clone immediately after adding, overriding a `no_sync = true` config default |

### `sync [TARGET]...`  _(alias: `run`)_
Sync every tracked account that isn't frozen, plus individually tracked repos. Pass targets (in the same forms as `add`) to sync only those instead, including frozen accounts; naming a repo inside a tracked account syncs that account. Targets that aren't tracked yet are added first, just like `add`.

| Flag | Description |
|------|-------------|
| `--forks` | Include forks for this run only (does not save to config) |
| `--submodules` | Clone submodules for this run only (does not save to config) |
| `-p, --pull-only` | Only pull existing repos; skip checking for new ones |
| `-n, --new-only` | Only clone new repos; skip pulling existing ones |
| `-q, --quiet` | Suppress all output except errors and the final summary |
| `-v, --verbose` | Show raw git output and per-repo detail (runs one repo at a time) |
| `-j, --jobs <N>` | How many repos to clone or pull at once (default: one per CPU thread, between 4 and 16) |

By default, repos are cloned and pulled several at a time: one per CPU thread, but at least 4 and at most 16. Set `jobs = <N>` in `~/.gitkeep.toml` to change that for every sync, including the one `add` runs. Use `jobs = 1` if git needs to prompt you for credentials or a key passphrase, since several prompts at once would collide.

A sync that fails to pull an existing repo because it no longer matches what's on GitHub (e.g. the `owner/name` was deleted and recreated as a different repo) automatically deletes the stale local clone and re-clones it.

### `freeze <ACCOUNT>...` / `unfreeze <ACCOUNT>...`
Stop or resume updating tracked accounts in bulk syncs, without removing them or touching their archives. A frozen account is still updated when you name it, as in `gitkeep sync <account>`, and `list` tags it as frozen. Accounts are given in the same forms as `add`; single repos can't be frozen.

### `list`  _(alias: `ls`)_
Show all tracked users and orgs, including any per-account flags, individually tracked repos, and repos removed from tracked accounts.

### `size [ACCOUNT]`  _(alias: `du`)_
Show the total on-disk size of the archive, or of one account when you name it, in the same forms as `add` (`gitkeep du trypsynth`, `gitkeep du myserver:`).

| Flag | Description |
|------|-------------|
| `-s, --format <FORMAT>` | Unit format: `decimal` (kB/MB/GB, base 1000), `binary` (KiB/MiB/GiB, base 1024, default), or `raw` (exact byte count) |
| `-b, --breakdown` | Also list each account's size, largest first, or each repo's when an account is named |

### `prune`
Delete the local copies of repos that nothing tracked lists any more: repos deleted or made private upstream, repos removed from a tracked account, unstarred repos, and leftovers from accounts you stopped tracking. Everything tracked is listed from its forge first, frozen accounts included, without cloning or pulling anything. The repos to delete are then shown with their sizes, and nothing is deleted until you confirm. If anything can't be listed, nothing is pruned, since its repos would look untracked. Pass `-y, --yes` to skip the prompt. Any repo folder in the archive counts, so a repo you cloned there by hand would be listed too.

### `remove <TARGET>...`  _(alias: `rm`)_
Stop tracking one or more users, orgs, or repos. Accepts either a plain username/org or `user/repo`. A `user/repo` target can be an individually pinned repo or a single repo under a fully tracked account; the latter is left out of future syncs while the rest of the account keeps syncing (run `gitkeep add user/repo` to undo). Like `add`, it accepts `user/a,b,c` to name several repos from one owner. GitLab projects work the same way as `host/namespace/project` (or the URL), including removing one project from a tracked group. Prompts to delete each local archive directory: `y` deletes it, `n` (or Enter) keeps it, and `a` deletes it and every later one in the same command without asking again. Pass `--delete` to skip the prompts. If a target isn't tracked as a full user but has individually pinned repos under it, prompts to remove those too.

| Flag | Description |
|------|-------------|
| `-d, --delete` | Also delete the local archive directory for these targets |
| `-y, --yes` | Skip all confirmation prompts, assuming "yes" |

## Running on a schedule

`gitkeep sync -q` prints only errors and the final summary, and exits non-zero if any repo failed, so it suits cron and timers. With cron (Linux or macOS), this syncs every night at 4am:

```cron
0 4 * * * $HOME/.cargo/bin/gitkeep sync -q
```

Or with a systemd user timer, which catches up on a missed run after the machine was off. Save these two files to `~/.config/systemd/user/`:

```ini
# gitkeep.service
[Unit]
Description=Sync the gitkeep archive

[Service]
Type=oneshot
ExecStart=%h/.cargo/bin/gitkeep sync -q
```

```ini
# gitkeep.timer
[Unit]
Description=Sync the gitkeep archive daily

[Timer]
OnCalendar=daily
Persistent=true

[Install]
WantedBy=timers.target
```

Then run `systemctl --user enable --now gitkeep.timer`, and `loginctl enable-linger` if it should run while you're logged out. Repos cloned over SSH need a key the job can use without a prompt, such as one without a passphrase or one held by an agent the job can reach.

## Development

Formatting relies on unstable rustfmt options (see `rustfmt.toml`), which stable rustfmt silently ignores. Format with the nightly toolchain:

```bash
rustup toolchain install nightly --component rustfmt
cargo +nightly fmt
```

CI enforces this the same way, via `cargo fmt -- --check` on the nightly toolchain.

## License

`gitkeep` is licensed under the [MIT License](LICENSE).
