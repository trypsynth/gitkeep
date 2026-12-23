//! Runs the real binary against a throwaway home folder. Unix only: Windows finds the home folder
//! without looking at the environment, so these would touch your real config there.
#![cfg(unix)]

use std::{
	env, fs,
	os::unix::fs::PermissionsExt as _,
	path::{Path, PathBuf},
	process::{self, Command, Output},
};

/// An empty home folder for the test `name`, with `config` as its gitkeep config.
fn home(name: &str, config: &str) -> PathBuf {
	let home = env::temp_dir().join(format!("gitkeep-cli-test-{name}-{}", process::id()));
	fs::create_dir_all(home.join("bin")).unwrap();
	fs::write(home.join(".gitkeep.toml"), config).unwrap();
	home
}

/// Runs gitkeep in `home`, preferring programs in its `bin` folder.
fn gitkeep(home: &Path, args: &[&str]) -> Output {
	let path = format!("{}:{}", home.join("bin").display(), env::var("PATH").unwrap());
	Command::new(env!("CARGO_BIN_EXE_gitkeep")).args(args).env("HOME", home).env("PATH", path).output().unwrap()
}

#[test]
fn a_config_change_made_while_repos_are_cloning_is_kept() {
	let home = home("race", "[hosts.\"git.example\"]\nkind = \"git\"\n\n[[pinned]]\nfull_name = \"git.example/a\"\n");
	// Moving this into the config is what makes the sync save it.
	fs::write(home.join(".gitkeep_state.toml"), "skipped = [\"x/y\"]\n").unwrap();
	let git = home.join("bin/git");
	fs::write(&git, "#!/bin/sh\nprintf '\\n[[pinned]]\\nfull_name = \"bob/added\"\\n' >> \"$HOME/.gitkeep.toml\"\n")
		.unwrap();
	fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
	let output = gitkeep(&home, &["sync"]);
	let config = fs::read_to_string(home.join(".gitkeep.toml")).unwrap();
	fs::remove_dir_all(&home).unwrap();
	assert!(output.status.success(), "{output:?}");
	assert!(config.contains("x/y") && config.contains("bob/added"), "{config}");
}

#[test]
fn a_failed_or_interrupted_remove_saves_what_was_already_removed() {
	let home =
		home("remove", "[[track]]\nname = \"alice\"\n\n[[track]]\nname = \"bob\"\n\n[[track]]\nname = \"carol\"\n");
	fs::create_dir_all(home.join("gitkeep/alice/repo")).unwrap();
	// Deleting this as a folder fails, as Ctrl+C at the delete prompt would.
	fs::write(home.join("gitkeep/bob"), "").unwrap();
	let output = gitkeep(&home, &["remove", "-d", "alice", "bob", "carol"]);
	let config = fs::read_to_string(home.join(".gitkeep.toml")).unwrap();
	let alice_deleted = !home.join("gitkeep/alice").exists();
	fs::remove_dir_all(&home).unwrap();
	assert!(!output.status.success() && alice_deleted, "{output:?}");
	assert!(!config.contains("alice") && !config.contains("bob") && config.contains("carol"), "{config}");
}
