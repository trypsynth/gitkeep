#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::{
	env::home_dir,
	fs::{self, File},
	io::{self, IsTerminal as _, Write},
	path::{Path, PathBuf, is_separator},
};

use anyhow::{Context, Error, Result, bail};
use crossterm::{
	event::{self, Event, KeyCode, KeyEventKind},
	terminal::{disable_raw_mode, enable_raw_mode},
};

pub fn plural(n: usize, singular: &str, plural: &str) -> String {
	if n == 1 { format!("1 {singular}") } else { format!("{n} {plural}") }
}

/// The user's home directory.
pub fn home() -> Result<PathBuf> {
	home_dir().filter(|home| !home.as_os_str().is_empty()).context("Could not find your home directory")
}

/// The part of `path` below the home directory if it starts with `~`, or `None` if it doesn't. On
/// Windows the `~` can be followed by a backslash as well as a slash.
pub fn strip_tilde(path: &str) -> Option<&str> {
	let rest = path.strip_prefix('~')?;
	(rest.is_empty() || rest.starts_with(is_separator)).then(|| rest.trim_start_matches(is_separator))
}

/// Deletes `dir` from the archive at `root`, then any folders between the two that this leaves empty,
/// such as an account's folder after its last repo went.
pub fn delete_archived(dir: &Path, root: &Path) -> Result<()> {
	fs::remove_dir_all(dir).with_context(|| format!("Could not delete {}", dir.display()))?;
	for parent in dir.ancestors().skip(1).take_while(|p| p.starts_with(root) && *p != root) {
		// Only succeeds on an empty folder, so this stops at the first one that isn't.
		if fs::remove_dir(parent).is_err() {
			break;
		}
	}
	Ok(())
}

/// Writes `contents` to `path` through a temporary file beside it that's renamed into place, so a
/// crash or a full disk leaves the old file whole instead of truncated. A symlinked `path` is
/// written through to its target. Only the owner can read the result, since the config holds tokens.
pub fn write_atomic(path: &Path, contents: &str) -> io::Result<()> {
	let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
	let mut tmp_name = path.file_name().unwrap_or_default().to_owned();
	tmp_name.push(".tmp");
	let tmp = path.with_file_name(tmp_name);
	let write = || {
		let mut file = File::create(&tmp)?;
		#[cfg(unix)]
		file.set_permissions(fs::Permissions::from_mode(0o600))?;
		file.write_all(contents.as_bytes())?;
		file.sync_all()?;
		fs::rename(&tmp, &path)
	};
	write().inspect_err(|_| {
		let _ = fs::remove_file(&tmp);
	})
}

/// Expands `owner/a,b,c` into one `owner/name` target per repo (repo names can't contain commas).
/// The list follows the last `/` (or the `:` of `alias:a,b`), so `host/group/a,b` works for GitLab
/// too. Other targets pass through unchanged.
pub fn expand_targets(args: Vec<String>) -> Result<Vec<String>> {
	let mut out = Vec::with_capacity(args.len());
	for target in args {
		let Some(at) = target.rfind(['/', ':']).filter(|&at| target[at..].contains(',')) else {
			out.push(target);
			continue;
		};
		let (owner, list) = target.split_at(at + 1);
		let names: Vec<&str> = list.split(',').map(str::trim).filter(|n| !n.is_empty()).collect();
		if names.is_empty() {
			bail!("'{target}' doesn't list any repos");
		}
		out.extend(names.into_iter().map(|name| format!("{owner}{name}")));
	}
	Ok(out)
}

/// Asks for a line of text. An empty answer gives `default`, which is shown in brackets.
pub fn ask(message: &str, default: Option<&str>) -> Result<String> {
	match default {
		Some(default) => print!("{message} [{default}]: "),
		None => print!("{message}: "),
	}
	io::stdout().flush().context("Could not flush stdout")?;
	let mut line = String::new();
	if io::stdin().read_line(&mut line).context("Could not read input")? == 0 {
		bail!("No input");
	}
	let answer = line.trim();
	Ok(if answer.is_empty() { default.unwrap_or_default() } else { answer }.to_string())
}

/// A single-key confirmation prompt that returns immediately on 'y', 'n', or Enter. Without a
/// terminal to read a key from, as in a script, it answers with `default`.
pub fn confirm(message: &str, default: bool) -> Result<bool> {
	let hint = if default { "[Y/n]" } else { "[y/N]" };
	let label = |yes: bool| if yes { "Yes" } else { "No" };
	prompt(message, hint, default, label, |code| match code {
		KeyCode::Char('y' | 'Y') => Some(true),
		KeyCode::Char('n' | 'N') | KeyCode::Esc => Some(false),
		KeyCode::Enter => Some(default),
		_ => None,
	})
}

/// An answer to a prompt that's asked once per item, which can also cover every item after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
	Yes,
	No,
	/// Yes to this and to the same question for the rest of the command.
	All,
}

/// Like `confirm` with a default of no, but 'a' answers yes to this and every later item.
pub fn confirm_each(message: &str) -> Result<Answer> {
	let label = |answer| match answer {
		Answer::Yes => "Yes",
		Answer::No => "No",
		Answer::All => "Yes to all",
	};
	prompt(message, "[y/N/a]", Answer::No, label, |code| match code {
		KeyCode::Char('y' | 'Y') => Some(Answer::Yes),
		KeyCode::Char('n' | 'N') | KeyCode::Esc | KeyCode::Enter => Some(Answer::No),
		KeyCode::Char('a' | 'A') => Some(Answer::All),
		_ => None,
	})
}

