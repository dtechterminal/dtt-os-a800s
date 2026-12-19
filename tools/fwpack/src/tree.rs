//! An in-memory file tree: what the vendor image is built from. Paths are
//! relative, `/`-separated, without `.` or `..` (the root is the empty path and
//! not stored). Only directories, regular files and symbolic links: the stock
//! `customer` image has nothing else, and [`crate::sqfs::read`] refuses
//! anything else.

use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Dir,
    File(Vec<u8>),
    Symlink(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub kind: Kind,
    /// Permission bits (`mode & 0o7777`).
    pub mode: u32,
    /// Seconds since 1970, as squashfs stores it.
    pub mtime: u32,
}

/// Mode of directories this crate creates: what `create_dir_all` gave the
/// earlier on-disk build with the usual umask 022.
pub const DIR_MODE: u32 = 0o755;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tree {
    pub root_mode: u32,
    pub root_mtime: u32,
    pub nodes: BTreeMap<String, Node>,
}

/// A relative path with no `..`, `.` or empty component, so nothing lands
/// outside the tree. Leading `./` and `/` are dropped.
pub fn clean(p: &str) -> Option<String> {
    let p = p.trim_start_matches("./").trim_start_matches('/');
    let p = p.trim_end_matches('/');
    if p.is_empty() {
        return None;
    }
    p.split('/')
        .all(|c| !c.is_empty() && c != "." && c != "..")
        .then(|| p.to_string())
}

impl Default for Tree {
    fn default() -> Self {
        Tree {
            root_mode: DIR_MODE,
            root_mtime: 0,
            nodes: BTreeMap::new(),
        }
    }
}

impl Tree {
    pub fn get(&self, path: &str) -> Option<&Node> {
        self.nodes.get(path)
    }

    pub fn exists(&self, path: &str) -> bool {
        self.nodes.contains_key(path)
    }

    pub fn is_dir(&self, path: &str) -> bool {
        path.is_empty()
            || matches!(
                self.get(path),
                Some(Node {
                    kind: Kind::Dir,
                    ..
                })
            )
    }

    /// Creates `path` and its missing parents as directories ([`DIR_MODE`], mtime 0).
    /// Fails if any of them exists as something else.
    pub fn mkdir_all(&mut self, path: &str) -> Result<(), String> {
        let mut at = String::new();
        for c in path.split('/').filter(|c| !c.is_empty()) {
            if !at.is_empty() {
                at.push('/');
            }
            at.push_str(c);
            match self.nodes.get(&at) {
                Some(Node {
                    kind: Kind::Dir, ..
                }) => {}
                Some(_) => return Err(format!("{at} exists and is not a directory")),
                None => {
                    self.nodes.insert(
                        at.clone(),
                        Node {
                            kind: Kind::Dir,
                            mode: DIR_MODE,
                            mtime: 0,
                        },
                    );
                }
            }
        }
        Ok(())
    }

    /// Inserts `node` at `path` (replacing a file or link there), creating the parents.
    pub fn put(&mut self, path: &str, node: Node) -> Result<(), String> {
        let path = clean(path).ok_or_else(|| format!("unsafe path {path:?}"))?;
        if let Some((parent, _)) = path.rsplit_once('/') {
            self.mkdir_all(parent)?;
        }
        if let Some(old) = self.nodes.get(&path) {
            match (&old.kind, &node.kind) {
                (Kind::Dir, Kind::Dir) => {}
                (Kind::Dir, _) => return Err(format!("{path} is a directory")),
                _ => {}
            }
        }
        self.nodes.insert(path, node);
        Ok(())
    }

    /// A regular file with `mode`, mtime 0.
    pub fn put_file(&mut self, path: &str, data: Vec<u8>, mode: u32) -> Result<(), String> {
        self.put(
            path,
            Node {
                kind: Kind::File(data),
                mode,
                mtime: 0,
            },
        )
    }

