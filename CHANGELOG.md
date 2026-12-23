# Changelog

## Unreleased

- Fixed a temporary GitHub error letting a stranger's repo replace a single repo of yours whose old name they took over
- Failing to look up a single GitHub repo now says why, such as a rate limit
- Fixed force-pushed repos getting a merge commit, instead of a fresh clone, when your git config sets `pull.rebase = false`
- Fixed repos whose default branch was renamed failing to sync when git isn't in English
- Fixed a sync hanging forever when GitHub or another forge's API accepts a connection but never answers
- Failing to look up a GitHub account now says why, and requests that hit a rate limit wait it out, saying so, instead of failing after a few immediate retries

## 0.5.1

- Added `gitkeep --version` (`-V`)
- Fixed `gitkeep login` not cloning your repos after you chose to track your own account, even with cloning after adding turned on
- Fixed an archive directory like `~\gitkeep` on Windows creating a folder named `~` instead of using your home directory
- The Windows binaries are now built with MSVC, so their downloads are named `gitkeep-x86_64-pc-windows-msvc.exe` and `gitkeep-aarch64-pc-windows-msvc.exe`
- Fixed a repo whose commits were all deleted upstream replacing your copy with an empty one; the copy is now kept and reported. Repos that were always empty are no longer cloned again on every sync
- Fixed `gitkeep remove` accepting targets like `../Documents` and offering to delete folders outside the archive
- Fixed a GitLab group or user that was renamed, deleted or hidden from you being treated as empty, which made `gitkeep prune` offer to delete its whole archive
- Fixed gitkeep following a stranger who took over a tracked account's or repo's old name and replacing your copies with theirs
- Fixed `gitkeep prune` offering to delete the wiki of a single repo it couldn't find upstream, though it keeps the repo
- The config file, which holds your tokens, can now only be read by you on Linux and macOS. An existing one is fixed the next time gitkeep saves it
- Fixed a long sync undoing changes made to the config while it was cloning, such as by `gitkeep add` in another terminal
- Fixed repos you removed from a tracked account coming back after the account was renamed
- Fixed Ctrl+C or an error partway through `gitkeep remove` leaving everything it had already removed still tracked
- Fixed turning submodules on, such as with `gitkeep sync --submodules`, doing nothing for repos already cloned until their next push
- `gitkeep add` with a URL that only names a host, such as `https://gitlab.com`, now says to name an account or repo instead of failing with an SSH error
- Fixed `gitkeep login` tracking your GitHub account without asking when an account of the same name on another forge was tracked
- Fixed adding a single fork of an account tracked without `--forks` doing nothing, and starred forks being skipped when their owner is tracked without `--forks`

## 0.5.0

- `gitkeep remove` now accepts `a` at its delete prompt to delete that archive and every later one in the same command without asking again
- Added `gitkeep prune` to delete, after asking, the local copies of repos nothing tracked lists any more, such as ones deleted upstream or removed from a tracked account
- Added `gitkeep add --gists` to also archive a GitHub account's gists, including your own secret ones when logged in
- Added `gitkeep add --stars` to also archive the repos a GitHub account has starred
- `gitkeep size` (`du`) can measure one account, as in `gitkeep du someone`, and `--breakdown` then lists the size of each of its repos
- `--breakdown` now prints one `name: size` line per entry, without column padding or a blank line before the total
- Added `gitkeep add --wikis` to archive the wikis of an account's repos, or of single repos, beside each repo as `<repo>.wiki`
- Syncs now report repos that a tracked account no longer has upstream, such as deleted or newly private ones, once, and keep their local copies
- `gitkeep sync` (and the clone after `add`) now exits with an error when any repo fails, so scheduled runs can notice
- Added gitolite support: `gitkeep add myserver:` tracks every repo your key can read on the gitolite server behind an SSH alias, and `myserver:repo` tracks one. Archives go under the host the alias connects to, and the server can be named either way afterwards
- Single repos can now be added from any host git can clone from, such as cgit or a bare SSH server, even if it isn't a forge gitkeep knows
- SSH URLs like `git@github.com:owner/repo.git` are now accepted as targets, for GitHub, GitLab and Forgejo hosts as well as plain git ones

## 0.4.2

- Added `gitkeep freeze` and `gitkeep unfreeze` to stop or resume bulk syncs of a tracked account without removing and re-adding it
- Running `gitkeep add` on a frozen account no longer unfreezes it
- Re-cloning a repo (after a force-push or when it was recreated) now clones beside the old copy first, so a failed clone no longer leaves you with neither
- Yes/no prompts now take their default answer when there's no terminal, such as in a script, instead of failing with "Could not enable raw mode"
- git no longer stops a sync to ask for a username or password; a repo it can't fetch without one is reported as failed
- Fixed repos removed under a very old version coming back: moving them into the config didn't save it unless something else changed in the same sync

