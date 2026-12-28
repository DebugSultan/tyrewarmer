//! Brings the cache folder in line with the source folder, after either changed on its own.
//!
//! The rules, in order of importance:
//! 1. a file the user created or modified in the cache is never touched;
//! 2. a file the user deleted from the cache does not come back;
//! 3. a file that changed on the source is read again.

use crate::paths::{key, parent};
use std::collections::{HashMap, HashSet};

/// Identity of a version of a source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    pub size: u64,
    /// Windows file time.
    pub modified: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known {
    /// Version of the source file the placeholder was made from.
    pub version: Version,
    /// Where the placeholder is in the cache, or `None` once the user deleted or replaced it.
    pub place: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cached {
    /// Placeholder with the same content as the source, whether on disk or not.
    Clean,
    /// Placeholder modified by a program.
    Modified,
    /// Ordinary file, created in the cache.
    Local,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Create the placeholder.
    Create,
    /// Drop the cached data and take the new version.
    Refresh { place: String },
    /// The source file is gone: delete the untouched placeholder.
    Remove { place: String },
    /// Record that the user deleted or replaced the file.
    MarkDeleted,
    /// Record an existing placeholder that is missing from the records.
    Adopt { place: String },
    /// Forget the source file: it does not exist any more.
    Forget,
    /// Changed on both sides. The version in the cache wins and is only reported.
    Conflict { place: String },
}

#[derive(Debug, Default)]
pub struct Source {
    /// Files by [`key`], with their path in the original case.
    pub files: HashMap<String, (String, Version)>,
    /// Folders ([`key`]) that could not be listed: nothing can be concluded about their content.
    pub unreadable: HashSet<String>,
}

impl Source {
    fn may_exist_unseen(&self, rel_key: &str) -> bool {
        let mut dir = parent(rel_key);
        loop {
            if self.unreadable.contains(dir) {
                return true;
            }
            if dir.is_empty() {
                return false;
            }
            dir = parent(dir);
        }
    }
}

/// What to do for every source file ([`key`]) that needs something. `known` is indexed by the key
/// of the source file, `cached` by the key of the place in the cache.
pub fn reconcile(known: &HashMap<String, Known>, source: &Source, cached: &HashMap<String, Cached>) -> Vec<(String, Action)> {
    let at = |place: &str| cached.get(&key(place)).copied();
    let mut out: Vec<(String, Action)> = Vec::new();
    for (k, (path, version)) in &source.files {
        let action = match known.get(k) {
            None => match at(path) {
                None => Action::Create,
                // The records were lost: the data may be of an older version, so read it again.
                Some(Cached::Clean) => Action::Refresh { place: path.clone() },
                Some(Cached::Modified) => Action::Adopt { place: path.clone() },
                Some(Cached::Local) => Action::MarkDeleted,
            },
            Some(Known { place: None, .. }) => continue,
            Some(Known { place: Some(place), version: old }) => match at(place) {
                None | Some(Cached::Local) => Action::MarkDeleted,
                Some(_) if old == version => continue,
                Some(Cached::Clean) => Action::Refresh { place: place.clone() },
                Some(Cached::Modified) => Action::Conflict { place: place.clone() },
            },
        };
        out.push((k.clone(), action));
    }
    for (k, old) in known {
        if source.files.contains_key(k) || source.may_exist_unseen(k) {
            continue;
        }
        let action = match &old.place {
            Some(place) if at(place) == Some(Cached::Clean) => Action::Remove { place: place.clone() },
            _ => Action::Forget,
        };
        out.push((k.clone(), action));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const V1: Version = Version { size: 10, modified: 1 };
    const V2: Version = Version { size: 10, modified: 2 };

    fn run(known: &[(&str, Version, Option<&str>)], source: &[(&str, Version)], cached: &[(&str, Cached)], unreadable: &[&str]) -> Vec<(String, Action)> {
        let known = known.iter().map(|(k, version, p)| (key(k), Known { version: *version, place: p.map(Into::into) })).collect();
        let source = Source {
            files: source.iter().map(|(p, v)| (key(p), (p.to_string(), *v))).collect(),
            unreadable: unreadable.iter().map(|d| key(d)).collect(),
        };
        reconcile(&known, &source, &cached.iter().map(|(p, c)| (key(p), *c)).collect())
    }
    fn one(action: Action) -> Vec<(String, Action)> {
        vec![("a\\f".into(), action)]
    }
    fn place(p: &str) -> String {
        p.into()
    }

    #[test]
    fn nothing_to_do_when_nothing_changed() {
        assert!(run(&[("a\\f", V1, Some("A\\F"))], &[("A\\F", V1)], &[("a\\f", Cached::Clean)], &[]).is_empty());
        assert!(run(&[("a\\f", V1, Some("a\\f"))], &[("a\\f", V1)], &[("a\\f", Cached::Modified)], &[]).is_empty());
    }

    #[test]
    fn new_source_file_is_created() {
        assert_eq!(run(&[], &[("A\\f", V1)], &[], &[]), one(Action::Create));
    }

    #[test]
    fn changed_source_file_is_refreshed_only_if_untouched_in_cache() {
        let known = [("a\\f", V1, Some("a\\f"))];
        assert_eq!(run(&known, &[("a\\f", V2)], &[("a\\f", Cached::Clean)], &[]), one(Action::Refresh { place: place("a\\f") }));
        assert_eq!(run(&known, &[("a\\f", V2)], &[("a\\f", Cached::Modified)], &[]), one(Action::Conflict { place: place("a\\f") }));
    }

    #[test]
    fn deleted_or_replaced_in_cache_stays_that_way() {
        let known = [("a\\f", V1, Some("a\\f"))];
        assert_eq!(run(&known, &[("a\\f", V1)], &[], &[]), one(Action::MarkDeleted));
        assert_eq!(run(&known, &[("a\\f", V2)], &[("a\\f", Cached::Local)], &[]), one(Action::MarkDeleted));
        assert!(run(&[("a\\f", V1, None)], &[("a\\f", V2)], &[], &[]).is_empty());
        assert!(run(&[("a\\f", V1, None)], &[("a\\f", V1)], &[("a\\f", Cached::Local)], &[]).is_empty());
    }

    #[test]
    fn renamed_placeholder_follows_its_source() {
        let known = [("a\\f", V1, Some("b\\g"))];
        assert!(run(&known, &[("a\\f", V1)], &[("b\\g", Cached::Clean)], &[]).is_empty());
        assert_eq!(run(&known, &[("a\\f", V2)], &[("b\\g", Cached::Clean)], &[]), one(Action::Refresh { place: place("b\\g") }));
    }

    #[test]
    fn gone_from_source_removes_only_untouched_placeholders() {
        let known = [("a\\f", V1, Some("a\\f"))];
        assert_eq!(run(&known, &[], &[("a\\f", Cached::Clean)], &[]), one(Action::Remove { place: place("a\\f") }));
        for kept in [Cached::Modified, Cached::Local] {
            assert_eq!(run(&known, &[], &[("a\\f", kept)], &[]), one(Action::Forget));
        }
        assert_eq!(run(&[("a\\f", V1, None)], &[], &[], &[]), one(Action::Forget));
    }

    #[test]
    fn an_unreadable_source_folder_never_causes_deletions() {
        let known = [("a\\b\\f", V1, Some("a\\b\\f"))];
        for unreadable in ["", "a", "a\\b"] {
            assert!(run(&known, &[], &[("a\\b\\f", Cached::Clean)], &[unreadable]).is_empty(), "{unreadable:?}");
        }
        assert_eq!(run(&known, &[], &[("a\\b\\f", Cached::Clean)], &["a\\c"]).len(), 1);
    }

    #[test]
    fn lost_records_never_lose_user_data() {
        let source = [("a\\f", V1)];
        assert_eq!(run(&[], &source, &[("a\\f", Cached::Modified)], &[]), one(Action::Adopt { place: place("a\\f") }));
        assert_eq!(run(&[], &source, &[("a\\f", Cached::Local)], &[]), one(Action::MarkDeleted));
        assert_eq!(run(&[], &source, &[("a\\f", Cached::Clean)], &[]), one(Action::Refresh { place: place("a\\f") }));
    }
}
