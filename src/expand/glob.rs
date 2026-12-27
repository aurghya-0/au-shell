//! Component-aware pathname expansion and glob pattern matching.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use super::Piece;

/// Expands one field by pathname expansion; returns the original bytes when the
/// field has no unquoted metacharacters or matches no paths.
pub(crate) fn expand_field(field: Vec<Piece>) -> Vec<Vec<u8>> {
    let pattern = pattern_of(&field);
    let original: Vec<u8> = pattern.iter().map(|(byte, _)| *byte).collect();
    if !pattern
        .iter()
        .any(|(byte, quoted)| !quoted && is_meta(*byte))
    {
        return vec![original];
    }
    let matches = expand_pattern(&pattern);
    if matches.is_empty() {
        vec![original]
    } else {
        matches
    }
}

fn is_meta(byte: u8) -> bool {
    matches!(byte, b'*' | b'?' | b'[')
}

fn pattern_of(field: &[Piece]) -> Vec<(u8, bool)> {
    let mut pattern = Vec::new();
    for piece in field {
        for &byte in &piece.bytes {
            pattern.push((byte, piece.quoted));
        }
    }
    pattern
}

fn expand_pattern(pattern: &[(u8, bool)]) -> Vec<Vec<u8>> {
    let absolute = pattern.first().is_some_and(|(byte, _)| *byte == b'/');
    let trailing_slash = pattern.last().is_some_and(|(byte, _)| *byte == b'/');
    let components = split_components(pattern);
    let initial = if absolute {
        PathBuf::from("/")
    } else {
        PathBuf::new()
    };
    let mut matches = Vec::new();
    for (prefix, _) in expand_components(&initial, &components, 0) {
        if trailing_slash
            && !fs::metadata(&prefix)
                .map(|metadata| metadata.is_dir())
                .unwrap_or(false)
        {
            continue;
        }
        let mut bytes = prefix.as_os_str().as_bytes().to_vec();
        if trailing_slash && !bytes.ends_with(b"/") {
            bytes.push(b'/');
        }
        if bytes.is_empty() {
            bytes.push(b'.');
        }
        matches.push(bytes);
    }
    matches.sort();
    matches.dedup();
    matches
}

fn split_components(pattern: &[(u8, bool)]) -> Vec<Vec<(u8, bool)>> {
    let mut components = Vec::new();
    let mut current = Vec::new();
    for &(byte, quoted) in pattern {
        if byte == b'/' {
            if !current.is_empty() {
                components.push(std::mem::take(&mut current));
            }
        } else {
            current.push((byte, quoted));
        }
    }
    if !current.is_empty() {
        components.push(current);
    }
    components
}

fn expand_components(
    base: &Path,
    components: &[Vec<(u8, bool)>],
    index: usize,
) -> Vec<(PathBuf, bool)> {
    if index >= components.len() {
        return vec![(base.to_path_buf(), false)];
    }
    let component = &components[index];
    let has_meta = component
        .iter()
        .any(|(byte, quoted)| !quoted && is_meta(*byte));
    let mut results = Vec::new();

    if !has_meta {
        let name: Vec<u8> = component.iter().map(|(byte, _)| *byte).collect();
        let next = base.join(OsString::from_vec(name));
        let last = index + 1 == components.len();
        if last {
            if fs::symlink_metadata(&next).is_ok() {
                results.push((next, false));
            }
        } else {
            results.extend(expand_components(&next, components, index + 1));
        }
        return results;
    }

    let directory = if base.as_os_str().is_empty() {
        Path::new(".")
    } else {
        base
    };
    let Ok(entries) = fs::read_dir(directory) else {
        return results;
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().into_vec();
        names.push(name);
    }
    names.sort();
    for name in names {
        if name.starts_with(b".") && !starts_with_dot(component) {
            continue;
        }
        if !matches(component, &name) {
            continue;
        }
        let next = if base.as_os_str().is_empty() {
            PathBuf::from(OsStr::from_bytes(&name))
        } else {
            base.join(OsStr::from_bytes(&name))
        };
        if index + 1 == components.len() {
            results.push((next, false));
        } else {
            results.extend(expand_components(&next, components, index + 1));
        }
    }
    results
}

fn starts_with_dot(component: &[(u8, bool)]) -> bool {
    component.first().is_some_and(|(byte, _)| *byte == b'.')
}

/// Matches a glob pattern against a byte string. `*`, `?`, and `[...]` are
/// active only when unquoted.
pub(crate) fn matches(pattern: &[(u8, bool)], name: &[u8]) -> bool {
    Matcher {
        pattern,
        name,
        pattern_pos: 0,
        name_pos: 0,
        star_pattern: None,
        star_name: 0,
    }
    .run()
}

struct Matcher<'a> {
    pattern: &'a [(u8, bool)],
    name: &'a [u8],
    pattern_pos: usize,
    name_pos: usize,
    star_pattern: Option<usize>,
    star_name: usize,
}

impl Matcher<'_> {
    fn run(mut self) -> bool {
        loop {
            if self.pattern_pos < self.pattern.len() {
                let (byte, quoted) = self.pattern[self.pattern_pos];
                if !quoted && byte == b'*' {
                    self.star_pattern = Some(self.pattern_pos + 1);
                    self.star_name = self.name_pos;
                    self.pattern_pos += 1;
                    continue;
                }
                if self.name_pos < self.name.len() {
                    if !quoted && byte == b'?' {
                        self.pattern_pos += 1;
                        self.name_pos += 1;
                        continue;
                    }
                    if !quoted
                        && byte == b'['
                        && let Some((matched, next_pattern)) =
                            match_class(self.pattern, self.pattern_pos, self.name[self.name_pos])
                    {
                        if matched {
                            self.pattern_pos = next_pattern;
                            self.name_pos += 1;
                            continue;
                        }
                        if !self.backtrack() {
                            return false;
                        }
                        continue;
                    }
                    if byte == self.name[self.name_pos] {
                        self.pattern_pos += 1;
                        self.name_pos += 1;
                        continue;
                    }
                }
            } else if self.name_pos == self.name.len() {
                return true;
            }

            if !self.backtrack() {
                return false;
            }
        }
    }

    fn backtrack(&mut self) -> bool {
        let Some(star_pattern) = self.star_pattern else {
            return false;
        };
        self.star_name += 1;
        if self.star_name > self.name.len() {
            return false;
        }
        self.pattern_pos = star_pattern;
        self.name_pos = self.star_name;
        true
    }
}

/// Parses and matches one `[...]` class. Returns `(matched, position after ])`.
fn match_class(pattern: &[(u8, bool)], start: usize, byte: u8) -> Option<(bool, usize)> {
    let mut position = start + 1;
    if position >= pattern.len() {
        return None;
    }
    let mut negated = false;
    if !pattern[position].1 && matches!(pattern[position].0, b'!' | b'^') {
        negated = true;
        position += 1;
    }
    let mut matched = false;
    let mut saw_any = false;
    while position < pattern.len() {
        let (current, current_quoted) = pattern[position];
        if !current_quoted && current == b']' && saw_any {
            return Some((matched != negated, position + 1));
        }
        saw_any = true;
        if position + 2 < pattern.len()
            && !pattern[position + 1].1
            && pattern[position + 1].0 == b'-'
            && !(pattern[position + 2].0 == b']' && !pattern[position + 2].1)
        {
            let end = pattern[position + 2].0;
            if current <= byte && byte <= end {
                matched = true;
            }
            position += 3;
        } else {
            if current == byte {
                matched = true;
            }
            position += 1;
        }
    }
    None
}