## 0.4.1

- Fixed `gitkeep add` and `gitkeep sync` listing and syncing accounts before repos instead of in the order you gave them
- Pinned repos and small accounts are now cloned and pulled in parallel too. Before, only repos under the same account ran at once, so a sync of many pins ran one repo at a time
- Syncing several GitHub users with a token now fetches the list of repos the token can see once instead of once per user, which saves a lot of API requests
- The config and sync state files are now replaced in one step when saved, so a crash or a full disk can no longer leave them truncated
- A sync state file that can't be read is now moved aside with a warning instead of being silently overwritten
- Removed repos are now saved to the config in sorted order, so saving no longer reshuffles them

## 0.4.0

- Added a per-host SSH setting. The first time you add something from a new host, gitkeep asks whether to clone from it over SSH; set `use_ssh` under that host in the config to change it later
- Fixed a repo with no clone URL of the chosen kind being silently skipped. It's now reported as a failure
- `gitkeep size` now shows just the total by default. Pass `--breakdown` to also list each account's size.
- Repos are now cloned and pulled, and account listings fetched, several at a time (one per CPU thread, between 4 and 16), which makes big syncs several times faster. Change it with `gitkeep sync -j <N>` or `jobs = <N>` in the config

## 0.3.1

- A relative archive directory in the config is now relative to your home directory instead of wherever gitkeep is run from
- Fixed `gitkeep remove user/repo` not offering to delete the local copy of an individually tracked repo
- Fixed the unauthenticated mode warning being printed more than once per command
- `gitkeep add` now prints one combined summary when adding accounts and individual repos together
- `gitkeep remove <owner>` no longer asks before untracking the repos you track individually under it, only before deleting them
- `gitkeep remove` now also removes the owner, group, and host directories that deleting the last repo under them leaves empty

## 0.3.0

- A failed clone or pull now shows git's own error message
- `add` and `remove` now accept `user/a,b,c` to name several repos from one owner
- Added Forgejo support, which also covers Gitea and Codeberg. Repos are added by URL, the same way as GitLab
- Added GitLab support: `gitkeep add <url>` tracks a group (including subgroups), users, or single projects on any GitLab instance. GitLab archives live under `<host>/<namespace>/<project>`; `remove`, `sync`, and `list` accept the host-qualified `host/namespace/project` form or the full URL
- Added per-host tokens in the config for accessing private GitLab and Forgejo repos
- Fixed an archive directory starting with `~` being created as a folder literally named `~` in the current directory instead of under your home directory
- `gitkeep init` now saves a relative archive directory as an absolute path, so the archive no longer depends on where gitkeep is run from
- `gitkeep sync <targets>` now syncs only the named accounts and repos, including frozen ones
- Removed `gitkeep skip`, `unskip`, and `prune`. Run `gitkeep remove user/repo` to leave a repo under a tracked account out of future syncs (with `--delete` to also delete its local copy), and `gitkeep add user/repo` to bring it back. Existing skipped repos carry over automatically

## 0.2.1

- Added `gitkeep size` to show archive disk usage
- `gitkeep login` now asks before tracking your own account
- `gitkeep remove` now offers to delete leftover archive directories for users you no longer track
- Cleaned up directories for users you only tracked individual repos from after removing their whole archive
- Fixed leftover archive directories being shown with the wrong casing on case-insensitive filesystems
- Removed the "Resolved x to y" message when adding users
- Updated dependencies

## 0.2.0

- A repo whose local checkout no longer matches what's on GitHub (deleted and recreated under the same name) is now automatically re-cloned instead of left stale
- Added a `--delete` flag to `gitkeep skip`
- Added a `-y, --yes` flag to `gitkeep remove` to skip confirmation prompts
- Added a configurable default for `--no-sync`
- Added `gitkeep prune` to delete local copies of all skipped repos
- Added per-account and per-sync submodule support, plus a configurable global default
- Added support for pinning individual repos with `gitkeep add user/repo`
- Fixed the delete prompt being skipped when a username's case differs from its directory name
- Improved removing a user when only individually pinned repos are tracked for them
- Made `gitkeep list` filter out deleted repos
- Tracked accounts and repos now store their stable GitHub IDs, so renamed users and repos are resolved correctly

## 0.1.0

Initial release
