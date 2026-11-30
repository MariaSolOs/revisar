//! Directory tree for the file list, in the style of lazygit: files before
//! subdirectories, and chains of single-child directories joined into one row.

use std::{cmp::Ordering, collections::HashSet};

#[derive(Debug, PartialEq, Eq)]
pub enum Entry {
    Dir {
        // Full directory path, the key for collapsing.
        path: String,
        name: String,
        depth: usize,
        collapsed: bool,
    },
    File {
        index: usize,
        name: String,
        depth: usize,
    },
}

/// Tree order: at the first differing component, files sort before
/// directories, then names sort bytewise.
pub fn compare(a: &str, b: &str) -> Ordering {
    let a: Vec<_> = a.split('/').collect();
    let b: Vec<_> = b.split('/').collect();
    for i in 0..a.len().min(b.len()) {
        if a[i] != b[i] {
            let (a_file, b_file) = (i + 1 == a.len(), i + 1 == b.len());
            return b_file.cmp(&a_file).then(a[i].cmp(b[i]));
        }
    }
    a.len().cmp(&b.len())
}

/// Visible rows for `paths`, which must already be in [`compare`] order.
/// Contents of `collapsed` directories are omitted.
pub fn entries<'a>(
    paths: impl IntoIterator<Item = &'a str>,
    collapsed: &HashSet<String>,
) -> Vec<Entry> {
    let items: Vec<(usize, Vec<&str>)> = paths
        .into_iter()
        .map(|p| p.split('/').collect())
        .enumerate()
        .collect();
    let mut out = Vec::new();
    build(&items, 0, 0, collapsed, &mut out);
    out
}

fn build(
    items: &[(usize, Vec<&str>)],
    level: usize,
    depth: usize,
    collapsed: &HashSet<String>,
    out: &mut Vec<Entry>,
) {
    let mut rest = items;
    while let Some((index, parts)) = rest.first() {
        if parts.len() == level + 1 {
            out.push(Entry::File {
                index: *index,
                name: parts[level].to_string(),
                depth,
            });
            rest = &rest[1..];
            continue;
        }
        let len = rest
            .iter()
            .take_while(|(_, p)| p.len() > level + 1 && p[level] == parts[level])
            .count();
        let (group, tail) = rest.split_at(len);
        rest = tail;
        // Join directories whose only child is another directory.
        let mut last = level;
        while group
            .iter()
            .all(|(_, p)| p.len() > last + 2 && p[last + 1] == group[0].1[last + 1])
        {
            last += 1;
        }
        let path = group[0].1[..=last].join("/");
        let is_collapsed = collapsed.contains(&path);
        out.push(Entry::Dir {
            path,
            name: group[0].1[level..=last].join("/"),
            depth,
            collapsed: is_collapsed,
        });
        if !is_collapsed {
            build(group, last + 1, depth + 1, collapsed, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_precede_directories_and_single_child_chains_join() {
        let mut paths = [
            "packages/wizard/eslint-plugin-wizard/src/rules/__tests__/a.ts",
            "packages/wizard/eslint-plugin-wizard/src/parsers/i18n.ts",
            "packages/wizard/eslint-plugin-wizard/src/index.ts",
            "packages/wizard/eslint-plugin-wizard/eslint.config.mjs",
            "packages/wizard/z.txt",
            "README.md",
        ];
        paths.sort_by(|a, b| compare(a, b));
        assert_eq!(paths[0], "README.md");
        let rows = |collapsed: &[&str]| -> Vec<String> {
            let collapsed = collapsed.iter().map(|s| s.to_string()).collect();
            entries(paths.iter().copied(), &collapsed)
                .into_iter()
                .map(|e| match e {
                    Entry::Dir {
                        path,
                        name,
                        depth,
                        collapsed,
                    } => {
                        let mark = if collapsed { "+" } else { "-" };
                        let indent = "  ".repeat(depth);
                        format!("{indent}{mark}{name}/ ({path})")
                    }
                    Entry::File { index, name, depth } => {
                        format!("{}{name} #{index}", "  ".repeat(depth))
                    }
                })
                .collect()
        };
        assert_eq!(
            rows(&["packages/wizard/eslint-plugin-wizard/src"]),
            [
                "README.md #0",
                "-packages/wizard/ (packages/wizard)",
                "  z.txt #1",
                "  -eslint-plugin-wizard/ (packages/wizard/eslint-plugin-wizard)",
                "    eslint.config.mjs #2",
                "    +src/ (packages/wizard/eslint-plugin-wizard/src)",
            ]
        );
        assert_eq!(
            rows(&[]),
            [
                "README.md #0",
                "-packages/wizard/ (packages/wizard)",
                "  z.txt #1",
                "  -eslint-plugin-wizard/ (packages/wizard/eslint-plugin-wizard)",
                "    eslint.config.mjs #2",
                "    -src/ (packages/wizard/eslint-plugin-wizard/src)",
                "      index.ts #3",
                "      -parsers/ (packages/wizard/eslint-plugin-wizard/src/parsers)",
                "        i18n.ts #4",
                "      -rules/__tests__/ (packages/wizard/eslint-plugin-wizard/src/rules/__tests__)",
                "        a.ts #5",
            ]
        );
    }
}
