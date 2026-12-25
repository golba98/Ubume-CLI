//! The folders skills are read from. Reference: `dsh-skill-filesystem`, and `dsh-skill` for
//! which of two skills of one name wins.
//!
//! The harness watches the folders and keeps what it read; here they are read again for every
//! look.

use std::io;

use ubume_core::Host;

use super::header::{self, Header};
use crate::fs::{self, FsError, FsErrorCode, local};

/// A skill that was read.
#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    pub header: Header,
    /// The folder the paths in its text start from.
    pub directory: String,
    /// Which kind of folder it comes from, such as `user-agents`.
    pub source: &'static str,
}

/// The skills there are for one working folder.
#[derive(Debug, Default)]
pub struct Snapshot {
    /// One per name, sorted by it.
    pub skills: Vec<Skill>,
    /// False when something could not be read. No skill is then listed.
    pub complete: bool,
}

/// Something could not be read.
struct Unread;

struct Root {
    path: String,
    source: &'static str,
    /// A folder `.system` in it is not a skill.
    skip_system: bool,
    /// Read past the file service of the harness, as Node reads.
    bundled: bool,
}

/// Where the skills are.
pub struct Sources {
    host: Host,
    dsh_home: String,
}

impl Sources {
    /// `dsh_home` is the harness home Ubume made.
    pub fn new(host: &Host, dsh_home: &str) -> Sources {
        Sources {
            host: host.clone(),
            dsh_home: dsh_home.to_string(),
        }
    }

    /// Reads the skills of the session that works in `cwd`.
    pub fn snapshot(&self, cwd: Option<&str>) -> Snapshot {
        // The roots are in the order of their rank, so the first skill of a name wins.
        let mut skills: Vec<Skill> = Vec::new();
        for root in self.roots(cwd) {
            match self.discover(&root) {
                Ok(found) => skills.extend(found),
                Err(Unread) => return Snapshot::default(),
            }
        }
        skills.sort_by(|left, right| left.header.name.cmp(&right.header.name));
        skills.dedup_by(|later, first| later.header.name == first.header.name);
        Snapshot {
            skills,
            complete: true,
        }
    }

    fn roots(&self, cwd: Option<&str>) -> Vec<Root> {
        let host = &self.host;
        let resolve = |path: &str| host.flavor().resolve(&host.cwd, &[path]);
        let root = |path, source| Root {
            path,
            source,
            skip_system: false,
            bundled: false,
        };
        let mut roots = Vec::new();
        if let Some(cwd) = cwd {
            let project = self.project_root(&resolve(cwd));
            for (folder, source) in [(".dsh", "project-dsh"), (".agents", "project-agents")] {
                roots.push(root(host.join(&[&project, folder, "skills"]), source));
            }
        }
        let home = match self.dsh_home.as_str() {
            "~" => host.home.clone(),
            path if path.starts_with("~/") || path.starts_with("~\\") => {
                host.join(&[&host.home, &path[2..]])
            }
            path => path.to_string(),
        };
        roots.push(Root {
            skip_system: true,
            ..root(host.join(&[&resolve(&home), "skills"]), "user-dsh")
        });
        let agents = match host.env.get("DSH_AGENTS_HOME") {
            Some(path) => path.to_string(),
            None => host.join(&[&host.home, ".agents"]),
        };
        roots.push(root(
            host.join(&[&resolve(&agents), "skills"]),
            "user-agents",
        ));
        if let Some(path) = host.env.get("DSH_BUNDLED_SKILL_DIR") {
            roots.push(Root {
                bundled: true,
                ..root(resolve(path), "bundled")
            });
        }
        roots
    }

    /// The nearest folder from `start` upwards that holds a `.git`, else `start`.
    fn project_root(&self, start: &str) -> String {
        let mut current = start.to_string();
        loop {
            let marker = self.host.join(&[&current, ".git"]);
            let found = fs::resolve(&self.host, start, &marker)
                .and_then(|target| local::probe(&target.key));
            if found.is_ok_and(|found| found.is_some()) {
                return current;
            }
            let parent = self.host.flavor().dirname(&current);
            if parent == current {
                return start.to_string();
            }
            current = parent.to_string();
        }
    }

