//! A line diff for `details.diff` of `write_file` and `edit_file`
//! (docs/CEF_R2_AGENT_RUNTIME.md, 4.4): `{path, added, removed, patch}`.
//! `patch` is the hunks of a unified diff with three lines of context; it is
//! cut at 64 KiB and then `truncated` is true.

use serde_json::{json, Value};

/// Lines of context around a change.
const CONTEXT: usize = 3;
pub const MAX_PATCH_BYTES: usize = 64 * 1024;
/// The search for the shortest edit script gives up beyond this many
/// changed lines; the region between the first and the last change then
/// counts as replaced as a whole and no patch is written.
const MAX_EDIT_DISTANCE: usize = 1_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDiff {
    pub added: usize,
    pub removed: usize,
    pub patch: String,
    pub truncated: bool,
}

impl FileDiff {
    /// The value kept as `details.diff`; `path` is the file as the user is
    /// shown it.
    pub fn details(&self, path: &str) -> Value {
        let mut value = json!({
            "path": path,
            "added": self.added,
            "removed": self.removed,
            "patch": self.patch,
        });
        if self.truncated {
            value["truncated"] = json!(true);
        }
        value
    }
}

/// The lines of a text without their line ends. A line feed at the very end
/// does not start one more line.
fn lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    lines
        .into_iter()
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Keep,
    Remove,
    Add,
}

/// The shortest edit script from `old` to `new` (Myers), or `None` when it
/// has more than `MAX_EDIT_DISTANCE` changes.
fn edit_script(old: &[&str], new: &[&str]) -> Option<Vec<Op>> {
    let (n, m) = (old.len() as isize, new.len() as isize);
    let max = (n + m) as usize;
    let offset = max as isize + 1;
    // `v[k + offset]` is the furthest `x` reached on diagonal `k`.
    let mut v = vec![0isize; 2 * max + 3];
    // What `v` held before each round, cut to the diagonals `-d-1..=d+1`
    // that round reads.
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let mut found = None;
    'search: for d in 0..=max.min(MAX_EDIT_DISTANCE) as isize {
        trace.push(v[(offset - d - 1) as usize..=(offset + d + 1) as usize].to_vec());
        let mut k = -d;
        while k <= d {
            let at = (k + offset) as usize;
            let mut x = if k == -d || (k != d && v[at - 1] < v[at + 1]) {
                v[at + 1]
            } else {
                v[at - 1] + 1
            };
            let mut y = x - k;
            while x < n && y < m && old[x as usize] == new[y as usize] {
                x += 1;
                y += 1;
            }
            v[at] = x;
            if x >= n && y >= m {
                found = Some(d);
                break 'search;
            }
            k += 2;
        }
    }
    let d_end = found?;
    // Walk back from the end through the remembered rounds.
    let mut ops = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (0..=d_end).rev() {
        let window = &trace[d as usize];
        let reached = |k: isize| window[(k + d + 1) as usize];
        let k = x - y;
        let previous_k = if k == -d || (k != d && reached(k - 1) < reached(k + 1)) {
            k + 1
        } else {
            k - 1
        };
        let previous_x = reached(previous_k);
        let previous_y = previous_x - previous_k;
        while x > previous_x && y > previous_y {
            ops.push(Op::Keep);
            x -= 1;
            y -= 1;
        }
        if d > 0 {
            if x == previous_x {
                ops.push(Op::Add);
                y -= 1;
            } else {
                ops.push(Op::Remove);
                x -= 1;
            }
        }
    }
    ops.reverse();
    Some(ops)
}

