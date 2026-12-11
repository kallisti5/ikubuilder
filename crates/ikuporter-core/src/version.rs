//! Version comparison matching HaikuPorter's semantics.
//!
//! HaikuPorts versions may contain a pre-release suffix separated by `~`
//! (for example `1.2.3~rc1`). A version without a suffix sorts *after* the
//! same version with a suffix.

use std::cmp::Ordering;

/// Compare two strings naturally, treating digit runs as numbers and text
/// case-insensitively.
pub fn natural_cmp(left: &str, right: &str) -> Ordering {
    let left = tokenize(left);
    let right = tokenize(right);
    left.cmp(&right)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Token {
    Number(u128),
    Text(String),
}

fn tokenize(value: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut current_is_number = None;

    let flush = |tokens: &mut Vec<Token>, current: &mut String, is_number: Option<bool>| {
        if current.is_empty() {
            return;
        }
        match is_number {
            Some(true) => {
                let text = current.trim_start_matches('0');
                let text = if text.is_empty() { "0" } else { text };
                match text.parse::<u128>() {
                    Ok(number) => tokens.push(Token::Number(number)),
                    Err(_) => tokens.push(Token::Number(u128::MAX)),
                }
            }
            _ => tokens.push(Token::Text(current.to_ascii_lowercase())),
        }
        current.clear();
    };

    for c in value.chars() {
        let is_number = c.is_ascii_digit();
        if current_is_number.is_some() && current_is_number != Some(is_number) {
            flush(&mut tokens, &mut current, current_is_number);
        }
        current_is_number = Some(is_number);
        current.push(c);
    }
    flush(&mut tokens, &mut current, current_is_number);
    tokens
}

/// Compare bare versions (without pre-release suffix), segment by segment.
pub fn bare_version_cmp(left: &str, right: &str) -> Ordering {
    let left: Vec<&str> = left.split('.').collect();
    let right: Vec<&str> = right.split('.').collect();

    for (l, r) in left.iter().zip(right.iter()) {
        let ordering = natural_cmp(l, r);
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    left.len().cmp(&right.len())
}

/// Compare two versions that may contain a `~` pre-release suffix.
pub fn version_cmp(left: &str, right: &str) -> Ordering {
    let (left_base, left_pre) = split_prerelease(left);
    let (right_base, right_pre) = split_prerelease(right);

    let ordering = bare_version_cmp(left_base, right_base);
    if ordering != Ordering::Equal {
        return ordering;
    }

    match (left_pre, right_pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(l), Some(r)) => natural_cmp(l, r),
    }
}

fn split_prerelease(value: &str) -> (&str, Option<&str>) {
    match value.split_once('~') {
        Some((base, pre)) => (base, Some(pre)),
        None => (value, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    #[test]
    fn natural_numbers() {
        assert_eq!(natural_cmp("2", "10"), Ordering::Less);
        assert_eq!(natural_cmp("file2", "file10"), Ordering::Less);
        assert_eq!(natural_cmp("ABC", "abc"), Ordering::Equal);
    }

    #[test]
    fn bare_versions() {
        assert_eq!(bare_version_cmp("1.2", "1.10"), Ordering::Less);
        assert_eq!(bare_version_cmp("1.2", "1.2.0"), Ordering::Less);
        assert_eq!(bare_version_cmp("1.2.0", "1.2"), Ordering::Greater);
    }

    #[test]
    fn prereleases_sort_before_releases() {
        assert_eq!(version_cmp("1.0~rc1", "1.0"), Ordering::Less);
        assert_eq!(version_cmp("1.0", "1.0~rc1"), Ordering::Greater);
        assert_eq!(version_cmp("1.0~rc1", "1.0~rc2"), Ordering::Less);
        assert_eq!(version_cmp("1.0", "1.0"), Ordering::Equal);
    }
}
