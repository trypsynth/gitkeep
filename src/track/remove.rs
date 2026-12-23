use std::{
	fs,
	path::{Component, Path, PathBuf},
};

use anyhow::Result;

use crate::{
	config::{Config, TrackedAccount},
	forge::{Target, archive_path, split_host},
	utils::{Answer, confirm_each},
};

/// Whether to delete local archives, asked per archive until `-d`, `-y` or an "all" answer says
/// to delete the rest without asking.
struct Deletion {
	always: bool,
}

impl Deletion {
	fn ask(&mut self, message: &str) -> Result<bool> {
		if self.always {
			return Ok(true);
		}
		let answer = confirm_each(message)?;
		self.always = answer == Answer::All;
		Ok(answer != Answer::No)
	}
}

/// Stops tracking accounts or repos on any forge, offering to delete their local copies.
pub async fn remove(targets: &[String], delete_dir: bool, yes: bool) -> Result<()> {
	let mut config = Config::load()?;
	let archive_root = config.archive_dir()?;
	let mut changed = false;
	let mut deletion = Deletion { always: delete_dir || yes };
	let mut result = Ok(());
	for arg in targets {
		let target = config.target(arg);
		match remove_one(&mut config, &archive_root, &target, &mut deletion).await {
			Ok(c) => changed |= c,
			// Interrupting a prompt lands here too. What's been removed so far may be deleted already.
			Err(e) => {
				changed = true;
				result = Err(e);
				break;
			}
		}
	}
	if changed {
		config.save()?;
	}
	result
}

/// Removes one target: a tracked account, a pinned repo, or a single repo under a tracked account
/// (which is excluded from syncs). Returns `true` if the config changed.
async fn remove_one(
	config: &mut Config,
	archive_root: &Path,
	target: &Target,
	deletion: &mut Deletion,
) -> Result<bool> {
	let key = target.key();
	if !stays_in_archive(&key) {
		println!("'{key}' isn't an account or repo name.");
		return Ok(false);
	}
	let host = target.host.as_deref();
	let account = config.track.iter().find(|u| u.host.as_deref() == host && u.name.eq_ignore_ascii_case(&target.path));
	if let Some(account) = account.cloned() {
		config.remove_account(host, &account.name);
		config.remove_exclusions_covered(&account);
		for repo in config.remove_pins_covered(&TrackedAccount { forks: true, ..account.clone() }) {
			println!("No longer tracking {repo}.");
		}
		let name = account.display_name();
		let dir = archive_path(archive_root, &name);
		if dir.exists() && deletion.ask(&format!("Delete local archive for {name}?"))? {
			delete_archive_dir(archive_root, &dir)?;
		}
		return Ok(true);
	}
	if let Some(pin) = config.unpin_repo(&key) {
		println!("No longer tracking {pin}.");
		delete_pinned_dir(archive_root, &pin, deletion)?;
		return Ok(true);
	}
	if let Some(owner) = config.track.iter().find(|u| u.covers(&key)).cloned() {
		return exclude_repo(config, archive_root, &owner, target, deletion).await;
	}
	if let Some((reason, fix)) = archived_through_account(config, &key).await? {
		println!(
			"{key} {reason}, so removing it here wouldn't stop the next sync cloning it again. {fix} on GitHub to stop archiving it; 'gitkeep prune' then deletes the local copy."
		);
		return Ok(false);
	}
	remove_untracked(config, archive_root, &key, target, deletion)
}

/// Whether every part of `key` names a folder, unlike `..`, which would point outside the archive.
fn stays_in_archive(key: &str) -> bool {
	key.split('/').all(|part| {
		let mut components = Path::new(part).components();
		matches!((components.next(), components.next()), (Some(Component::Normal(_)), None))
	})
}