/// Writes the hunks of `ops`, which begin at line `skipped + 1` of both
/// texts.
fn render(ops: &[Op], old: &[&str], new: &[&str], skipped: usize) -> String {
    // The positions in `ops` that belong to a hunk: every change with its
    // context.
    let changes: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, op)| **op != Op::Keep)
        .map(|(index, _)| index)
        .collect();
    let mut hunks: Vec<(usize, usize)> = Vec::new();
    for &index in &changes {
        let start = index.saturating_sub(CONTEXT);
        let end = (index + CONTEXT + 1).min(ops.len());
        match hunks.last_mut() {
            Some((_, last_end)) if start <= *last_end => *last_end = end,
            _ => hunks.push((start, end)),
        }
    }
    // The line numbers before each position.
    let mut old_at = Vec::with_capacity(ops.len() + 1);
    let mut new_at = Vec::with_capacity(ops.len() + 1);
    let (mut a, mut b) = (0usize, 0usize);
    for op in ops {
        old_at.push(a);
        new_at.push(b);
        match op {
            Op::Keep => {
                a += 1;
                b += 1;
            }
            Op::Remove => a += 1,
            Op::Add => b += 1,
        }
    }
    old_at.push(a);
    new_at.push(b);

    let mut patch = String::new();
    for (start, end) in hunks {
        let old_count = old_at[end] - old_at[start];
        let new_count = new_at[end] - new_at[start];
        // A hunk without lines on one side names the line before it.
        let old_start = skipped + old_at[start] + usize::from(old_count > 0);
        let new_start = skipped + new_at[start] + usize::from(new_count > 0);
        patch.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
        ));
        for index in start..end {
            let (mark, line) = match ops[index] {
                Op::Keep => (' ', old[old_at[index]]),
                Op::Remove => ('-', old[old_at[index]]),
                Op::Add => ('+', new[new_at[index]]),
            };
            patch.push(mark);
            patch.push_str(line);
            patch.push('\n');
        }
    }
    patch
}

fn bounded(mut patch: String) -> (String, bool) {
    if patch.len() <= MAX_PATCH_BYTES {
        return (patch, false);
    }
    // Whole lines only.
    let mut end = MAX_PATCH_BYTES;
    while !patch.is_char_boundary(end) {
        end -= 1;
    }
    let end = patch[..end].rfind('\n').map_or(0, |at| at + 1);
    patch.truncate(end);
    (patch, true)
}

/// The diff between two texts.
pub fn diff(old: &str, new: &str) -> FileDiff {
    let old = lines(old);
    let new = lines(new);
    // An edit touches a small part of a file: what both ends share needs no
    // search.
    let prefix = old
        .iter()
        .zip(&new)
        .take_while(|(left, right)| left == right)
        .count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(left, right)| left == right)
        .count();
    let old_middle = &old[prefix..old.len() - suffix];
    let new_middle = &new[prefix..new.len() - suffix];
    let Some(middle) = edit_script(old_middle, new_middle) else {
        return FileDiff {
            added: new_middle.len(),
            removed: old_middle.len(),
            patch: String::new(),
            truncated: true,
        };
    };
    let added = middle.iter().filter(|op| **op == Op::Add).count();
    let removed = middle.iter().filter(|op| **op == Op::Remove).count();
    // Context comes from the shared lines around the middle.
    let before = prefix.min(CONTEXT);
    let after = suffix.min(CONTEXT);
    let mut ops = vec![Op::Keep; before];
    ops.extend(middle);
    ops.extend(std::iter::repeat_n(Op::Keep, after));
    let skipped = prefix - before;
    let (patch, truncated) = bounded(render(
        &ops,
        &old[skipped..old.len() - (suffix - after)],
        &new[skipped..new.len() - (suffix - after)],
        skipped,
    ));
    FileDiff {
        added,
        removed,
        patch,
        truncated,
    }
}

