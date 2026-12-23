use anyhow::{Context, Result};
use octocrab::OctocrabBuilder;
use open::that as open_in_browser;

use crate::{
	config::{AccountOptions, Config},
	sync,
	track::AddedItem,
	utils::{ask, confirm},
};

const TOKEN_URL: &str = "https://github.com/settings/tokens/new?scopes=repo&description=gitkeep";

pub async fn run() -> Result<()> {
	if confirm("Open GitHub token settings in browser?", false)? && open_in_browser(TOKEN_URL).is_err() {
		println!("Could not open browser. Please visit {TOKEN_URL}.");
	}
	let token = loop {
		let token = ask("Paste your token", None)?;
		if !token.is_empty() {
			break token;
		}
		println!("Token cannot be empty.");
	};
	println!("Validating token with GitHub...");
	let client =
		OctocrabBuilder::default().personal_token(token.clone()).build().context("Could not create GitHub client")?;
	let user =
		client.current().user().await.context("Token validation failed. The token may be invalid or expired.")?;
	println!("Authenticated as {}.", user.login);
	let mut config = Config::load()?;
	config.token = Some(token);
	let already_tracked = is_tracked(&config, &user.login);
	let newly_tracked = !already_tracked && confirm(&format!("Track your own account ({})?", user.login), true)?;
	if already_tracked || newly_tracked {
		config.add_account(None, &user.login, AccountOptions::default());
	}
	config.save()?;
	println!("Token saved to {}.", Config::path()?.display());
	if !newly_tracked || config.no_sync {
		return Ok(());
	}
	sync::run_added(&[AddedItem::Account(user.login)]).await
}

/// Whether the GitHub account `login` is tracked.
fn is_tracked(config: &Config, login: &str) -> bool {
	config.track.iter().any(|u| u.host.is_none() && u.name.eq_ignore_ascii_case(login))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn an_account_of_the_same_name_on_another_forge_does_not_count_as_tracked() {
		let mut config = Config::default();
		config.add_account(Some("gitlab.example.com"), "alice", AccountOptions::default());
		assert!(!is_tracked(&config, "alice"));
		config.add_account(None, "Alice", AccountOptions::default());
		assert!(is_tracked(&config, "alice"));
	}
}
