use std::{
	collections::HashSet,
	fs,
	path::{Path, PathBuf},
	sync::{
		OnceLock,
		atomic::{AtomicUsize, Ordering},
	},
	thread,
};

use chrono::{DateTime, Utc};

use super::{
	SyncContext, SyncState, Verbosity,
	git::{PullOutcome, git_clone, git_head, git_pull, has_new_submodules, update_submodules},
};
use crate::{
	config::Config,
	forge::{RemoteRepo, wiki_url},
};

/// A clone or pull that a repo needs, decided before any git command runs.
struct Job {
	full_name: String,
	id: Option<u64>,
	pushed_at: Option<DateTime<Utc>>,
	url: String,
	repo_dir: PathBuf,
	kind: JobKind,
	submodules: bool,
	/// A repo's wiki, which forges may report as turned on without it having any pages.
	wiki: bool,
}

enum JobKind {
	Clone,
	Pull,
	/// The local checkout belongs to a different repo now, so start over.
	Reclone,
}

/// What running a job did. A submodule failure doesn't fail the repo, so it rides along as a warning.
enum Outcome {
	Cloned {
		warning: Option<String>,
	},
	Updated {
		warning: Option<String>,
	},
	UpToDate {
		warning: Option<String>,
	},
	/// A wiki that couldn't be cloned, which almost always means it has no pages yet.
	NoWiki,
	Failed(String),
}

/// What to sync of one account's or pin's repos besides the repos themselves.
#[derive(Clone, Copy, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct Wanted {
	pub forks: bool,
	pub wikis: bool,
	pub submodules: bool,
}

/// Every clone and pull a sync needs, gathered across all its accounts and pins so they share one
/// pool of workers. Deciding what each repo needs and recording the results both happen in order,
/// so only the git work itself runs in parallel.
#[derive(Default)]
pub struct Plan {
	jobs: Vec<Job>,
	/// Archive paths already planned, so a repo listed by two tracked accounts (a GitLab group and
	/// one of its subgroups) isn't cloned twice at once.
	planned: HashSet<String>,
	/// Archive paths, relative to the archive, of every repo and wiki the sync wants to keep, whether
	/// or not it needs a clone or pull this time.
	kept: HashSet<String>,
}

impl Plan {
	pub fn add(
		&mut self,
		repos: Vec<RemoteRepo>,
		wanted: Wanted,
		ctx: SyncContext<'_>,
		config: &Config,
		sync_state: &mut SyncState<'_>,
	) {
		for repo in repos {
			if self.planned.contains(&repo.rel_dir) {
				continue;
			}
			let full_name = repo.full_name.as_str();
			if config.is_excluded(full_name) {
				sync_state.totals.excluded += 1;
				continue;
			}
			if repo.fork && !wanted.forks {
				// A fork archived by a one-off `sync --forks` is still the account's, so prune leaves it.
				if ctx.opts.pruning {
					self.kept.insert(repo.rel_dir.clone());
				}
				sync_state.totals.excluded += 1;
				continue;
			}
			// Only now, since a fork skipped for its owner may still be wanted as a pin or a starred repo.
			self.planned.insert(repo.rel_dir.clone());
			self.kept.insert(repo.rel_dir.clone());
			let use_ssh = config.use_ssh_for(full_name);
			let Some(url) = repo.clone_url(use_ssh) else {
				let (missing, other) = if use_ssh { ("SSH", "HTTPS") } else { ("HTTPS", "SSH") };
				eprintln!(
					"  Could not sync {full_name}: the forge gave no {missing} clone URL for it. Setting use_ssh in the config to use {other} instead may work."
				);
				sync_state.totals.failed += 1;
				continue;
			};
			let mut repo_dir = ctx.archive_dir.to_path_buf();
			repo_dir.extend(repo.rel_dir.split('/'));
			// Wiki edits don't move the repo's push time, so the wiki is planned even when the repo
			// itself is skipped as unchanged.
			if wanted.wikis && repo.has_wiki {
				self.kept.insert(format!("{}.wiki", repo.rel_dir));
				self.add_wiki(full_name, &url, &repo_dir, ctx);
			}
			let already_cloned = repo_dir.exists();
			if (already_cloned && ctx.opts.new_only) || (!already_cloned && ctx.opts.pull_only) {
				sync_state.totals.excluded += 1;
				continue;
			}
			let kind = if already_cloned {
				let stored = sync_state.state.repos.get(full_name);
				if stored.and_then(|s| s.id).zip(repo.id).is_some_and(|(stored_id, id)| stored_id != id) {
					JobKind::Reclone
				} else if should_skip_pull(repo.pushed_at, stored.and_then(|s| s.pushed_at))
					&& !(wanted.submodules && has_new_submodules(&repo_dir))
				{
					sync_state.totals.pulled_up_to_date += 1;
					continue;
				} else {
					JobKind::Pull
				}
			} else {
				JobKind::Clone
			};
			self.jobs.push(Job {
				full_name: repo.full_name,
				id: repo.id,
				pushed_at: repo.pushed_at,
				url,
				repo_dir,
				kind,
				submodules: wanted.submodules,
				wiki: false,
			});
		}
	}

