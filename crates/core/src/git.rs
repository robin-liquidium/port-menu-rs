use crate::identity::is_naming_boundary;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Walk up from `from` to locate a `.git` directory or worktree `.git` file,
/// stopping at system/user naming boundaries.
pub fn find_git_root(from: &str) -> Option<PathBuf> {
    let mut current = PathBuf::from(from);
    loop {
        let path_str = current.to_string_lossy();
        if is_naming_boundary(&path_str) {
            return None;
        }
        if current.join(".git").exists() {
            return Some(current);
        }
        if !current.pop() {
            return None;
        }
    }
}

/// Resolve the actual `.git` directory (handling worktree/submodule `.git` files
/// containing `gitdir: <path>`) and read `HEAD` directly without spawning `git`.
pub fn read_git_branch(git_root: &Path) -> Option<(String, Option<SystemTime>)> {
    let dot_git = git_root.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else if dot_git.is_file() {
        let content = fs::read_to_string(&dot_git).ok()?;
        let rel = content.trim().strip_prefix("gitdir:")?.trim();
        let p = Path::new(rel);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            git_root.join(p)
        }
    } else {
        return None;
    };

    let head_path = git_dir.join("HEAD");
    let mtime = fs::metadata(&head_path).ok().and_then(|m| m.modified().ok());
    let head = fs::read_to_string(&head_path).ok()?;
    let branch = parse_head_contents(&head);
    Some((branch, mtime))
}

pub fn head_path_for_root(git_root: &Path) -> Option<PathBuf> {
    let dot_git = git_root.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git.join("HEAD"));
    }
    if dot_git.is_file() {
        let content = fs::read_to_string(&dot_git).ok()?;
        let rel = content.trim().strip_prefix("gitdir:")?.trim();
        let p = Path::new(rel);
        let dir = if p.is_absolute() {
            p.to_path_buf()
        } else {
            git_root.join(p)
        };
        return Some(dir.join("HEAD"));
    }
    None
}

pub fn parse_head_contents(contents: &str) -> String {
    let trimmed = contents.trim();
    if let Some(rest) = trimmed.strip_prefix("ref:") {
        let reference = rest.trim();
        if let Some(branch) = reference.strip_prefix("refs/heads/") {
            return branch.to_string();
        }
        return reference.to_string();
    }
    if trimmed.is_empty() {
        String::new()
    } else {
        // Matches `git rev-parse --abbrev-ref HEAD` on detached HEAD
        "HEAD".to_string()
    }
}

#[derive(Default)]
pub struct BranchCache {
    entries: HashMap<PathBuf, CachedBranch>,
}

struct CachedBranch {
    head_path: PathBuf,
    mtime: Option<SystemTime>,
    branch: String,
}

impl BranchCache {
    pub fn branch_for(&mut self, git_root: &Path) -> String {
        if let Some(cached) = self.entries.get(git_root) {
            let current_mtime = fs::metadata(&cached.head_path)
                .ok()
                .and_then(|m| m.modified().ok());
            if current_mtime.is_some() && current_mtime == cached.mtime {
                return cached.branch.clone();
            }
        }

        if let Some(head_path) = head_path_for_root(git_root) {
            let mtime = fs::metadata(&head_path).ok().and_then(|m| m.modified().ok());
            let branch = fs::read_to_string(&head_path)
                .ok()
                .map(|s| parse_head_contents(&s))
                .unwrap_or_default();
            self.entries.insert(
                git_root.to_path_buf(),
                CachedBranch {
                    head_path,
                    mtime,
                    branch: branch.clone(),
                },
            );
            return branch;
        }

        String::new()
    }

    pub fn prune(&mut self, active_roots: &std::collections::HashSet<PathBuf>) {
        self.entries.retain(|k, _| active_roots.contains(k));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_and_detached_head() {
        assert_eq!(parse_head_contents("ref: refs/heads/main\n"), "main");
        assert_eq!(
            parse_head_contents("ref: refs/heads/feature/dark-mode\n"),
            "feature/dark-mode"
        );
        assert_eq!(
            parse_head_contents("e3b0c44298fc1c149afbf4c8996fb92427ae41e4\n"),
            "HEAD"
        );
    }

    #[test]
    fn finds_git_root_and_reads_branch() {
        let tmp = std::env::temp_dir().join(format!("port-menu-git-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let child = tmp.join("src/components");
        fs::create_dir_all(&child).unwrap();
        fs::create_dir_all(tmp.join(".git")).unwrap();
        fs::write(tmp.join(".git/HEAD"), "ref: refs/heads/feat/rust\n").unwrap();

        assert_eq!(
            find_git_root(child.to_str().unwrap()),
            Some(tmp.clone())
        );
        let mut cache = BranchCache::default();
        assert_eq!(cache.branch_for(&tmp), "feat/rust");

        // Update HEAD and verify cache invalidates via mtime/re-read
        fs::write(tmp.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        // Force fresh check in case filesystem mtime granularity is 1s
        cache.entries.clear();
        assert_eq!(cache.branch_for(&tmp), "main");

        assert_eq!(find_git_root("/tmp"), None);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn supports_worktree_git_file() {
        let tmp = std::env::temp_dir().join(format!("port-menu-wt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let real_git = tmp.join("real-git-dir");
        let worktree = tmp.join("my-worktree");
        fs::create_dir_all(&real_git).unwrap();
        fs::create_dir_all(&worktree).unwrap();
        fs::write(real_git.join("HEAD"), "ref: refs/heads/wt-branch\n").unwrap();
        fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", real_git.display()),
        )
        .unwrap();

        let (branch, _) = read_git_branch(&worktree).unwrap();
        assert_eq!(branch, "wt-branch");
        let _ = fs::remove_dir_all(&tmp);
    }
}
