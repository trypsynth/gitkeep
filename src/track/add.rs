use std::{
	collections::{HashMap, hash_map::Entry},
	time::Duration,
};

use anyhow::{Result, bail};
use tokio::time;

use crate::{
	config::{AccountOptions, Config, HostConfig, TrackedAccount},
	forge::{self, Forge, ForgeKind, Gitolite, Resolved, Target},
	utils::confirm,
};

/// One thing `add` recorded, by key. `add` returns them in the order they were given, so the
/// caller can sync them right away.
#[derive(Debug, PartialEq, Eq)]
pub enum AddedItem {
	Account(String),
	/// A tracked account that had a previously removed repo added back.
	Restored(String),
	Pin(String),
}

/// Adds accounts and repos from any forge. Each target is a GitHub name (`owner` or
/// `owner/repo`), a host-qualified name (`host/path`), a URL, or an SSH alias and path
/// (`alias:path`). The first time a host is seen, its forge kind is detected and recorded.
pub async fn add(targets: &[String], opts: AccountOptions) -> Result<Vec<AddedItem>> {
	let mut config = Config::load()?;
	let mut changed = false;
	let mut forges: HashMap<Option<String>, Forge> = HashMap::new();
	let mut resolved = Vec::with_capacity(targets.len());
	for arg in targets {
		let mut target = config.target(arg);
		changed |= register_host(&mut config, &mut target).await?;
		let forge = match forges.entry(target.host.clone()) {
			Entry::Occupied(e) => e.into_mut(),
			Entry::Vacant(e) => e.insert(config.forge(target.host.as_deref())?),
		};
		let item = forge.resolve(&target.path).await?;
		if (opts.stars || opts.gists) && target.host.is_some() && matches!(item, Resolved::Account(_)) {
			bail!("Starred repos and gists can only be archived for GitHub accounts, and {} isn't one.", target.key());
		}
		resolved.push((target.host, item));
	}
	let (added, recorded) = record(&mut config, resolved, opts);
	if changed || recorded {
		config.save()?;
	}
	Ok(added)
}

/// Records resolved targets in the config. Returns what was added and whether the config changed.
fn record(
	config: &mut Config,
	resolved: Vec<(Option<String>, Resolved)>,
	opts: AccountOptions,
) -> (Vec<AddedItem>, bool) {
	let mut changed = false;
	let mut added = Vec::new();
	for (host, item) in resolved {
		match item {
			Resolved::Account(name) => {
				changed |= config.add_account(host.as_deref(), &name, opts);
				// An account tracked before may include forks even if this command didn't ask for them.
				let forks = config.track.iter().any(|u| u.host == host && u.name == name && u.forks);
				let tracked = TrackedAccount { host, ..TrackedAccount::with_options(&name, forks, opts.frozen) };
				// A repo given earlier in the same command is dropped here too, so it isn't synced twice.
				for pin in config.remove_pins_covered(&tracked) {
					println!("{pin} removed (now covered by {}).", tracked.display_name());
					added.retain(|i| !matches!(i, AddedItem::Pin(p) if *p == pin));
					changed = true;
				}
				added.push(AddedItem::Account(tracked.display_name()));
			}
			Resolved::Repo(repo) => {
				let key = repo.full_name;
				// A fork of an account that leaves forks out needs a pin of its own.
				let owner = config.track.iter().find(|u| u.covers(&key) && (u.forks || !repo.fork));
				if let Some(owner) = owner.map(TrackedAccount::display_name) {
					if let Some(restored) = config.include_repo(&key) {
						println!("Now tracking {restored} again.");
						changed = true;
						let owner = AddedItem::Restored(owner);
						if !added.contains(&owner) {
							added.push(owner);
						}
					} else {
						println!("{owner} is already fully tracked; {key} will be synced automatically.");
					}
				} else if let Some(pin) = config.pinned.iter_mut().find(|p| p.full_name.eq_ignore_ascii_case(&key)) {
					if opts.wikis && !pin.wikis {
						pin.wikis = true;
						println!("Wikis enabled for {key}.");
						changed = true;
						added.push(AddedItem::Pin(pin.full_name.clone()));
					} else {
						println!("Already tracking {key}.");
					}
				} else {
					// A leftover exclusion for an account that's no longer tracked means nothing; drop it.
					config.include_repo(&key);
					config.pin_repo_with_options(&key, repo.id, opts.submodules);
					if let Some(pin) = config.pinned.iter_mut().find(|p| p.full_name == key) {
						pin.wikis = opts.wikis;
						pin.fork = repo.fork;
					}
					println!("Now tracking {key}.");
					added.push(AddedItem::Pin(key));
					changed = true;
				}
			}
		}
	}
	(added, changed)
}

