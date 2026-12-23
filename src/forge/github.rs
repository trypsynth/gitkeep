use std::collections::HashSet;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use octocrab::{Error as OctocrabError, Octocrab, Page};
use serde::{Deserialize, de::DeserializeOwned};
use tokio::sync::OnceCell;

use super::{AccountRepos, Extras, RemoteRepo, Resolved, http::describe};

/// A repo as GitHub's REST API returns it, reduced to what gitkeep needs.
#[derive(Clone, Deserialize)]
struct Repository {
	id: u64,
	full_name: String,
	owner: Owner,
	#[serde(default)]
	fork: bool,
	#[serde(default)]
	has_wiki: bool,
	pushed_at: Option<DateTime<Utc>>,
	clone_url: Option<String>,
	ssh_url: Option<String>,
}

#[derive(Deserialize)]
struct Gist {
	id: String,
	updated_at: Option<DateTime<Utc>>,
	owner: Option<Owner>,
}

#[derive(Clone, Deserialize)]
struct Owner {
	login: String,
}

#[derive(Deserialize)]
struct AccountInfo {
	login: String,
	id: u64,
	#[serde(rename = "type")]
	account_type: String,
}

/// github.com, through octocrab. `authenticated` records whether a token is configured, which
/// decides whether private repos can be listed.
pub struct GitHub {
	client: Octocrab,
	authenticated: bool,
	/// Every repo the token can see. It's the same list whichever account is being synced, so it's
	/// only fetched once.
	accessible: OnceCell<Vec<Repository>>,
}

impl GitHub {
	pub fn new(client: Octocrab, authenticated: bool) -> Self {
		Self { client, authenticated, accessible: OnceCell::new() }
	}

	/// Resolves an `add` target: a bare name is an account, `owner/repo` a single repo.
	pub async fn resolve(&self, path: &str) -> Result<Resolved> {
		match path.split_once('/') {
			None => {
				let info: Option<AccountInfo> = self.find(format!("/users/{path}")).await?;
				Ok(Resolved::Account(info.with_context(|| format!("Could not find GitHub user '{path}'"))?.login))
			}
			Some((owner, name)) if !owner.is_empty() && !name.is_empty() && !name.contains('/') => {
				let Some(repo) = self.repo(path, None).await? else { bail!("'{path}' does not exist on GitHub.") };
				Ok(Resolved::Repo(repo))
			}
			_ => bail!("'{path}' is not in user/repo format"),
		}
	}

	/// Lists an account's repos, plus the repos it starred and its gists if `extras` asks. If the
	/// name no longer resolves, or someone else has taken it, the stored `id` is tried, since it
	/// still finds the account after any number of renames; the returned name is the current login.
	pub async fn account(&self, name: &str, id: Option<u64>, extras: Extras) -> Result<AccountRepos> {
		let mut account: Option<AccountInfo> = self.find(format!("/users/{name}")).await?;
		if let Some(id) = id
			&& account.as_ref().is_none_or(|a| a.id != id)
			&& let Some(original) = self.find(format!("/user/{id}")).await?
		{
			account = Some(original);
		}
		let AccountInfo { login, id, account_type } =
			account.with_context(|| format!("Could not find '{name}' on GitHub"))?;
		let repos = match (account_type == "Organization", self.authenticated) {
			(true, true) => self.fetch_org(&login).await?.into_iter().map(remote_repo).collect(),
			(false, true) => self.fetch_with_token(&login).await?,
			(_, false) => self.fetch_public(&login).await?.into_iter().map(remote_repo).collect(),
		};
		let starred = if extras.stars { self.fetch_starred(&login).await? } else { Vec::new() };
		let gists = if extras.gists { self.fetch_gists(&login).await? } else { Vec::new() };
		Ok(AccountRepos { name: login, id: Some(id), repos, starred, gists })
	}