    /// The skills of one folder: each folder in it with a `SKILL.md`, and each `.md` file.
    fn discover(&self, root: &Root) -> Result<Vec<Skill>, Unread> {
        let mut entries = if root.bundled {
            self.list_as_node(&root.path)?
        } else {
            self.list(&root.path)?
        };
        entries.sort_by(|left, right| ubume_text::js::locale_compare(&left.0, &right.0));
        let mut skills = Vec::new();
        for (name, is_dir) in entries {
            if root.skip_system && name == ".system" {
                continue;
            }
            let path = self.host.join(&[&root.path, &name]);
            let (file, directory) = if is_dir {
                (self.host.join(&[&path, "SKILL.md"]), path)
            } else if name.ends_with(".md") {
                (path, root.path.clone())
            } else {
                continue;
            };
            let text = if root.bundled {
                read_as_node(&file)?
            } else {
                self.read(&file)?
            };
            if let Some(header) = text.as_deref().and_then(header::parse) {
                skills.push(Skill {
                    header,
                    directory,
                    source: root.source,
                });
            }
        }
        Ok(skills)
    }

    /// The folders and files of a folder, links followed: each name and whether it is a folder.
    fn list(&self, path: &str) -> Result<Vec<(String, bool)>, Unread> {
        let entries = fs::resolve(&self.host, &self.host.cwd, path)
            .and_then(|target| local::list_dir(&self.host, &target));
        match entries {
            Ok(entries) => Ok(entries
                .into_iter()
                .filter(|entry| entry.is_dir || entry.is_file)
                .map(|entry| (entry.name, entry.is_dir))
                .collect()),
            Err(error) if is_absent(&error) => Ok(Vec::new()),
            Err(_) => Err(Unread),
        }
    }

    fn list_as_node(&self, path: &str) -> Result<Vec<(String, bool)>, Unread> {
        let entries = match std::fs::read_dir(path) {
            Ok(entries) => entries,
            Err(error) if leads_nowhere(&error) => return Ok(Vec::new()),
            Err(_) => return Err(Unread),
        };
        let mut found = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|_| Unread)?;
            // A link that cannot be followed is passed over.
            let Ok(metadata) = std::fs::metadata(entry.path()) else {
                continue;
            };
            if metadata.is_dir() || metadata.is_file() {
                let name = entry.file_name().to_string_lossy().into_owned();
                found.push((name, metadata.is_dir()));
            }
        }
        Ok(found)
    }

    /// The text of a skill file; None for one that is not there or is not text.
    fn read(&self, path: &str) -> Result<Option<String>, Unread> {
        let text = fs::resolve(&self.host, &self.host.cwd, path).and_then(|target| {
            match local::probe(&target.key)? {
                Some(found) if found.is_file => local::read_text(&target).map(Some),
                _ => Ok(None),
            }
        });
        match text {
            Ok(text) => Ok(text),
            Err(error) if is_absent(&error) || error.code == FsErrorCode::NotText => Ok(None),
            Err(_) => Err(Unread),
        }
    }
}

/// `readFile` with `utf8`: a byte order mark stays, and what is not UTF-8 is replaced.
fn read_as_node(path: &str) -> Result<Option<String>, Unread> {
    match std::fs::metadata(path) {
        // Reading a pipe would wait for ever.
        Ok(metadata) if !metadata.is_file() => Err(Unread),
        Ok(_) => match std::fs::read(path) {
            Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
            Err(error) if leads_nowhere(&error) => Ok(None),
            Err(_) => Err(Unread),
        },
        Err(error) if leads_nowhere(&error) => Ok(None),
        Err(_) => Err(Unread),
    }
}

fn leads_nowhere(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

fn is_absent(error: &FsError) -> bool {
    matches!(
        error.code,
        FsErrorCode::NotFound | FsErrorCode::NotDirectory
    )
}
