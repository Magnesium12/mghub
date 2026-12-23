//! Fixed-path resolution for external desktop tools.
//!
//! Platform adapters never resolve executable names through the inherited
//! `PATH`: each tool is resolved from a compiled-in list of system directories,
//! and children receive the same fixed `PATH` for any helper lookups.

use std::path::PathBuf;
use std::process::Command;

/// System directories searched for trusted desktop tools.
pub const TRUSTED_DIRS: &[&str] = &["/usr/bin", "/usr/sbin", "/bin", "/sbin"];
/// Hardcoded `PATH` passed to spawned desktop tools.
pub const TRUSTED_PATH: &str = "/usr/bin:/usr/sbin:/bin:/sbin";

/// Resolve a bare program name against fixed system directories only.
pub fn resolve(program: &str) -> Option<PathBuf> {
    if program.is_empty() || program.contains('/') || program.contains('\\') || program.contains('\0')
    {
        return None;
    }
    TRUSTED_DIRS.iter().find_map(|dir| {
        let candidate = PathBuf::from(dir).join(program);
        candidate.is_file().then_some(candidate)
    })
}

/// Build a command for a trusted system tool using its absolute path and a
/// fixed `PATH` for any helpers it spawns.
pub fn command(program: &str) -> Option<Command> {
    let path = resolve(program)?;
    let mut command = Command::new(path);
    command.env("PATH", TRUSTED_PATH);
    Some(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_path_like_program_names() {
        assert!(resolve("").is_none());
        assert!(resolve("../bin/sh").is_none());
        assert!(resolve("/bin/sh").is_none());
        assert!(resolve("bin/sh").is_none());
        assert!(resolve("sh\0").is_none());
        assert!(command("mghub-definitely-missing-tool").is_none());
    }

    #[test]
    fn resolved_program_is_absolute_when_present() {
        if let Some(path) = resolve("sh") {
            assert!(path.is_absolute());
            assert!(path.parent().is_some_and(|parent| {
                TRUSTED_DIRS.iter().any(|dir| parent == std::path::Path::new(dir))
            }));
        }
    }
}