	/// `username`'s gists. With a token, `/gists` also has the token owner's secret ones, which the
	/// public listing leaves out, so both are fetched and merged when the token belongs to them.
	async fn fetch_gists(&self, username: &str) -> Result<Vec<RemoteRepo>> {
		let mut gists =
			self.list::<Gist>(format!("/users/{username}/gists"), &format!("the gists of {username}")).await?;
		if self.authenticated {
			let seen: HashSet<String> = gists.iter().map(|g| g.id.clone()).collect();
			let own = self.list::<Gist>("/gists".to_string(), "your gists").await?.into_iter().filter(|g| {
				g.owner.as_ref().is_some_and(|o| o.login.eq_ignore_ascii_case(username)) && !seen.contains(&g.id)
			});
			gists.extend(own);
		}
		Ok(gists.iter().map(|g| gist_repo(g, username)).collect())
	}

	/// The repos `username` has starred, each stored under its own owner.
	pub async fn fetch_starred(&self, username: &str) -> Result<Vec<RemoteRepo>> {
		let what = format!("the repos {username} starred");
		let repos = self.list(format!("/users/{username}/starred"), &what).await?;
		Ok(repos.into_iter().map(remote_repo).collect())
	}

	/// Fetches one repo by `owner/repo`, or by its stable `id` if it or its owner was renamed, even if
	/// another repo has the name now. `None` if neither finds it.
	pub async fn repo(&self, path: &str, id: Option<u64>) -> Result<Option<RemoteRepo>> {
		let mut repo: Option<Repository> = self.find(format!("/repos/{path}")).await?;
		if let Some(id) = id
			&& repo.as_ref().is_none_or(|r| r.id != id)
			&& let Some(original) = self.find(format!("/repositories/{id}")).await?
		{
			repo = Some(original);
		}
		Ok(repo.map(remote_repo))
	}

	/// Fetches `route`, or `None` if nothing is there: it's missing (404), blocked for legal reasons
	/// (451), or moved (3xx), in which case its id still finds it. Anything else is an error, since
	/// taking a failed lookup for a missing repo could replace a copy with someone else's.
	async fn find<T: DeserializeOwned>(&self, route: String) -> Result<Option<T>> {
		match self.client.get(route, None::<&()>).await {
			Ok(found) => Ok(Some(found)),
			Err(OctocrabError::GitHub { source, .. })
				if source.status_code.is_redirection() || matches!(source.status_code.as_u16(), 404 | 451) =>
			{
				Ok(None)
			}
			Err(e) => Err(anyhow!("GitHub: {}", describe(&e))),
		}
	}

	/// Fetches every page of the list at `route`. `what` names it in errors.
	async fn list<T: DeserializeOwned>(&self, route: String, what: &str) -> Result<Vec<T>> {
		let fetch = async {
			let page: Page<T> = self.client.get(route, Some(&[("per_page", 100)])).await?;
			self.client.all_pages(page).await
		};
		fetch.await.map_err(|e| anyhow!("Could not fetch {what}: GitHub: {}", describe(&e)))
	}

	/// An account's public repos plus any others of its that the token can see.
	async fn fetch_with_token(&self, username: &str) -> Result<Vec<RemoteRepo>> {
		let (public, accessible) = tokio::try_join!(self.fetch_public(username), self.fetch_accessible())?;
		let owned = accessible.iter().filter(|r| r.owner.login.eq_ignore_ascii_case(username)).cloned();
		let mut seen = HashSet::new();
		Ok(public.into_iter().chain(owned).filter(|r| seen.insert(r.id)).map(remote_repo).collect())
	}

	async fn fetch_accessible(&self) -> Result<&Vec<Repository>> {
		self.accessible.get_or_try_init(|| self.list("/user/repos".to_string(), "the repos your token can see")).await
	}

	async fn fetch_org(&self, org: &str) -> Result<Vec<Repository>> {
		self.list(format!("/orgs/{org}/repos"), &format!("the repos of {org}")).await
	}

	async fn fetch_public(&self, username: &str) -> Result<Vec<Repository>> {
		self.list(format!("/users/{username}/repos"), &format!("the public repos of {username}")).await
	}
}

