//! Glob patterns over repository-relative file paths, as `review.collapsed_files`
//! writes them.
//!
//! A pattern without a `/` matches the file name at any depth (`*.lock` matches
//! `web/yarn.lock`). A pattern with a `/` matches the whole path, a leading `/`
//! being ignored. `?` matches one character and `*` any run of characters,
//! neither crossing a `/`. `**` matches any run of characters across
//! directories, and `**/` zero or more whole directories.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token {
    Literal(char),
    AnyChar,
    Star,
    DoubleStar,
    /// `**/`: nothing, or any run of characters ending in a `/`.
    Directories,
}

/// Whether `path` matches at least one of `patterns`.
pub fn matches_any(patterns: &[String], path: &str) -> bool {
    patterns.iter().any(|pattern| matches(pattern, path))
}

/// Whether `path` matches `pattern`.
pub fn matches(pattern: &str, path: &str) -> bool {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return false;
    }
    if pattern.contains('/') {
        let pattern = pattern.strip_prefix('/').unwrap_or(pattern);
        return matches_tokens(&tokenize(pattern), path);
    }
    let file_name = path.rsplit('/').next().unwrap_or(path);
    matches_tokens(&tokenize(pattern), file_name)
}

fn tokenize(pattern: &str) -> Vec<Token> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut tokens = Vec::with_capacity(chars.len());
    let mut idx = 0;
    while idx < chars.len() {
        match chars[idx] {
            '*' if chars.get(idx + 1) == Some(&'*') => {
                if chars.get(idx + 2) == Some(&'/') {
                    tokens.push(Token::Directories);
                    idx += 3;
                } else {
                    tokens.push(Token::DoubleStar);
                    idx += 2;
                }
            }
            '*' => {
                tokens.push(Token::Star);
                idx += 1;
            }
            '?' => {
                tokens.push(Token::AnyChar);
                idx += 1;
            }
            c => {
                tokens.push(Token::Literal(c));
                idx += 1;
            }
        }
    }
    tokens
}

/// Dynamic programming over (token, character) suffixes, so patterns with
/// many stars stay linear in the product of the two lengths instead of
/// backtracking exponentially.
fn matches_tokens(tokens: &[Token], path: &str) -> bool {
    let chars: Vec<char> = path.chars().collect();
    let width = chars.len() + 1;
    let mut next_row = vec![false; width];
    next_row[chars.len()] = true;
    for token in tokens.iter().rev() {
        let mut row = vec![false; width];
        let mut directory_end_ahead = false;
        for idx in (0..width).rev() {
            let current = chars.get(idx).copied();
            row[idx] = match *token {
                Token::Literal(expected) => current == Some(expected) && next_row[idx + 1],
                Token::AnyChar => current.is_some_and(|c| c != '/') && next_row[idx + 1],
                Token::Star => next_row[idx] || (current.is_some_and(|c| c != '/') && row[idx + 1]),
                Token::DoubleStar => next_row[idx] || (current.is_some() && row[idx + 1]),
                Token::Directories => {
                    if current == Some('/') && next_row[idx + 1] {
                        directory_end_ahead = true;
                    }
                    next_row[idx] || directory_end_ahead
                }
            };
        }
        next_row = row;
    }
    next_row[0]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pattern_without_a_slash_matches_the_file_name_at_any_depth() {
        assert!(matches("*.lock", "Cargo.lock"));
        assert!(matches("*.lock", "web/app/yarn.lock"));
        assert!(matches("package-lock.json", "frontend/package-lock.json"));
        assert!(!matches("*.lock", "Cargo.lock.bak"));
        assert!(!matches(
            "package-lock.json",
            "frontend/package-lock.json.orig"
        ));
    }

    #[test]
    fn a_pattern_with_a_slash_matches_the_whole_path() {
        assert!(matches("src/gen/*.rs", "src/gen/api.rs"));
        assert!(matches("/src/gen/*.rs", "src/gen/api.rs"));
        assert!(!matches("src/gen/*.rs", "other/src/gen/api.rs"));
        assert!(!matches("src/gen/*.rs", "src/gen/nested/api.rs"));
    }

    #[test]
    fn a_double_star_crosses_directories_and_a_single_star_does_not() {
        assert!(matches("vendor/**", "vendor/a/b/c.go"));
        assert!(!matches("vendor/*", "vendor/a/b/c.go"));
        assert!(matches("**/generated/**", "generated/types.ts"));
        assert!(matches("**/generated/**", "web/src/generated/types.ts"));
        assert!(!matches("**/generated/**", "web/src/notgenerated/types.ts"));
        assert!(matches("docs/**.md", "docs/guide/intro.md"));
    }

    #[test]
    fn a_question_mark_matches_one_character_other_than_a_slash() {
        assert!(matches("v?.json", "v1.json"));
        assert!(!matches("v?.json", "v10.json"));
        assert!(!matches("a?b", "a/b"));
    }

    #[test]
    fn a_blank_pattern_matches_nothing() {
        assert!(!matches("", "Cargo.lock"));
        assert!(!matches("   ", "Cargo.lock"));
    }

    #[test]
    fn matches_any_is_true_when_one_pattern_matches() {
        let patterns = vec!["*.min.js".to_string(), "go.sum".to_string()];
        assert!(matches_any(&patterns, "pkg/go.sum"));
        assert!(!matches_any(&patterns, "src/main.go"));
        assert!(!matches_any(&[], "go.sum"));
    }
}
