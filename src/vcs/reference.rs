use std::fmt;
use std::str::FromStr;

use thiserror::Error;

/// Parsed CLI/compare commit specification. Omitted range endpoints (`None`)
/// are resolved against the active VCS backend's working-copy parent (`HEAD` or `@-`).
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum CommitReference {
    Single(String),
    Range {
        from: Option<String>,
        to: Option<String>,
    },
    TripleDots {
        from: Option<String>,
        to: Option<String>,
    },
    /// Range from a ref to the working tree (`<from>..-`).
    RangeToWorkingTree {
        from: Option<String>,
    },
    /// Range from the merge base of a ref and the working-copy parent to the
    /// working tree (`<from>...-`).
    MergeBaseToWorkingTree {
        from: Option<String>,
    },
}

impl CommitReference {
    pub fn resolve_endpoint<'a>(endpoint: Option<&'a str>, default_parent: &'a str) -> &'a str {
        endpoint.unwrap_or(default_parent)
    }
}

impl fmt::Display for CommitReference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Single(s) => f.write_str(s),
            Self::Range { from, to } => write!(
                f,
                "{}..{}",
                from.as_deref().unwrap_or(""),
                to.as_deref().unwrap_or("")
            ),
            Self::TripleDots { from, to } => write!(
                f,
                "{}...{}",
                from.as_deref().unwrap_or(""),
                to.as_deref().unwrap_or("")
            ),
            Self::RangeToWorkingTree { from } => {
                write!(f, "{}..-", from.as_deref().unwrap_or(""))
            }
            Self::MergeBaseToWorkingTree { from } => {
                write!(f, "{}...-", from.as_deref().unwrap_or(""))
            }
        }
    }
}

#[derive(Debug, Error)]
pub enum ReferenceParseError {
    #[error("empty reference string")]
    Empty,
}

fn non_empty(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

impl FromStr for CommitReference {
    type Err = ReferenceParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.is_empty() {
            return Err(ReferenceParseError::Empty);
        }

        if let Some((from, to)) = s.split_once("...") {
            let from = non_empty(from);
            if to == "-" {
                return Ok(Self::MergeBaseToWorkingTree { from });
            }
            Ok(Self::TripleDots {
                from,
                to: non_empty(to),
            })
        } else if let Some((from, to)) = s.split_once("..") {
            let from = non_empty(from);
            if to == "-" {
                return Ok(Self::RangeToWorkingTree { from });
            }
            Ok(Self::Range {
                from,
                to: non_empty(to),
            })
        } else {
            Ok(Self::Single(s.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_reference_parsing_and_display_roundtrip() {
        let cases = [
            ("HEAD", CommitReference::Single("HEAD".to_string()), "HEAD"),
            (
                "main..feature",
                CommitReference::Range {
                    from: Some("main".to_string()),
                    to: Some("feature".to_string()),
                },
                "main..feature",
            ),
            (
                "develop..",
                CommitReference::Range {
                    from: Some("develop".to_string()),
                    to: None,
                },
                "develop..",
            ),
            (
                "..feature",
                CommitReference::Range {
                    from: None,
                    to: Some("feature".to_string()),
                },
                "..feature",
            ),
            (
                "main...feature",
                CommitReference::TripleDots {
                    from: Some("main".to_string()),
                    to: Some("feature".to_string()),
                },
                "main...feature",
            ),
            (
                "main..-",
                CommitReference::RangeToWorkingTree {
                    from: Some("main".to_string()),
                },
                "main..-",
            ),
            (
                "..-",
                CommitReference::RangeToWorkingTree { from: None },
                "..-",
            ),
            (
                "origin/main...-",
                CommitReference::MergeBaseToWorkingTree {
                    from: Some("origin/main".to_string()),
                },
                "origin/main...-",
            ),
            (
                "...-",
                CommitReference::MergeBaseToWorkingTree { from: None },
                "...-",
            ),
            ("@", CommitReference::Single("@".to_string()), "@"),
            ("@-", CommitReference::Single("@-".to_string()), "@-"),
            (
                "@-..@",
                CommitReference::Range {
                    from: Some("@-".to_string()),
                    to: Some("@".to_string()),
                },
                "@-..@",
            ),
        ];

        for (input, expected, displayed) in cases {
            let parsed: CommitReference = input.parse().expect("valid reference");
            assert_eq!(parsed, expected, "input: {input}");
            assert_eq!(parsed.to_string(), displayed, "display: {input}");
        }

        assert_eq!(CommitReference::resolve_endpoint(None, "@-"), "@-");
        assert_eq!(
            CommitReference::resolve_endpoint(Some("main"), "HEAD"),
            "main"
        );

        assert!(matches!(
            "".parse::<CommitReference>(),
            Err(ReferenceParseError::Empty)
        ));
    }
}