fn remote_repo(repo: Repository) -> RemoteRepo {
	RemoteRepo {
		rel_dir: repo.full_name.clone(),
		full_name: repo.full_name,
		id: Some(repo.id),
		pushed_at: repo.pushed_at,
		fork: repo.fork,
		has_wiki: repo.has_wiki,
		clone_url: repo.clone_url,
		ssh_url: repo.ssh_url,
	}
}

/// A gist as a repo, stored as `gist.github.com/<owner>/<id>`, since gists have no other name that
/// stays put.
fn gist_repo(gist: &Gist, owner: &str) -> RemoteRepo {
	let full_name = format!("gist.github.com/{owner}/{}", gist.id);
	RemoteRepo {
		rel_dir: full_name.clone(),
		full_name,
		id: None,
		pushed_at: gist.updated_at,
		fork: false,
		has_wiki: false,
		clone_url: Some(format!("https://gist.github.com/{}.git", gist.id)),
		ssh_url: Some(format!("git@gist.github.com:{}.git", gist.id)),
	}
}

#[cfg(test)]
mod tests {
	use std::{
		io::{Read as _, Write as _},
		net::TcpListener,
		sync::{
			Arc,
			atomic::{AtomicUsize, Ordering},
		},
		thread,
		time::{Duration, Instant},
	};

	use octocrab::OctocrabBuilder;

	use super::{
		super::http::{client, serve, serve_with_headers},
		*,
	};