	/// Plans the clone or pull of the wiki of the repo at `repo_dir`, which sits beside it as
	/// `<repo>.wiki`.
	fn add_wiki(&mut self, full_name: &str, url: &str, repo_dir: &Path, ctx: SyncContext<'_>) {
		let mut name = repo_dir.file_name().unwrap_or_default().to_owned();
		name.push(".wiki");
		let wiki_dir = repo_dir.with_file_name(name);
		let exists = wiki_dir.exists();
		if (exists && ctx.opts.new_only) || (!exists && ctx.opts.pull_only) {
			return;
		}
		self.jobs.push(Job {
			full_name: format!("{full_name}.wiki"),
			id: None,
			pushed_at: None,
			url: wiki_url(url),
			repo_dir: wiki_dir,
			kind: if exists { JobKind::Pull } else { JobKind::Clone },
			submodules: false,
			wiki: true,
		});
	}

	/// Keeps the repo at `rel_dir` without planning anything for it.
	pub fn keep(&mut self, rel_dir: &str) {
		self.kept.insert(rel_dir.to_string());
	}

	pub fn into_kept(self) -> HashSet<String> {
		self.kept
	}

	/// Runs every planned job, up to `ctx.jobs` at once, then records the results in plan order.
	pub fn run(self, ctx: SyncContext<'_>, sync_state: &mut SyncState<'_>) {
		let outcomes = run_jobs(&self.jobs, ctx.jobs, ctx.verbosity);
		for (job, outcome) in self.jobs.iter().zip(outcomes) {
			record(job, outcome, ctx.verbosity, sync_state);
		}
	}
}

/// Runs every job on a pool of `workers` threads, returning their outcomes in job order.
fn run_jobs(jobs: &[Job], workers: usize, verbosity: Verbosity) -> Vec<Outcome> {
	let next = AtomicUsize::new(0);
	let outcomes: Vec<OnceLock<Outcome>> = jobs.iter().map(|_| OnceLock::new()).collect();
	thread::scope(|scope| {
		for _ in 0..workers.clamp(1, jobs.len().max(1)) {
			scope.spawn(|| {
				loop {
					let i = next.fetch_add(1, Ordering::Relaxed);
					let Some(job) = jobs.get(i) else { break };
					let _ = outcomes[i].set(run_job(job, verbosity));
				}
			});
		}
	});
	outcomes.into_iter().map(|o| o.into_inner().expect("every job runs")).collect()
}

