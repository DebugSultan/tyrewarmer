//! Groups of files that are used together, such as one car or one track.
//!
//! Opening the file that defines a group (its 3D model) is a strong hint that the rest of the
//! folder is about to be read, so the rest is queued right away in disk order.

use crate::paths;
use globset::{GlobBuilder, GlobMatcher, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupConfig {
    /// Folders that form a group, relative to the source: `content/cars/*`.
    pub folder: String,
    /// Files, relative to the group folder, whose opening starts the prefetch.
    #[serde(default = "all")]
    pub trigger: Vec<String>,
    /// Files, relative to the group folder, that are never prefetched.
    #[serde(default)]
    pub exclude: Vec<String>,
}

fn all() -> Vec<String> {
    vec!["**".into()]
}

#[derive(Debug)]
struct Rule {
    folder: Vec<GlobMatcher>,
    trigger: GlobSet,
    exclude: GlobSet,
}

#[derive(Debug, Default)]
pub struct Groups {
    rules: Vec<Rule>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// Relative path of the group folder, in the case used by the opened file.
    pub folder: String,
    rule: usize,
}

fn glob(pattern: &str) -> Result<globset::Glob, globset::Error> {
    GlobBuilder::new(&pattern.replace('\\', "/")).case_insensitive(true).literal_separator(true).build()
}

fn set(patterns: &[String]) -> Result<GlobSet, globset::Error> {
    let mut b = GlobSetBuilder::new();
    for p in patterns {
        b.add(glob(p)?);
    }
    b.build()
}

impl Groups {
    pub fn new(configs: &[GroupConfig]) -> Result<Self, globset::Error> {
        let rules = configs
            .iter()
            .map(|c| {
                let folder = c.folder.replace('\\', "/");
                let folder = folder.split('/').filter(|p| !p.is_empty()).map(|p| Ok(glob(p)?.compile_matcher())).collect::<Result<_, globset::Error>>()?;
                Ok(Rule { folder, trigger: set(&c.trigger)?, exclude: set(&c.exclude)? })
            })
            .collect::<Result<_, globset::Error>>()?;
        Ok(Self { rules })
    }

    fn split<'a>(rule: &Rule, rel: &'a str) -> Option<(&'a str, String)> {
        let mut end = 0;
        let mut parts = rel.split('\\');
        for (i, matcher) in rule.folder.iter().enumerate() {
            let part = parts.next()?;
            if !matcher.is_match(part) {
                return None;
            }
            end += part.len() + usize::from(i > 0);
        }
        let inner = rel.get(end..)?.strip_prefix('\\')?;
        (!inner.is_empty() && end > 0).then(|| (&rel[..end], inner.replace('\\', "/")))
    }

    /// The group whose prefetch must start because `rel` was opened, if any.
    pub fn triggered_by(&self, rel: &str) -> Option<Hit> {
        self.rules.iter().enumerate().find_map(|(rule, r)| {
            let (folder, inner) = Self::split(r, rel)?;
            r.trigger.is_match(&inner).then(|| Hit { folder: folder.to_string(), rule })
        })
    }

    /// Whether `rel` belongs to the group of `hit` and may be prefetched.
    pub fn includes(&self, hit: &Hit, rel: &str) -> bool {
        let rule = &self.rules[hit.rule];
        Self::split(rule, rel).is_some_and(|(folder, inner)| paths::key(folder) == paths::key(&hit.folder) && !rule.exclude.is_match(&inner))
    }
}

/// Rules for Assetto Corsa.
///
/// Content Manager reads `ui/` and the previews of *every* car and track just to show its lists:
/// those files must never start the prefetch, or browsing the menu would copy the whole library.
pub fn assetto_corsa() -> Vec<GroupConfig> {
    let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    vec![
        GroupConfig { folder: "content/cars/*".into(), trigger: v(&["*.kn5", "sfx/*.bank"]), exclude: v(&["ui/**", "**/preview.*", "**/*.psd"]) },
        GroupConfig { folder: "content/tracks/*".into(), trigger: v(&["*.kn5"]), exclude: v(&["ui/**", "**/*.psd"]) },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ac() -> Groups {
        Groups::new(&assetto_corsa()).unwrap()
    }

    #[test]
    fn opening_a_model_triggers_its_own_folder_only() {
        let g = ac();
        let hit = g.triggered_by("content\\cars\\ks_ferrari_488\\ferrari.kn5").unwrap();
        assert_eq!(hit.folder, "content\\cars\\ks_ferrari_488");
        assert!(g.includes(&hit, "content\\cars\\ks_ferrari_488\\skins\\red\\body.dds"));
        assert!(g.includes(&hit, "Content\\Cars\\KS_FERRARI_488\\data.acd"));
        assert!(!g.includes(&hit, "content\\cars\\ks_ferrari_488_gt3\\x.kn5"));
        assert!(!g.includes(&hit, "content\\tracks\\monza\\monza.kn5"));
    }

    #[test]
    fn browsing_the_menu_does_not_trigger() {
        let g = ac();
        for p in [
            "content\\cars\\a\\ui\\ui_car.json",
            "content\\cars\\a\\skins\\red\\preview.jpg",
            "content\\cars\\a\\skins\\red\\livery.png",
            "content\\cars\\a\\data.acd",
            "content\\tracks\\monza\\ui\\ui_track.json",
            "content\\cars\\readme.kn5",
            "acs.exe",
        ] {
            assert_eq!(g.triggered_by(p), None, "{p}");
        }
    }

    #[test]
    fn excluded_files_are_not_prefetched() {
        let g = ac();
        let hit = g.triggered_by("content\\cars\\a\\A.KN5").unwrap();
        assert!(!g.includes(&hit, "content\\cars\\a\\ui\\badge.png"));
        assert!(!g.includes(&hit, "content\\cars\\a\\skins\\red\\Preview.JPG"));
    }

    #[test]
    fn bad_patterns_are_reported() {
        assert!(Groups::new(&[GroupConfig { folder: "a/[".into(), trigger: vec![], exclude: vec![] }]).is_err());
    }
}
