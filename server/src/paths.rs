//! Path rules. `normalize` and `overlaps` must match coordbot/protocol.py (shared/path_cases.json).

const ROBLOX: &str = "roblox:";
pub const MAX_PATHS: usize = 500;
pub const MAX_PATH_CHARS: usize = 240;

pub fn normalize(raw: &str) -> String {
    let p = raw.trim().replace('\\', "/");
    if p.get(..ROBLOX.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(ROBLOX))
    {
        let rest = p[ROBLOX.len()..].trim().trim_matches('.');
        return format!("{ROBLOX}{rest}");
    }
    let mut p = p.as_str();
    while let Some(rest) = p.strip_prefix("./") {
        p = rest;
    }
    if p.chars().count() > 1 {
        p = p.trim_end_matches('/');
    }
    p.to_string()
}

/// Equal, or one contains the other (a folder, or a Roblox parent).
pub fn overlaps(a: &str, b: &str) -> bool {
    let roblox = a.starts_with(ROBLOX);
    if roblox != b.starts_with(ROBLOX) {
        return false;
    }
    let sep = if roblox { '.' } else { '/' };
    a == b || is_inside(a, b, sep) || is_inside(b, a, sep)
}

/// A release of a path frees that path and everything inside it, never its parent.
pub fn release_covers(released: &str, locked: &str) -> bool {
    released == locked || (overlaps(released, locked) && locked.starts_with(released))
}

fn is_inside(child: &str, parent: &str, sep: char) -> bool {
    child
        .strip_prefix(parent)
        .is_some_and(|rest| rest.starts_with(sep))
}

/// Normalizes and checks a request's paths. Stricter than the Discord version: a path that can't
/// be compared with a teammate's (absolute, or with `..` in it) would lock nothing without warning.
pub fn clean(raw: &[String]) -> Result<Vec<String>, String> {
    if raw.len() > MAX_PATHS {
        return Err(format!("too many paths (max {MAX_PATHS})"));
    }
    let mut out: Vec<String> = Vec::with_capacity(raw.len());
    for r in raw {
        let p = normalize(r);
        if p.is_empty() || p == ROBLOX {
            return Err("empty path".into());
        }
        if p.chars().count() > MAX_PATH_CHARS {
            return Err(format!(
                "a path is too long (max {MAX_PATH_CHARS} characters)"
            ));
        }
        if p.chars().any(char::is_control) {
            return Err("a path contains control characters".into());
        }
        if !p.starts_with(ROBLOX) {
            let drive = p.as_bytes().get(1) == Some(&b':') && p.as_bytes()[0].is_ascii_alphabetic();
            if drive || p.split('/').any(|s| matches!(s, "" | "." | "..")) {
                return Err(format!(
                    "{p:?} must be relative to the repository, without `.`, `..` or empty parts"
                ));
            }
        }
        if !out.contains(&p) {
            out.push(p);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct Cases {
        normalize: Vec<(String, String)>,
        overlaps: Vec<(String, String, bool)>,
        server_rejects: Vec<String>,
    }

    fn cases() -> Cases {
        serde_json::from_str(include_str!("../../shared/path_cases.json")).unwrap()
    }

    #[test]
    fn matches_python() {
        let cases = cases();
        for (raw, want) in &cases.normalize {
            assert_eq!(&normalize(raw), want, "normalize({raw:?})");
        }
        for (a, b, want) in &cases.overlaps {
            assert_eq!(overlaps(a, b), *want, "overlaps({a:?}, {b:?})");
            assert_eq!(overlaps(b, a), *want, "overlaps({b:?}, {a:?})");
        }
    }

    #[test]
    fn rejects_paths_that_cannot_be_compared() {
        for raw in cases().server_rejects {
            assert!(
                clean(std::slice::from_ref(&raw)).is_err(),
                "should reject {raw:?}"
            );
        }
        assert!(clean(&["a".repeat(241)]).is_err());
        assert_eq!(clean(&["./a".into(), "a".into()]).unwrap(), ["a"]);
    }

    #[test]
    fn release_frees_children_only() {
        assert!(release_covers("src", "src/a"));
        assert!(!release_covers("src/a", "src"));
        assert!(!release_covers("src", "src2"));
    }
}