fn run_job(job: &Job, verbosity: Verbosity) -> Outcome {
	match job.kind {
		JobKind::Clone => {
			if verbosity == Verbosity::Verbose {
				println!("Cloning {}...", job.full_name);
			}
			clone(job, verbosity)
		}
		JobKind::Reclone => {
			if verbosity != Verbosity::Quiet {
				println!("  {} was recreated as a different repository, re-cloning...", job.full_name);
			}
			reclone(job, verbosity)
		}
		JobKind::Pull => {
			if verbosity == Verbosity::Verbose {
				println!("Pulling {}...", job.full_name);
			}
			match git_pull(&job.repo_dir, verbosity) {
				PullOutcome::Updated => Outcome::Updated { warning: submodules(job, verbosity, "update") },
				PullOutcome::UpToDate => Outcome::UpToDate {
					warning: has_new_submodules(&job.repo_dir).then(|| submodules(job, verbosity, "clone")).flatten(),
				},
				PullOutcome::Fatal => {
					if verbosity == Verbosity::Verbose {
						println!("  Pull failed for {}, re-cloning...", job.full_name);
					}
					reclone(job, verbosity)
				}
				PullOutcome::Failed(e) => Outcome::Failed(format!("Failed to pull {}: {e:#}.", job.full_name)),
			}
		}
	}
}

/// Replaces an existing local clone with a fresh one, e.g. when the remote history was rewritten
/// (exit 128) or `owner/name` now points at an unrelated repo (stored id changed). The new clone
/// goes beside the old one first, so a failed clone leaves the old copy in place.
fn reclone(job: &Job, verbosity: Verbosity) -> Outcome {
	let mut tmp_name = job.repo_dir.file_name().unwrap_or_default().to_owned();
	tmp_name.push(".gitkeep-reclone");
	let tmp = job.repo_dir.with_file_name(tmp_name);
	// Left behind if an earlier re-clone was interrupted.
	let _ = fs::remove_dir_all(&tmp);
	if let Err(e) = git_clone(&job.url, &tmp, verbosity) {
		let _ = fs::remove_dir_all(&tmp);
		return Outcome::Failed(format!("Failed to re-clone {}, so the old copy was kept: {e:#}.", job.full_name));
	}
	// An upstream that lost all its commits has nothing worth replacing the old copy with.
	if git_head(&tmp).is_none() {
		let _ = fs::remove_dir_all(&tmp);
		return if git_head(&job.repo_dir).is_none() {
			Outcome::UpToDate { warning: None }
		} else {
			Outcome::Failed(format!("{} has no commits upstream any more, so the old copy was kept.", job.full_name))
		};
	}
	if let Err(e) = fs::remove_dir_all(&job.repo_dir).and_then(|()| fs::rename(&tmp, &job.repo_dir)) {
		return Outcome::Failed(format!("Could not replace {} with its re-clone: {e}.", job.repo_dir.display()));
	}
	Outcome::Cloned { warning: submodules(job, verbosity, "clone") }
}

fn clone(job: &Job, verbosity: Verbosity) -> Outcome {
	// Made here rather than when planning, so planning alone, as for `prune`, leaves no empty folders.
	if let Some(parent) = job.repo_dir.parent()
		&& let Err(e) = fs::create_dir_all(parent)
	{
		return Outcome::Failed(format!("Could not create directory for {}: {e}.", job.full_name));
	}
	match git_clone(&job.url, &job.repo_dir, verbosity) {
		Ok(()) => Outcome::Cloned { warning: submodules(job, verbosity, "clone") },
		Err(_) if job.wiki => Outcome::NoWiki,
		Err(e) => Outcome::Failed(format!("Failed to clone {}: {e:#}.", job.full_name)),
	}
}

/// Updates the job's submodules if they're wanted, returning a warning if that fails.
fn submodules(job: &Job, verbosity: Verbosity, verb: &str) -> Option<String> {
	if !job.submodules {
		return None;
	}
	update_submodules(&job.repo_dir, verbosity)
		.err()
		.map(|e| format!("Could not {verb} submodules for {}: {e:#}.", job.full_name))
}