/// Records which forge `target`'s host runs the first time something is added from it, and points
/// an `alias:path` target at the host its alias connects to. Returns `true` if the config changed.
async fn register_host(config: &mut Config, target: &mut Target) -> Result<bool> {
	let Some(host) = target.host.clone().filter(|h| !config.hosts.contains_key(h)) else { return Ok(false) };
	if let Some(alias) = target.ssh_alias.clone() {
		let host = forge::ssh_hostname(&alias).await?;
		if host == "github.com" {
			*target = Target { host: None, path: target.path.clone(), ssh_alias: None };
			return Ok(false);
		}
		target.host = Some(host.clone());
		if let Some(entry) = config.hosts.get_mut(&host) {
			// Already added another way; remember the alias so it can name things from now on.
			let new_alias = entry.ssh_alias.is_none() && alias != host;
			if new_alias {
				entry.ssh_alias = Some(alias);
			}
			return Ok(new_alias);
		}
		if Gitolite::detect(&alias).await {
			let ssh_alias = (alias != host).then_some(alias);
			config.hosts.insert(host, HostConfig { kind: ForgeKind::Gitolite, token: None, use_ssh: None, ssh_alias });
			return Ok(true);
		}
		// A forge's API still lists its repos, so it's cloned over SSH from the URLs the API gives,
		// as an SSH target asks. A host reached only over SSH may have no HTTPS at all, or one that
		// never answers, so a failed or slow probe means plain git rather than an error.
		let probe = time::timeout(Duration::from_secs(10), forge::detect(&host)).await;
		if let Ok(Ok(kind @ (ForgeKind::GitLab | ForgeKind::Forgejo))) = probe {
			let use_ssh = (!config.use_ssh).then_some(true);
			let ssh_alias = (alias != host).then_some(alias);
			config.hosts.insert(host, HostConfig { kind, token: None, use_ssh, ssh_alias });
			return Ok(true);
		}
		// A plain git host is cloned over SSH only because it has an alias, so it always keeps one.
		config
			.hosts
			.insert(host, HostConfig { kind: ForgeKind::Git, token: None, use_ssh: None, ssh_alias: Some(alias) });
		return Ok(true);
	}
	let kind = forge::detect(&host).await?;
	// Scripts get the global setting, since `confirm` answers with its default without a terminal.
	// An answer that matches the global setting isn't stored, so the host keeps following it if it
	// changes. A plain git host only has the URL it was added with, so there's nothing to choose.
	let use_ssh = if kind == ForgeKind::Git {
		None
	} else {
		Some(confirm(&format!("Use SSH clone URLs for {host}?"), config.use_ssh)?).filter(|&ssh| ssh != config.use_ssh)
	};
	config.hosts.insert(host, HostConfig { kind, token: None, use_ssh, ssh_alias: None });
	Ok(true)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::forge::RemoteRepo;

	fn repo(name: &str, fork: bool) -> (Option<String>, Resolved) {
		let repo = RemoteRepo {
			full_name: name.into(),
			rel_dir: name.into(),
			id: None,
			pushed_at: None,
			fork,
			has_wiki: false,
			clone_url: None,
			ssh_url: None,
		};
		(None, Resolved::Repo(repo))
	}

	fn account(name: &str) -> (Option<String>, Resolved) {
		(None, Resolved::Account(name.into()))
	}

	#[test]
	fn a_fork_of_an_account_tracked_without_forks_is_pinned() {
		let mut config = Config::default();
		config.add_account(None, "alice", AccountOptions::default());
		config.exclude_repo("alice/fork");
		let targets = vec![repo("alice/fork", true), repo("alice/own", false)];
		let (added, _) = record(&mut config, targets, AccountOptions::default());
		assert_eq!(added, [AddedItem::Pin("alice/fork".into())]);
		assert!(config.is_pinned("alice/fork") && !config.is_excluded("alice/fork"));
	}

	#[test]
	fn tracking_an_account_keeps_pinned_forks_until_it_includes_forks() {
		let mut config = Config::default();
		let targets = vec![repo("alice/fork", true), repo("alice/own", false), account("alice")];
		record(&mut config, targets, AccountOptions::default());
		assert!(config.is_pinned("alice/fork") && !config.is_pinned("alice/own"));
		record(&mut config, vec![account("alice")], AccountOptions { forks: true, ..AccountOptions::default() });
		assert!(config.pinned.is_empty());
	}
}