/// Why `key` is archived even though it isn't tracked itself, and what stops that: it's a gist of
/// an account tracked with `--gists`, or a repo that an account tracked with `--stars` starred.
/// Starred repos are looked up on GitHub, since only it knows what's starred.
async fn archived_through_account(config: &Config, key: &str) -> Result<Option<(String, &'static str)>> {
	if let Some((owner, _)) = key.strip_prefix("gist.github.com/").and_then(|rest| rest.split_once('/')) {
		let account = config.track.iter().find(|u| u.gists && u.host.is_none() && u.name.eq_ignore_ascii_case(owner));
		return Ok(account.map(|u| (format!("is one of {}'s gists", u.name), "Delete the gist")));
	}
	let stargazers: Vec<&TrackedAccount> = config.track.iter().filter(|u| u.stars && u.host.is_none()).collect();
	if stargazers.is_empty() || split_host(key).is_some() || !key.contains('/') {
		return Ok(None);
	}
	let forge = config.forge(None)?;
	for account in stargazers {
		if forge.starred(&account.name).await?.iter().any(|r| r.full_name.eq_ignore_ascii_case(key)) {
			return Ok(Some((format!("is archived because {} starred it", account.name), "Unstar it")));
		}
	}
	Ok(None)
}

/// Splits a key into the archive directory that holds it and its last path segment.
fn parent_and_name<'a>(archive_root: &Path, key: &'a str) -> (PathBuf, &'a str) {
	key.rsplit_once('/')
		.map_or_else(|| (archive_root.to_path_buf(), key), |(parent, name)| (archive_path(archive_root, parent), name))
}

/// Handles a target that isn't tracked itself: it may still have individually pinned repos under
/// it, or a leftover local archive from before it was removed.
fn remove_untracked(
	config: &mut Config,
	archive_root: &Path,
	key: &str,
	target: &Target,
	deletion: &mut Deletion,
) -> Result<bool> {
	if target.path.is_empty() && config.track.iter().any(|u| u.host == target.host) {
		println!("Accounts on {key} are still tracked, so its archive is left alone. Remove them by name first.");
		return Ok(false);
	}
	let as_account =
		TrackedAccount { host: target.host.clone(), ..TrackedAccount::with_options(&target.path, true, false) };
	if !config.pinned.iter().any(|p| as_account.covers(&p.full_name)) {
		let (parent, name) = parent_and_name(archive_root, key);
		match find_dir_ignoring_case(&parent, name)? {
			Some(dir) => {
				println!("'{key}' is not tracked, but a local archive exists at {}.", dir.display());
				if deletion.ask("Delete it?")? {
					delete_archive_dir(archive_root, &dir)?;
				}
			}
			None => println!("Not tracking '{key}'."),
		}
		return Ok(false);
	}
	for repo in config.remove_pins_covered(&as_account) {
		println!("No longer tracking {repo}.");
		delete_pinned_dir(archive_root, &repo, deletion)?;
	}
	Ok(true)
}

fn delete_pinned_dir(archive_root: &Path, full_name: &str, deletion: &mut Deletion) -> Result<()> {
	let (parent, name) = parent_and_name(archive_root, full_name);
	let Some(dir) = find_dir_ignoring_case(&parent, name)? else { return Ok(()) };
	if deletion.ask(&format!("Delete local archive for {full_name}?"))? {
		delete_archive_dir(archive_root, &dir)?;
	}
	Ok(())
}

/// Removes a single repo under the fully tracked account `owner` by excluding it from syncs, then
/// offers to delete its local copy. Returns `true` if the config changed.
async fn exclude_repo(
	config: &mut Config,
	archive_root: &Path,
	owner: &TrackedAccount,
	target: &Target,
	deletion: &mut Deletion,
) -> Result<bool> {
	let key = target.key();
	let Some((parent, name)) = key.rsplit_once('/') else { return Ok(false) };
	let owner_key = owner.display_name();
	let parent = if parent.eq_ignore_ascii_case(&owner_key) { owner_key } else { parent.to_string() };
	let local_dir = find_dir_ignoring_case(&archive_path(archive_root, &parent), name)?;
	// Prefer names we already know over a forge lookup, so repos deleted upstream can still be removed.
	let full_name = if let Some(dir) = &local_dir {
		format!("{parent}/{}", dir.file_name().map_or_else(|| name.into(), |n| n.to_string_lossy()))
	} else if let Some(existing) = config.excluded.iter().find(|r| r.eq_ignore_ascii_case(&key)) {
		existing.clone()
	} else {
		let forge_name = target.host.as_deref().unwrap_or("GitHub");
		match config.forge(target.host.as_deref())?.repo(&target.path, None).await {
			Ok(Some(repo)) => repo.full_name,
			Ok(None) => {
				println!("'{key}' does not exist on {forge_name}.");
				return Ok(false);
			}
			Err(e) => {
				println!("Could not remove '{key}': {e:#}.");
				return Ok(false);
			}
		}
	};
	apply_exclusion(config, archive_root, &full_name, local_dir, deletion)
}