fn record(job: &Job, outcome: Outcome, verbosity: Verbosity, sync_state: &mut SyncState<'_>) {
	let state = &mut *sync_state.state;
	let totals = &mut *sync_state.totals;
	match outcome {
		Outcome::Cloned { warning } => {
			state.mark_synced(&job.full_name, job.pushed_at, job.id);
			warn(warning);
			if verbosity == Verbosity::Normal {
				totals.new_repos.push(job.full_name.clone());
			}
			totals.cloned += 1;
		}
		Outcome::Updated { warning } => {
			state.mark_synced(&job.full_name, job.pushed_at, job.id);
			warn(warning);
			if verbosity == Verbosity::Normal {
				totals.updated_repos.push(job.full_name.clone());
			}
			totals.pulled_updated += 1;
		}
		Outcome::UpToDate { warning } => {
			state.mark_synced(&job.full_name, job.pushed_at, job.id);
			warn(warning);
			totals.pulled_up_to_date += 1;
		}
		Outcome::NoWiki => {}
		Outcome::Failed(message) => {
			eprintln!("  {message}");
			totals.failed += 1;
		}
	}
}

fn warn(warning: Option<String>) {
	if let Some(warning) = warning {
		eprintln!("  {warning}");
	}
}

fn should_skip_pull(repo_pushed_at: Option<DateTime<Utc>>, state_pushed_at: Option<DateTime<Utc>>) -> bool {
	match (repo_pushed_at, state_pushed_at) {
		(Some(repo), Some(state)) => repo <= state,
		_ => false,
	}
}

#[cfg(test)]
mod tests {
	use std::{env, process, process::Command};

	use chrono::Duration;

	use super::{super::SyncOptions, *};
	use crate::{config::State, sync::summary::Totals};

	fn remote(name: &str, ssh_url: Option<&str>) -> RemoteRepo {
		RemoteRepo {
			full_name: name.into(),
			rel_dir: name.into(),
			id: Some(1),
			pushed_at: None,
			fork: false,
			has_wiki: false,
			clone_url: Some(format!("https://example.com/{name}.git")),
			ssh_url: ssh_url.map(Into::into),
		}
	}

	/// Plans `repos` (as if listed by separate accounts) against an empty archive and returns the
	/// planned jobs with the totals planning recorded.
	fn plan(config: &Config, lists: Vec<Vec<RemoteRepo>>) -> (Vec<Job>, Totals) {
		let root = env::temp_dir().join(format!("gitkeep-plan-test-{}", process::id()));
		let ctx =
			SyncContext { archive_dir: &root, opts: SyncOptions::default(), verbosity: Verbosity::Quiet, jobs: 1 };
		let mut state = State::default();
		let mut totals = Totals::default();
		let mut sync_state = SyncState { state: &mut state, totals: &mut totals };
		let mut plan = Plan::default();
		for repos in lists {
			plan.add(repos, Wanted::default(), ctx, config, &mut sync_state);
		}
		let _ = fs::remove_dir_all(&root);
		(plan.jobs, totals)
	}

	#[test]
	fn plan_counts_a_repo_without_the_chosen_clone_url_as_failed() {
		let mut config = Config::default();
		config.use_ssh = true;
		let (jobs, totals) = plan(&config, vec![vec![remote("alice/repo", None)]]);
		assert!(jobs.is_empty());
		assert_eq!((totals.failed, totals.excluded), (1, 0));
	}

	#[test]
	fn plan_adds_a_wiki_beside_its_repo_only_when_wanted() {
		let root = env::temp_dir().join(format!("gitkeep-wiki-test-{}", process::id()));
		let ctx =
			SyncContext { archive_dir: &root, opts: SyncOptions::default(), verbosity: Verbosity::Quiet, jobs: 1 };
		let config = Config::default();
		let mut state = State::default();
		let mut totals = Totals::default();
		let mut sync_state = SyncState { state: &mut state, totals: &mut totals };
		let repo = |name: &str| RemoteRepo { has_wiki: true, ..remote(name, None) };
		let mut plan = Plan::default();
		plan.add(vec![repo("alice/a")], Wanted::default(), ctx, &config, &mut sync_state);
		plan.add(vec![repo("alice/b")], Wanted { wikis: true, ..Wanted::default() }, ctx, &config, &mut sync_state);
		let jobs: Vec<(&str, &str, bool)> =
			plan.jobs.iter().map(|j| (j.full_name.as_str(), j.url.as_str(), j.wiki)).collect();
		assert_eq!(
			jobs,
			[
				("alice/a", "https://example.com/alice/a.git", false),
				("alice/b.wiki", "https://example.com/alice/b.wiki.git", true),
				("alice/b", "https://example.com/alice/b.git", false),
			]
		);
		assert_eq!(plan.jobs[1].repo_dir, root.join("alice").join("b.wiki"));
	}