/// The diff of a file that did not exist: every line is added.
pub fn diff_new(content: &str) -> FileDiff {
    let new = lines(content);
    let mut patch = String::new();
    if !new.is_empty() {
        patch.push_str(&format!("@@ -0,0 +1,{} @@\n", new.len()));
        for line in &new {
            patch.push('+');
            patch.push_str(line);
            patch.push('\n');
        }
    }
    let (patch, truncated) = bounded(patch);
    FileDiff {
        added: new.len(),
        removed: 0,
        patch,
        truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changed_line_is_shown_with_three_lines_of_context() {
        let old: String = (1..=12).map(|n| format!("line {n}\n")).collect();
        let new = old.replace("line 6\n", "line six\nand a half\n");
        let diff = diff(&old, &new);
        assert_eq!((diff.added, diff.removed), (2, 1));
        assert_eq!(
            diff.patch,
            "@@ -3,7 +3,8 @@\n line 3\n line 4\n line 5\n-line 6\n+line six\n+and a half\n \
             line 7\n line 8\n line 9\n"
        );
        assert!(!diff.truncated);
        assert_eq!(
            diff.details("artifacts/a.txt"),
            json!({"path": "artifacts/a.txt", "added": 2, "removed": 1, "patch": diff.patch})
        );
    }

    #[test]
    fn changes_far_apart_get_their_own_hunks_and_near_ones_share_one() {
        let old: String = (1..=30).map(|n| format!("l{n}\n")).collect();
        let far = old.replace("l2\n", "L2\n").replace("l25\n", "");
        let diff_far = diff(&old, &far);
        assert_eq!((diff_far.added, diff_far.removed), (1, 2));
        assert_eq!(
            diff_far.patch,
            "@@ -1,5 +1,5 @@\n l1\n-l2\n+L2\n l3\n l4\n l5\n\
             @@ -22,7 +22,6 @@\n l22\n l23\n l24\n-l25\n l26\n l27\n l28\n"
        );
        let near = old.replace("l10\n", "L10\n").replace("l14\n", "L14\n");
        let diff_near = diff(&old, &near);
        assert_eq!(diff_near.patch.matches("@@ -").count(), 1);
        assert!(diff_near.patch.starts_with("@@ -7,11 +7,11 @@\n"));
    }

    #[test]
    fn additions_at_the_ends_and_identical_texts() {
        assert_eq!(
            diff("a\nb\n", "a\nb\nc\n").patch,
            "@@ -1,2 +1,3 @@\n a\n b\n+c\n"
        );
        assert_eq!(diff("b\n", "a\nb\n").patch, "@@ -1,1 +1,2 @@\n+a\n b\n");
        assert_eq!(diff("", "a\n").patch, "@@ -0,0 +1,1 @@\n+a\n");
        assert_eq!(diff("a\n", "").patch, "@@ -1,1 +0,0 @@\n-a\n");
        let same = diff("a\nb\n", "a\nb\n");
        assert_eq!((same.added, same.removed, same.patch.as_str()), (0, 0, ""));
        // Line ends are not part of a line: CRLF and LF compare equal.
        let ends = diff("a\r\nb\r\n", "a\nB\n");
        assert_eq!((ends.added, ends.removed), (1, 1));
        assert_eq!(ends.patch, "@@ -1,2 +1,2 @@\n a\n-b\n+B\n");
    }

    #[test]
    fn a_new_file_is_all_added_lines() {
        let diff = diff_new("첫 줄\n둘째 줄");
        assert_eq!((diff.added, diff.removed), (2, 0));
        assert_eq!(diff.patch, "@@ -0,0 +1,2 @@\n+첫 줄\n+둘째 줄\n");
        let empty = diff_new("");
        assert_eq!((empty.added, empty.patch.as_str()), (0, ""));
    }

    #[test]
    fn a_long_patch_is_cut_at_a_line_and_marked() {
        let content: String = (0..5_000)
            .map(|n| format!("row {n:05} 가나다라\n"))
            .collect();
        let diff = diff_new(&content);
        assert_eq!(diff.added, 5_000);
        assert!(diff.truncated);
        assert!(diff.patch.len() <= MAX_PATCH_BYTES);
        assert!(diff.patch.ends_with('\n'));
        assert_eq!(diff.details("a")["truncated"], true);
    }

    #[test]
    fn a_rewrite_beyond_the_search_limit_is_counted_without_a_patch() {
        let old: String = (0..3_000).map(|n| format!("old {n}\n")).collect();
        let new: String = (0..3_000).map(|n| format!("new {n}\n")).collect();
        let diff = diff(&format!("head\n{old}tail\n"), &format!("head\n{new}tail\n"));
        assert_eq!((diff.added, diff.removed), (3_000, 3_000));
        assert_eq!(diff.patch, "");
        assert!(diff.truncated);
    }

    #[test]
    fn the_script_is_the_shortest_one() {
        let old = ["a", "b", "c", "a", "b", "b", "a"];
        let new = ["c", "b", "a", "b", "a", "c"];
        let ops = edit_script(&old, &new).unwrap();
        // Applying the script to `old` gives `new`.
        let (mut a, mut b) = (0, 0);
        let mut out = Vec::new();
        for op in &ops {
            match op {
                Op::Keep => {
                    assert_eq!(old[a], new[b]);
                    out.push(old[a]);
                    a += 1;
                    b += 1;
                }
                Op::Remove => a += 1,
                Op::Add => {
                    out.push(new[b]);
                    b += 1;
                }
            }
        }
        assert_eq!(out, new);
        assert_eq!(ops.iter().filter(|op| **op != Op::Keep).count(), 5);
        assert_eq!(edit_script(&[], &[]), Some(Vec::new()));
    }
}