/// Records `full_name` as excluded and offers to delete its local copy. Returns `true` if the
/// config changed.
fn apply_exclusion(
	config: &mut Config,
	archive_root: &Path,
	full_name: &str,
	local_dir: Option<PathBuf>,
	deletion: &mut Deletion,
) -> Result<bool> {
	let changed = config.exclude_repo(full_name);
	if changed {
		println!("{full_name} will no longer be synced.");
	} else {
		println!("Already removed {full_name}.");
	}
	if let Some(dir) = local_dir
		&& deletion.ask(&format!("Delete local archive for {full_name}?"))?
	{
		delete_archive_dir(archive_root, &dir)?;
	}
	Ok(changed)
}

/// Deletes `dir`, then any parent directories under `archive_root` that this leaves empty (such
/// as the owner, or a GitLab group and host, of the last repo archived under them).
fn delete_archive_dir(archive_root: &Path, dir: &Path) -> Result<()> {
	println!("Deleting {}...", dir.display());
	fs::remove_dir_all(dir)?;
	// `remove_dir` only succeeds on an empty directory, so the walk stops at the first one that isn't.
	for parent in dir.ancestors().skip(1).take_while(|p| p.starts_with(archive_root) && *p != archive_root) {
		if fs::remove_dir(parent).is_err() {
			break;
		}
	}
	Ok(())
}

/// Finds the directory under `parent` named `name`, ignoring case: forge names aren't
/// case-sensitive, but most filesystems are.
fn find_dir_ignoring_case(parent: &Path, name: &str) -> Result<Option<PathBuf>> {
	if !parent.is_dir() {
		return Ok(None);
	}
	// Scan instead of checking `parent.join(name)` directly: on case-insensitive filesystems that
	// would succeed with the caller's casing rather than the directory's real name.
	let mut fallback = None;
	for entry in fs::read_dir(parent)? {
		let entry = entry?;
		if !entry.file_type()?.is_dir() {
			continue;
		}
		let file_name = entry.file_name();
		let file_name = file_name.to_string_lossy();
		if file_name == name {
			return Ok(Some(entry.path()));
		}
		if fallback.is_none() && file_name.eq_ignore_ascii_case(name) {
			fallback = Some(entry.path());
		}
	}
	Ok(fallback)
}

#[cfg(test)]
mod tests {
	use std::{
		env, process,
		sync::atomic::{AtomicU32, Ordering},
	};

	use super::*;
	use crate::config::AccountOptions;

	/// Creates a fresh, empty scratch directory under the system temp dir for a single test.
	fn temp_dir() -> PathBuf {
		static COUNTER: AtomicU32 = AtomicU32::new(0);
		let n = COUNTER.fetch_add(1, Ordering::Relaxed);
		let dir = env::temp_dir().join(format!("gitkeep-track-test-{}-{n}", process::id()));
		fs::create_dir_all(&dir).unwrap();
		dir
	}

	fn gitlab_account(name: &str) -> TrackedAccount {
		TrackedAccount {
			host: Some("gitlab.example.com".to_string()),
			..TrackedAccount::with_options(name, false, false)
		}
	}

	/// Removes `target`, deleting any local archive, since prompts can't be answered in tests.
	async fn remove(config: &mut Config, root: &Path, target: &str) -> bool {
		remove_one(config, root, &Target::parse(target), &mut Deletion { always: true }).await.unwrap()
	}

	#[tokio::test]
	async fn removing_a_host_with_tracked_accounts_on_it_keeps_its_archive() {
		let root = temp_dir();
		let group = root.join("gitlab.example.com").join("grp").join("proj");
		fs::create_dir_all(&group).unwrap();
		let mut config = Config::default();
		config.track.push(gitlab_account("grp"));
		assert!(!remove(&mut config, &root, "gitlab.example.com").await);
		let kept = group.exists();
		fs::remove_dir_all(&root).unwrap();
		assert!(kept && config.track.len() == 1);
	}