	#[test]
	fn plan_skips_a_repo_already_planned_by_another_account() {
		let config = Config::default();
		let (jobs, totals) =
			plan(&config, vec![vec![remote("h.com/grp/sub/p", None)], vec![remote("h.com/grp/sub/p", None)]]);
		assert_eq!(jobs.len(), 1);
		assert_eq!((totals.failed, totals.excluded), (0, 0));
	}

	#[test]
	fn run_jobs_returns_outcomes_in_job_order_across_workers() {
		let root = env::temp_dir().join(format!("gitkeep-jobs-test-{}", process::id()));
		let source = root.join("source");
		fs::create_dir_all(&source).unwrap();
		let git = |args: &[&str]| {
			assert!(Command::new("git").args(args).current_dir(&source).output().unwrap().status.success());
		};
		git(&["init", "-q"]);
		git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "init"]);
		let job = |i: usize, url: &str| Job {
			full_name: format!("owner/repo{i}"),
			id: None,
			pushed_at: None,
			url: url.to_string(),
			repo_dir: root.join(format!("repo{i}")),
			kind: JobKind::Clone,
			submodules: false,
			wiki: false,
		};
		let source_url = source.to_string_lossy();
		let missing_url = root.join("missing").to_string_lossy().into_owned();
		let jobs: Vec<Job> = (0..6).map(|i| if i == 3 { job(i, &missing_url) } else { job(i, &source_url) }).collect();
		let outcomes = run_jobs(&jobs, 4, Verbosity::Quiet);
		fs::remove_dir_all(&root).unwrap();
		for (i, outcome) in outcomes.iter().enumerate() {
			match outcome {
				Outcome::Failed(message) => {
					assert_eq!(i, 3);
					assert!(message.contains("owner/repo3"), "got: {message}");
				}
				Outcome::Cloned { warning: None } => assert_ne!(i, 3),
				_ => panic!("unexpected outcome for job {i}"),
			}
		}
	}

	#[test]
	fn reclone_keeps_the_old_copy_when_the_clone_fails_and_replaces_it_when_it_works() {
		let root = env::temp_dir().join(format!("gitkeep-reclone-test-{}", process::id()));
		let source = root.join("source");
		fs::create_dir_all(&source).unwrap();
		let git = |args: &[&str]| {
			assert!(Command::new("git").args(args).current_dir(&source).output().unwrap().status.success());
		};
		git(&["init", "-q"]);
		git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "init"]);
		let repo_dir = root.join("repo");
		fs::create_dir_all(&repo_dir).unwrap();
		fs::write(repo_dir.join("old"), "").unwrap();
		let job = |url: String| Job {
			full_name: "owner/repo".to_string(),
			id: None,
			pushed_at: None,
			url,
			repo_dir: repo_dir.clone(),
			kind: JobKind::Reclone,
			submodules: false,
			wiki: false,
		};
		let failed = run_job(&job(root.join("missing").to_string_lossy().into_owned()), Verbosity::Quiet);
		assert!(matches!(failed, Outcome::Failed(_)));
		assert!(repo_dir.join("old").exists(), "the old copy survives a failed re-clone");
		let worked = run_job(&job(source.to_string_lossy().into_owned()), Verbosity::Quiet);
		assert!(matches!(worked, Outcome::Cloned { warning: None }));
		assert!(!repo_dir.join("old").exists() && repo_dir.join(".git").exists());
		assert!(!root.join("repo.gitkeep-reclone").exists());
		fs::remove_dir_all(&root).unwrap();
	}

	#[test]
	fn skip_pull_when_pushed_at_matches() {
		let t = Utc::now();
		assert!(should_skip_pull(Some(t), Some(t)));
	}

	#[test]
	fn skip_pull_when_repo_older_than_state() {
		let older = Utc::now() - Duration::hours(1);
		let newer = Utc::now();
		assert!(should_skip_pull(Some(older), Some(newer)));
	}

	#[test]
	fn pull_when_repo_pushed_at_is_newer() {
		let older = Utc::now() - Duration::hours(1);
		let newer = Utc::now();
		assert!(!should_skip_pull(Some(newer), Some(older)));
	}

	#[test]
	fn pull_when_no_state_pushed_at() {
		assert!(!should_skip_pull(Some(Utc::now()), None));
	}

	#[test]
	fn pull_when_no_repo_pushed_at() {
		assert!(!should_skip_pull(None, Some(Utc::now())));
	}

	#[test]
	fn pull_when_neither_pushed_at() {
		assert!(!should_skip_pull(None, None));
	}

	#[test]
	fn an_upstream_that_lost_its_commits_never_replaces_the_old_copy() {
		let root = env::temp_dir().join(format!("gitkeep-emptied-test-{}", process::id()));
		let source = root.join("source");
		fs::create_dir_all(&source).unwrap();
		let git = |dir: &Path, args: &[&str]| {
			assert!(Command::new("git").args(args).current_dir(dir).output().unwrap().status.success());
		};
		git(&source, &["init", "-q", "--bare", "-b", "main"]);
		let seed = root.join("seed");
		let source_url = source.to_string_lossy().into_owned();
		git(&root, &["clone", "-q", &source_url, "seed"]);
		fs::write(seed.join("file"), "precious").unwrap();
		git(&seed, &["add", "file"]);
		git(&seed, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "init"]);
		git(&seed, &["push", "-q", "origin", "HEAD:refs/heads/main"]);
		let job = |name: &str, kind: JobKind| Job {
			full_name: format!("owner/{name}"),
			id: None,
			pushed_at: None,
			url: source_url.clone(),
			repo_dir: root.join(name),
			kind,
			submodules: false,
			wiki: false,
		};
		assert!(matches!(run_job(&job("repo", JobKind::Clone), Verbosity::Quiet), Outcome::Cloned { .. }));
		git(&source, &["update-ref", "-d", "refs/heads/main"]);
		let emptied = run_job(&job("repo", JobKind::Pull), Verbosity::Quiet);
		let kept = root.join("repo").join("file").exists();
		assert!(matches!(run_job(&job("empty", JobKind::Clone), Verbosity::Quiet), Outcome::Cloned { .. }));
		let still_empty = run_job(&job("empty", JobKind::Pull), Verbosity::Quiet);
		fs::remove_dir_all(&root).unwrap();
		assert!(kept, "the old copy survives");
		assert!(matches!(emptied, Outcome::Failed(_)));
		assert!(matches!(still_empty, Outcome::UpToDate { .. }), "an empty repo isn't cloned again every sync");
	}

	#[test]
	fn turning_submodules_on_fetches_them_for_an_unchanged_clone() {
		let root = env::temp_dir().join(format!("gitkeep-submodules-test-{}", process::id()));
		let source = root.join("source");
		fs::create_dir_all(&source).unwrap();
		let git = |args: &[&str]| {
			let identity = ["-c", "user.name=t", "-c", "user.email=t@t", "-c", "protocol.file.allow=always"];
			let output = Command::new("git").args(identity).args(args).current_dir(&source).output().unwrap();
			assert!(output.status.success(), "{output:?}");
		};
		git(&["init", "-q"]);
		git(&["commit", "-q", "--allow-empty", "-m", "init"]);
		git(&["submodule", "add", "-q", &source.to_string_lossy(), "sub"]);
		git(&["commit", "-q", "-m", "submodule"]);
		let pushed_at = Some(Utc::now());
		let listed = || RemoteRepo {
			pushed_at,
			clone_url: Some(source.to_string_lossy().into_owned()),
			..remote("alice/repo", None)
		};
		let ctx =
			SyncContext { archive_dir: &root, opts: SyncOptions::default(), verbosity: Verbosity::Quiet, jobs: 1 };
		let mut state = State::default();
		let mut totals = Totals::default();
		let mut sync_state = SyncState { state: &mut state, totals: &mut totals };
		let mut sync = |submodules: bool| {
			let mut plan = Plan::default();
			let wanted = Wanted { submodules, ..Wanted::default() };
			plan.add(vec![listed()], wanted, ctx, &Config::default(), &mut sync_state);
			let planned = plan.jobs.len();
			plan.run(ctx, &mut sync_state);
			// Fetching from a local path is refused unless your git config allows it, but git still
			// records that the submodule is wanted.
			let config = fs::read_to_string(root.join("alice/repo/.git/config")).unwrap();
			(planned, config.contains("[submodule \""))
		};
		let runs = [sync(false), sync(false), sync(true), sync(true)];
		fs::remove_dir_all(&root).unwrap();
		assert_eq!(runs, [(1, false), (0, false), (1, true), (0, true)]);
	}

	#[test]
	fn a_starred_fork_is_planned_though_its_owner_is_tracked_without_forks() {
		let config = Config::default();
		let mut state = State::default();
		let mut totals = Totals::default();
		let mut sync_state = SyncState { state: &mut state, totals: &mut totals };
		let root = Path::new("does-not-exist");
		let ctx = SyncContext { archive_dir: root, opts: SyncOptions::default(), verbosity: Verbosity::Quiet, jobs: 1 };
		let fork = || vec![RemoteRepo { fork: true, ..remote("alice/fork", None) }];
		let mut plan = Plan::default();
		plan.add(fork(), Wanted::default(), ctx, &config, &mut sync_state);
		assert!(plan.jobs.is_empty());
		plan.add(fork(), Wanted { forks: true, ..Wanted::default() }, ctx, &config, &mut sync_state);
		assert_eq!(plan.jobs.len(), 1);
	}

	#[test]
	fn a_force_push_is_never_merged_into_the_old_history() {
		let root = env::temp_dir().join(format!("gitkeep-force-push-test-{}", process::id()));
		let source = root.join("source");
		let repo_dir = root.join("repo");
		fs::create_dir_all(&source).unwrap();
		let git = |dir: &Path, args: &[&str]| {
			let identity = ["-c", "user.name=t", "-c", "user.email=t@t"];
			let output = Command::new("git").args(identity).args(args).current_dir(dir).output().unwrap();
			assert!(output.status.success(), "{output:?}");
			String::from_utf8(output.stdout).unwrap()
		};
		git(&source, &["init", "-q"]);
		git(&source, &["commit", "-q", "--allow-empty", "-m", "base"]);
		git(&source, &["commit", "-q", "--allow-empty", "-m", "old"]);
		let job = |kind: JobKind| Job {
			full_name: "owner/repo".to_string(),
			id: None,
			pushed_at: None,
			url: source.to_string_lossy().into_owned(),
			repo_dir: repo_dir.clone(),
			kind,
			submodules: false,
			wiki: false,
		};
		run_job(&job(JobKind::Clone), Verbosity::Quiet);
		for setting in [["pull.rebase", "false"], ["user.name", "t"], ["user.email", "t@t"]] {
			git(&repo_dir, &["config", setting[0], setting[1]]);
		}
		git(&source, &["commit", "-q", "--allow-empty", "--amend", "-m", "new"]);
		let outcome = run_job(&job(JobKind::Pull), Verbosity::Quiet);
		let log = |dir: &Path| git(dir, &["log", "--format=%H"]);
		let same = log(&source) == log(&repo_dir);
		fs::remove_dir_all(&root).unwrap();
		assert!(same && matches!(outcome, Outcome::Cloned { .. }));
	}
}