	fn repo_json(id: u64, owner: &str, name: &str) -> String {
		format!(r#"{{"id":{id},"full_name":"{owner}/{name}","owner":{{"login":"{owner}"}},"pushed_at":null}}"#)
	}

	/// Serves canned GitHub responses on a local port, counting requests for the token's repo list.
	fn mock_github() -> (String, Arc<AtomicUsize>) {
		let listener = TcpListener::bind("127.0.0.1:0").unwrap();
		let url = format!("http://{}", listener.local_addr().unwrap());
		let hits = Arc::new(AtomicUsize::new(0));
		let counter = Arc::clone(&hits);
		thread::spawn(move || {
			for stream in listener.incoming() {
				let mut stream = stream.unwrap();
				let mut buf = [0; 4096];
				let n = stream.read(&mut buf).unwrap();
				let request = String::from_utf8_lossy(&buf[..n]);
				let path = request.split_whitespace().nth(1).unwrap_or_default();
				let body = if path.starts_with("/user/repos") {
					counter.fetch_add(1, Ordering::SeqCst);
					format!("[{},{}]", repo_json(1, "alice", "private"), repo_json(2, "bob", "shared"))
				} else if let Some(rest) = path.strip_prefix("/users/") {
					match rest.split_once('/') {
						Some(("alice", _)) => format!("[{}]", repo_json(1, "alice", "private")),
						Some(_) => "[]".to_string(),
						None => {
							let login = rest.split('?').next().unwrap_or_default();
							format!(r#"{{"login":"{login}","id":9,"type":"User"}}"#)
						}
					}
				} else {
					"{}".to_string()
				};
				let response = format!(
					"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
					body.len()
				);
				stream.write_all(response.as_bytes()).unwrap();
			}
		});
		(url, hits)
	}

	#[tokio::test]
	async fn accessible_repos_are_fetched_once_and_split_by_owner() {
		let (url, hits) = mock_github();
		let client = OctocrabBuilder::default().base_uri(url).unwrap().build().unwrap();
		let github = GitHub::new(client, true);
		let (alice, bob) = tokio::join!(
			github.account("alice", None, Extras::default()),
			github.account("bob", None, Extras::default())
		);
		let names = |repos: &[RemoteRepo]| repos.iter().map(|r| r.full_name.clone()).collect::<Vec<_>>();
		assert_eq!(names(&alice.unwrap().repos), ["alice/private"], "the public and accessible copies merge");
		assert_eq!(names(&bob.unwrap().repos), ["bob/shared"]);
		assert_eq!(hits.load(Ordering::SeqCst), 1);
	}

	#[tokio::test]
	async fn a_name_taken_over_by_someone_else_still_finds_the_original_by_id() {
		let url = serve(|path| {
			let path = path.split('?').next().unwrap_or_default();
			let body = match path {
				"/users/alice" => r#"{"login":"alice","id":99,"type":"User"}"#.to_string(),
				"/user/9" => r#"{"login":"alicia","id":9,"type":"User"}"#.to_string(),
				"/users/alicia/repos" => format!("[{}]", repo_json(1, "alicia", "repo")),
				"/users/alice/repos" => format!("[{}]", repo_json(50, "alice", "repo")),
				"/repos/alice/repo" => repo_json(50, "alice", "repo"),
				"/repositories/1" => repo_json(1, "alicia", "repo"),
				_ => return (404, r#"{"message":"Not Found"}"#.to_string()),
			};
			(200, body)
		});
		let client = OctocrabBuilder::default().base_uri(url).unwrap().build().unwrap();
		let github = GitHub::new(client, false);
		let account = github.account("alice", Some(9), Extras::default()).await.unwrap();
		assert_eq!((account.name.as_str(), account.id), ("alicia", Some(9)));
		assert_eq!(account.repos[0].full_name, "alicia/repo");
		let repo = github.repo("alice/repo", Some(1)).await.unwrap().unwrap();
		assert_eq!(repo.full_name, "alicia/repo");
		let recreated = github.repo("alice/repo", Some(2)).await.unwrap().unwrap();
		assert_eq!(recreated.id, Some(50), "a deleted repo's name still finds the one recreated there");
	}

	#[tokio::test]
	async fn a_failed_lookup_is_not_taken_for_a_missing_repo() {
		let url = serve(|path| match path {
			"/repos/alice/repo" => (200, repo_json(50, "alice", "repo")),
			"/repos/alice/gone" => (404, r#"{"message":"Not Found"}"#.to_string()),
			_ => (502, r#"{"message":"Server Error"}"#.to_string()),
		});
		let github = GitHub::new(OctocrabBuilder::default().base_uri(url).unwrap().build().unwrap(), false);
		assert!(github.repo("alice/repo", Some(1)).await.is_err(), "this may be a stranger's repo");
		assert!(github.repo("alice/gone", Some(1)).await.is_err());
		assert!(github.repo("alice/gone", None).await.unwrap().is_none());
		let error = github.repo("alice/broken", None).await.err().unwrap();
		assert!(format!("{error:#}").contains("Server Error"), "{error:#}");
	}

	#[tokio::test]
	async fn account_lookups_report_why_they_failed() {
		let url = serve(|path| match path.split('?').next().unwrap_or_default() {
			"/users/gone" => (404, r#"{"message":"Not Found"}"#.to_string()),
			"/users/broken" => (502, r#"{"message":"Server Error"}"#.to_string()),
			_ => (200, "[]".to_string()),
		});
		let github = GitHub::new(OctocrabBuilder::default().base_uri(url).unwrap().build().unwrap(), false);
		let account = async |name| format!("{:#}", github.account(name, None, Extras::default()).await.err().unwrap());
		let resolve = async |name| format!("{:#}", github.resolve(name).await.err().unwrap());
		assert!(account("broken").await.contains("Server Error"));
		assert!(resolve("broken").await.contains("Server Error"));
		assert!(account("gone").await.contains("Could not find"));
		assert!(resolve("gone").await.contains("Could not find"));
	}

	#[tokio::test]
	async fn a_rate_limited_request_waits_as_long_as_it_is_told_to() {
		let hits = AtomicUsize::new(0);
		let url = serve_with_headers(move |_| match hits.fetch_add(1, Ordering::SeqCst) {
			0 => (429, "Retry-After: 1\r\n", r#"{"message":"slow down"}"#.to_string()),
			_ => (200, "", repo_json(1, "alice", "repo")),
		});
		let github = GitHub::new(client(Some(&url), None).unwrap(), false);
		let start = Instant::now();
		assert!(github.repo("alice/repo", None).await.unwrap().is_some());
		assert!(start.elapsed() >= Duration::from_secs(1));
	}
}