	#[tokio::test]
	async fn removing_a_gist_of_an_account_tracked_with_gists_keeps_it() {
		let root = temp_dir();
		let gist = root.join("gist.github.com").join("alice").join("abc123");
		fs::create_dir_all(&gist).unwrap();
		let mut config = Config::default();
		config.add_account(None, "Alice", AccountOptions { gists: true, ..AccountOptions::default() });
		assert!(!remove(&mut config, &root, "gist.github.com/alice/abc123").await);
		let kept = gist.exists();
		fs::remove_dir_all(&root).unwrap();
		assert!(kept, "the next sync would only clone it again");
	}

	#[tokio::test]
	async fn remove_excludes_repo_using_local_casing_and_deletes() {
		let root = temp_dir();
		fs::create_dir_all(root.join("Alice").join("BigRepo")).unwrap();
		let mut config = Config::default();
		config.add_account(None, "Alice", AccountOptions::default());
		assert!(remove(&mut config, &root, "alice/bigrepo").await);
		assert!(config.excluded.contains("Alice/BigRepo"));
		assert_eq!(config.track.len(), 1, "the account itself stays tracked");
		assert!(!root.join("Alice").join("BigRepo").exists());
		fs::remove_dir_all(&root).unwrap();
	}

	#[tokio::test]
	async fn remove_already_excluded_repo_is_unchanged() {
		let root = temp_dir();
		let mut config = Config::default();
		config.add_account(None, "alice", AccountOptions::default());
		config.exclude_repo("alice/big");
		assert!(!remove(&mut config, &root, "alice/big").await);
		assert_eq!(config.excluded.len(), 1);
		fs::remove_dir_all(&root).unwrap();
	}

	#[tokio::test]
	async fn remove_excludes_gitlab_project_under_tracked_group() {
		let root = temp_dir();
		let project_dir = root.join("gitlab.example.com").join("grp").join("sub").join("big");
		fs::create_dir_all(&project_dir).unwrap();
		let mut config = Config::default();
		config.track.push(gitlab_account("grp"));
		assert!(remove(&mut config, &root, "https://gitlab.example.com/grp/sub/big").await);
		assert!(config.is_excluded("gitlab.example.com/grp/sub/big"));
		assert_eq!(config.track.len(), 1, "the group itself stays tracked");
		assert!(!project_dir.exists());
		fs::remove_dir_all(&root).unwrap();
	}

	#[tokio::test]
	async fn remove_gitlab_group_clears_its_exclusions_only() {
		let root = temp_dir();
		let mut config = Config::default();
		config.track.push(gitlab_account("grp"));
		config.exclude_repo("gitlab.example.com/grp/big");
		config.exclude_repo("gitlab.example.com/other/big");
		config.exclude_repo("alice/big");
		assert!(remove(&mut config, &root, "gitlab.example.com/grp").await);
		assert!(config.track.is_empty());
		assert!(!config.is_excluded("gitlab.example.com/grp/big"));
		assert!(config.is_excluded("gitlab.example.com/other/big"));
		assert!(config.is_excluded("alice/big"));
		fs::remove_dir_all(&root).unwrap();
	}

	#[tokio::test]
	async fn remove_github_account_leaves_same_name_on_other_hosts() {
		let root = temp_dir();
		let mut config = Config::default();
		config.add_account(None, "alice", AccountOptions::default());
		config.track.push(gitlab_account("alice"));
		assert!(remove(&mut config, &root, "alice").await);
		assert_eq!(config.track.len(), 1);
		assert_eq!(config.track[0].host.as_deref(), Some("gitlab.example.com"));
		fs::remove_dir_all(&root).unwrap();
	}

	#[tokio::test]
	async fn remove_ignores_repo_of_untracked_owner() {
		let root = temp_dir();
		let mut config = Config::default();
		assert!(!remove(&mut config, &root, "bob/repo").await);
		assert!(config.excluded.is_empty());
		fs::remove_dir_all(&root).unwrap();
	}

	#[tokio::test]
	async fn remove_unpins_pinned_repo_instead_of_excluding() {
		let root = temp_dir();
		let mut config = Config::default();
		config.pin_repo_with_options("bob/repo", None, None);
		assert!(remove(&mut config, &root, "Bob/Repo").await);
		assert!(!config.is_pinned("bob/repo"));
		assert!(config.excluded.is_empty());
		fs::remove_dir_all(&root).unwrap();
	}