    /// Paths of the direct children of `dir` ("" for the root), sorted.
    pub fn children(&self, dir: &str) -> Vec<String> {
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        self.nodes
            .range(prefix.clone()..)
            .take_while(|(k, _)| k.starts_with(&prefix))
            .filter(|(k, _)| !k[prefix.len()..].contains('/'))
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// Bytes an entry takes as the earlier on-disk build counted them: a file's
    /// length, a link's target length, a directory the sum of what it holds.
    pub fn size(&self, path: &str) -> u64 {
        match self.get(path) {
            None => 0,
            Some(Node {
                kind: Kind::File(d),
                ..
            }) => d.len() as u64,
            Some(Node {
                kind: Kind::Symlink(t),
                ..
            }) => t.len() as u64,
            Some(Node {
                kind: Kind::Dir, ..
            }) => self.children(path).iter().map(|c| self.size(c)).sum(),
        }
    }

    /// Removes `path` and everything under it; returns the bytes it held ([`Tree::size`]).
    pub fn remove(&mut self, path: &str) -> Result<u64, String> {
        if !self.exists(path) {
            return Err(format!("{path}: not found"));
        }
        let bytes = self.size(path);
        let prefix = format!("{path}/");
        self.nodes
            .retain(|k, _| k != path && !k.starts_with(&prefix));
        Ok(bytes)
    }

    /// Moves every entry under `from` to the same place under `to` (which must not exist).
    pub fn graft(&mut self, sub: Tree, to: &str) -> Result<(), String> {
        if self.exists(to) {
            return Err(format!("{to} already exists"));
        }
        self.mkdir_all(to)?;
        if let Some(n) = self.nodes.get_mut(to) {
            n.mode = sub.root_mode;
            n.mtime = sub.root_mtime;
        }
        for (k, v) in sub.nodes {
            self.nodes.insert(format!("{to}/{k}"), v);
        }
        Ok(())
    }

    /// Writes the tree into the empty or missing directory `dir` (for inspection
    /// and for comparing with external tools). Modes as stored; mtimes are not set.
    #[cfg(unix)]
    pub fn write_to(&self, dir: &std::path::Path) -> Result<(), String> {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let e = |p: &std::path::Path, x: std::io::Error| format!("{}: {x}", p.display());
        std::fs::create_dir_all(dir).map_err(|x| e(dir, x))?;
        for (k, n) in &self.nodes {
            let p = dir.join(k);
            match &n.kind {
                Kind::Dir => std::fs::create_dir_all(&p).map_err(|x| e(&p, x))?,
                Kind::File(d) => std::fs::write(&p, d).map_err(|x| e(&p, x))?,
                Kind::Symlink(t) => symlink(t, &p).map_err(|x| e(&p, x))?,
            }
        }
        // Modes after the content, deepest first, so read-only directories do not block writes.
        for (k, n) in self.nodes.iter().rev() {
            if !matches!(n.kind, Kind::Symlink(_)) {
                let p = dir.join(k);
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(n.mode))
                    .map_err(|x| e(&p, x))?;
            }
        }
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(self.root_mode))
            .map_err(|x| e(dir, x))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_cleaned_or_refused() {
        assert_eq!(clean("./a/b/").as_deref(), Some("a/b"));
        assert_eq!(clean("/a").as_deref(), Some("a"));
        for bad in ["", ".", "a/../b", "a//b", "..", "a/."] {
            assert!(clean(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn put_children_size_remove() {
        let mut t = Tree::default();
        t.put_file("a/b/c", vec![1; 10], 0o644).unwrap();
        t.put_file("a/d", vec![1; 5], 0o755).unwrap();
        t.put(
            "a/l",
            Node {
                kind: Kind::Symlink("d".into()),
                mode: 0o777,
                mtime: 0,
            },
        )
        .unwrap();
        t.put_file("ab", vec![], 0o644).unwrap();
        assert_eq!(t.children(""), ["a", "ab"]);
        assert_eq!(t.children("a"), ["a/b", "a/d", "a/l"]);
        assert_eq!(t.size("a"), 16);
        assert!(t.put_file("a/b", vec![], 0o644).is_err(), "a directory");
        assert!(t.put_file("a/d/x", vec![], 0o644).is_err(), "under a file");
        assert_eq!(t.remove("a/b").unwrap(), 10);
        assert!(!t.exists("a/b/c"));
        assert!(t.exists("ab"));
    }
}
