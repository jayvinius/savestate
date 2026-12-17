use super::*;
use glob::{MatchOptions, Pattern};
pub struct Rules(Vec<(Pattern, bool, bool, bool)>);
impl Rules {
    pub fn load(root: &Path) -> Result<Self> {
        let file = safe(root, ".vcsignore")?;
        let mut patterns = vec![];
        if file.try_exists()? {
            for line in fs::read_to_string(file)?.lines().map(str::trim) {
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let include = line.starts_with('!');
                let text = line.strip_prefix('!').unwrap_or(line);
                let pattern = text.trim_matches('/');
                ensure!(!pattern.is_empty(), "invalid .vcsignore rule");
                patterns.push((
                    Pattern::new(pattern)?,
                    text.starts_with('/') || pattern.contains('/'),
                    text.ends_with('/'),
                    include,
                ));
            }
        }
        Ok(Self(patterns))
    }
    pub fn ignored(&self, k: &str) -> bool {
        if k == ".vcsignore" {
            return false;
        }
        let mut ignored = false;
        let options = MatchOptions {
            require_literal_separator: true,
            ..MatchOptions::new()
        };
        for (rule, rooted, dir, include) in &self.0 {
            let paths = k
                .match_indices('/')
                .map(|(i, _)| &k[..i])
                .chain((!*dir).then_some(k));
            for path in paths {
                let text = if *rooted {
                    path
                } else {
                    path.rsplit('/').next().unwrap()
                };
                if rule.matches_with(text, options) {
                    ignored = !*include;
                    break;
                }
            }
        }
        ignored
    }
}