	#[tokio::test]
	async fn remove_pinned_repo_deletes_local_copy_and_empty_owner_dir() {
		let root = temp_dir();
		fs::create_dir_all(root.join("rust-lang/mdBook")).unwrap();
		let mut config = Config::default();
		config.pin_repo_with_options("rust-lang/mdBook", None, None);
		assert!(remove(&mut config, &root, "rust-lang/mdbook").await);
		assert!(!root.join("rust-lang").exists());
		fs::remove_dir_all(&root).unwrap();
	}

	#[tokio::test]
	async fn remove_nested_gitlab_pin_cleans_up_empty_group_and_host_dirs() {
		let root = temp_dir();
		fs::create_dir_all(root.join("gitlab.example.com/grp/sub/proj")).unwrap();
		fs::create_dir_all(root.join("alice")).unwrap();
		let mut config = Config::default();
		config.pin_repo_with_options("gitlab.example.com/grp/sub/proj", None, None);
		assert!(remove(&mut config, &root, "gitlab.example.com/grp/sub/proj").await);
		assert!(!root.join("gitlab.example.com").exists());
		assert!(root.join("alice").exists());
		fs::remove_dir_all(&root).unwrap();
	}

	#[tokio::test]
	async fn remove_untracked_owner_drops_its_pins() {
		let root = temp_dir();
		let mut config = Config::default();
		config.pin_repo_with_options("gitlab.example.com/grp/a", None, None);
		config.pin_repo_with_options("gitlab.example.com/other/b", None, None);
		assert!(remove(&mut config, &root, "gitlab.example.com/grp").await);
		assert!(!config.is_pinned("gitlab.example.com/grp/a"));
		assert!(config.is_pinned("gitlab.example.com/other/b"));
		fs::remove_dir_all(&root).unwrap();
	}

	#[test]
	fn find_dir_ignoring_case_matches_exact_case() {
		let root = temp_dir();
		fs::create_dir(root.join("alice")).unwrap();
		let found = find_dir_ignoring_case(&root, "alice").unwrap();
		assert_eq!(found, Some(root.join("alice")));
		fs::remove_dir_all(&root).unwrap();
	}

	#[test]
	fn find_dir_ignoring_case_matches_case_insensitively() {
		let root = temp_dir();
		fs::create_dir(root.join("Alice")).unwrap();
		let found = find_dir_ignoring_case(&root, "alice").unwrap();
		assert_eq!(found, Some(root.join("Alice")));
		fs::remove_dir_all(&root).unwrap();
	}

	#[test]
	fn find_dir_ignoring_case_none_when_missing() {
		let root = temp_dir();
		let found = find_dir_ignoring_case(&root, "alice").unwrap();
		assert_eq!(found, None);
		fs::remove_dir_all(&root).unwrap();
	}

	#[test]
	fn find_dir_ignoring_case_none_when_archive_root_missing() {
		let root = temp_dir().join("does-not-exist");
		let found = find_dir_ignoring_case(&root, "alice").unwrap();
		assert_eq!(found, None);
	}

	#[tokio::test]
	async fn remove_never_leaves_the_archive() {
		let root = temp_dir();
		let archive = root.join("archive");
		fs::create_dir_all(archive.join("alice")).unwrap();
		fs::create_dir_all(root.join("documents")).unwrap();
		let mut config = Config::default();
		config.add_account(None, "alice", AccountOptions::default());
		for target in
			["../documents", "..", "alice/../../documents", "alice/..", "https://host.example/../../documents"]
		{
			assert!(!remove(&mut config, &archive, target).await, "{target}");
		}
		let kept = root.join("documents").exists() && archive.join("alice").exists();
		fs::remove_dir_all(&root).unwrap();
		assert!(kept && config.excluded.is_empty());
	}

	#[tokio::test]
	async fn removing_an_account_drops_the_single_repos_under_it() {
		let root = temp_dir();
		let mut config = Config::default();
		config.add_account(None, "alice", AccountOptions::default());
		config.pin_repo_with_options("alice/fork", None, None);
		config.pin_repo_with_options("bob/repo", None, None);
		assert!(remove(&mut config, &root, "alice").await);
		fs::remove_dir_all(&root).unwrap();
		assert!(!config.is_pinned("alice/fork") && config.is_pinned("bob/repo"));
	}
}