/// Prints `message` and `hint`, then waits for a key that `pick` maps to an answer, echoing it with
/// `label`. Without a terminal it answers `default`.
fn prompt<T: Copy>(
	message: &str,
	hint: &str,
	default: T,
	label: impl Fn(T) -> &'static str,
	pick: impl Fn(KeyCode) -> Option<T>,
) -> Result<T> {
	print!("{message} {hint} ");
	if !io::stdin().is_terminal() {
		println!("{}", label(default));
		return Ok(default);
	}
	io::stdout().flush().context("Could not flush stdout")?;
	enable_raw_mode().context("Could not enable raw mode")?;
	let result = loop {
		match event::read() {
			Ok(Event::Key(key)) => {
				if key.kind == KeyEventKind::Release {
					continue;
				}
				if key.code == KeyCode::Char('c') && key.modifiers.contains(event::KeyModifiers::CONTROL) {
					break Err(anyhow::anyhow!("Interrupted by user"));
				}
				if let Some(answer) = pick(key.code) {
					break Ok(answer);
				}
			}
			Ok(_) => {}
			Err(e) => break Err(Error::from(e)),
		}
	};
	disable_raw_mode().ok();
	match result {
		Ok(answer) => {
			println!("{}", label(answer));
			Ok(answer)
		}
		Err(e) => {
			println!();
			Err(e)
		}
	}
}

#[cfg(test)]
mod tests {
	use std::{env, process};

	use super::*;

	#[test]
	fn strip_tilde_only_matches_a_whole_tilde_component() {
		assert_eq!(strip_tilde("~"), Some(""));
		assert_eq!(strip_tilde("~/"), Some(""));
		assert_eq!(strip_tilde("~/gh/x"), Some("gh/x"));
		assert_eq!(strip_tilde("~gh"), None);
		assert_eq!(strip_tilde("/srv/~/gh"), None);
	}

	#[test]
	fn strip_tilde_accepts_a_backslash_only_on_windows() {
		assert_eq!(strip_tilde(r"~\gh"), cfg!(windows).then_some("gh"));
	}

	fn args(list: &[&str]) -> Vec<String> {
		list.iter().map(ToString::to_string).collect()
	}

	#[test]
	fn expand_targets_passes_through_plain_targets() {
		let input = args(&["alice", "bob/repo"]);
		assert_eq!(expand_targets(input.clone()).unwrap(), input);
	}

	#[test]
	fn expand_targets_expands_comma_list() {
		assert_eq!(expand_targets(args(&["daisy/a,b,c"])).unwrap(), args(&["daisy/a", "daisy/b", "daisy/c"]));
	}

	#[test]
	fn expand_targets_expands_ssh_alias_list() {
		assert_eq!(expand_targets(args(&["chats:src,txt"])).unwrap(), args(&["chats:src", "chats:txt"]));
	}

	#[test]
	fn expand_targets_keeps_nested_owner_path() {
		assert_eq!(
			expand_targets(args(&["gitlab.example.com/grp/sub/a,b"])).unwrap(),
			args(&["gitlab.example.com/grp/sub/a", "gitlab.example.com/grp/sub/b"])
		);
	}

	#[test]
	fn expand_targets_ignores_empty_entries() {
		assert_eq!(expand_targets(args(&["daisy/a,,b,"])).unwrap(), args(&["daisy/a", "daisy/b"]));
	}

	#[test]
	fn expand_targets_rejects_empty_list() {
		assert!(expand_targets(args(&["daisy/,"])).is_err());
	}

	fn temp_dir(name: &str) -> PathBuf {
		let dir = env::temp_dir().join(format!("gitkeep-utils-{name}-{}", process::id()));
		let _ = fs::remove_dir_all(&dir);
		fs::create_dir_all(&dir).unwrap();
		dir
	}

	#[test]
	fn write_atomic_replaces_contents_and_leaves_no_temp_file() {
		let dir = temp_dir("replace");
		let path = dir.join("config.toml");
		fs::write(&path, "old old old").unwrap();
		write_atomic(&path, "new").unwrap();
		assert_eq!(fs::read_to_string(&path).unwrap(), "new");
		assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
		fs::remove_dir_all(&dir).unwrap();
	}

	#[cfg(unix)]
	#[test]
	fn write_atomic_writes_through_symlinks() {
		use std::os::unix::fs::symlink;

		let dir = temp_dir("unix");
		let target = dir.join("real.toml");
		let link = dir.join("link.toml");
		fs::write(&target, "old").unwrap();
		symlink(&target, &link).unwrap();
		write_atomic(&link, "new").unwrap();
		assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
		assert_eq!(fs::read_to_string(&target).unwrap(), "new");
		fs::remove_dir_all(&dir).unwrap();
	}

	#[test]
	fn plural_uses_singular_for_one() {
		assert_eq!(plural(1, "repo", "repos"), "1 repo");
	}

	#[test]
	fn plural_uses_plural_for_zero() {
		assert_eq!(plural(0, "repo", "repos"), "0 repos");
	}

	#[test]
	fn plural_uses_plural_for_many() {
		assert_eq!(plural(5, "repo", "repos"), "5 repos");
	}

	#[cfg(unix)]
	#[test]
	fn write_atomic_keeps_files_private_to_their_owner() {
		let dir = temp_dir("private");
		let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
		let new = dir.join("new.toml");
		write_atomic(&new, "token").unwrap();
		let old = dir.join("old.toml");
		fs::write(&old, "token").unwrap();
		fs::set_permissions(&old, fs::Permissions::from_mode(0o644)).unwrap();
		write_atomic(&old, "token").unwrap();
		let modes = (mode(&new), mode(&old));
		fs::remove_dir_all(&dir).unwrap();
		assert_eq!(modes, (0o600, 0o600));
	}
}
