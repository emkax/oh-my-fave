//! Line diff (Myers' O(ND) algorithm) and unified-diff rendering, used by
//! `edit` and `write` to show exactly what changed.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// Same line in both: (old index, new index).
    Equal(usize, usize),
    Delete(usize),
    Insert(usize),
}

/// Edit distance above which the middle section is treated as replaced.
const MAX_D: usize = 4000;

pub fn diff_lines(a: &[&str], b: &[&str]) -> Vec<Op> {
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (am, bm) = (&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix]);
    let mut ops: Vec<Op> = (0..prefix).map(|i| Op::Equal(i, i)).collect();
    let middle = myers(am, bm).unwrap_or_else(|| {
        let mut v: Vec<Op> = (0..am.len()).map(Op::Delete).collect();
        v.extend((0..bm.len()).map(Op::Insert));
        v
    });
    ops.extend(middle.into_iter().map(|op| match op {
        Op::Equal(x, y) => Op::Equal(x + prefix, y + prefix),
        Op::Delete(x) => Op::Delete(x + prefix),
        Op::Insert(y) => Op::Insert(y + prefix),
    }));
    let (ao, bo) = (a.len() - suffix, b.len() - suffix);
    ops.extend((0..suffix).map(|i| Op::Equal(ao + i, bo + i)));
    ops
}

fn myers(a: &[&str], b: &[&str]) -> Option<Vec<Op>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    if n == 0 {
        return Some((0..b.len()).map(Op::Insert).collect());
    }
    if m == 0 {
        return Some((0..a.len()).map(Op::Delete).collect());
    }
    let limit = (n + m).min(MAX_D as isize);
    let off = limit + 1;
    let mut v = vec![0isize; (2 * limit + 3) as usize];
    // trace[d] holds v[-d..=d] as it was before step d.
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let mut found = None;
    'outer: for d in 0..=limit {
        trace.push(v[(off - d) as usize..=(off + d) as usize].to_vec());
        let mut k = -d;
        while k <= d {
            let mut x =
                if k == -d || (k != d && v[(off + k - 1) as usize] < v[(off + k + 1) as usize]) {
                    v[(off + k + 1) as usize]
                } else {
                    v[(off + k - 1) as usize] + 1
                };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[(off + k) as usize] = x;
            if x >= n && y >= m {
                found = Some(d);
                break 'outer;
            }
            k += 2;
        }
    }
    found?;
    let mut ops = Vec::new();
    let (mut x, mut y) = (n, m);
    for (d, snap) in trace.iter().enumerate().rev() {
        let d = d as isize;
        let at = |k: isize| snap[(k + d) as usize];
        let k = x - y;
        let prev_k = if k == -d || (k != d && at(k - 1) < at(k + 1)) {
            k + 1
        } else {
            k - 1
        };
        let prev_x = if d == 0 { 0 } else { at(prev_k) };
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            ops.push(Op::Equal(x as usize, y as usize));
        }
        if d > 0 {
            if x == prev_x {
                ops.push(Op::Insert(prev_y as usize));
            } else {
                ops.push(Op::Delete(prev_x as usize));
            }
        }
        x = prev_x;
        y = prev_y;
    }
    ops.reverse();
    Some(ops)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DiffStats {
    pub added: usize,
    pub removed: usize,
    /// 1-based line in the new text of the first change.
    pub first_changed_line: Option<usize>,
}

pub fn stats(ops: &[Op]) -> DiffStats {
    let mut s = DiffStats::default();
    let mut new_pos = 0;
    for op in ops {
        match op {
            Op::Equal(..) => new_pos += 1,
            Op::Insert(_) => {
                s.added += 1;
                s.first_changed_line.get_or_insert(new_pos + 1);
                new_pos += 1;
            }
            Op::Delete(_) => {
                s.removed += 1;
                s.first_changed_line.get_or_insert(new_pos + 1);
            }
        }
    }
    s
}

fn split(text: &str) -> Vec<&str> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split_terminator('\n').collect()
    }
}

/// Unified diff with `context` lines around each change. Empty when equal.
pub fn unified(old: &str, new: &str, path: &str, context: usize) -> (String, DiffStats) {
    let (a, b) = (split(old), split(new));
    let ops = diff_lines(&a, &b);
    let st = stats(&ops);
    if st.added == 0 && st.removed == 0 {
        return (String::new(), st);
    }
    let changes: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, o)| !matches!(o, Op::Equal(..)))
        .map(|(i, _)| i)
        .collect();
    let mut hunks: Vec<(usize, usize)> = Vec::new();
    for &i in &changes {
        match hunks.last_mut() {
            Some((_, end)) if i <= *end + 2 * context + 1 => *end = i,
            _ => hunks.push((i, i)),
        }
    }
    // Old and new line positions before each op.
    let (mut ap, mut bp) = (Vec::with_capacity(ops.len()), Vec::with_capacity(ops.len()));
    let (mut ai, mut bi) = (0usize, 0usize);
    for op in &ops {
        ap.push(ai);
        bp.push(bi);
        match op {
            Op::Equal(..) => {
                ai += 1;
                bi += 1;
            }
            Op::Delete(_) => ai += 1,
            Op::Insert(_) => bi += 1,
        }
    }
    let mut out = format!("--- a/{path}\n+++ b/{path}\n");
    for (start, end) in hunks {
        let from = start.saturating_sub(context);
        let to = (end + context + 1).min(ops.len());
        let range = &ops[from..to];
        let old_n = range.iter().filter(|o| !matches!(o, Op::Insert(_))).count();
        let new_n = range.iter().filter(|o| !matches!(o, Op::Delete(_))).count();
        let old_start = if old_n == 0 { ap[from] } else { ap[from] + 1 };
        let new_start = if new_n == 0 { bp[from] } else { bp[from] + 1 };
        out.push_str(&format!(
            "@@ -{old_start},{old_n} +{new_start},{new_n} @@\n"
        ));
        for op in range {
            match *op {
                Op::Equal(x, _) => {
                    out.push(' ');
                    out.push_str(a[x]);
                }
                Op::Delete(x) => {
                    out.push('-');
                    out.push_str(a[x]);
                }
                Op::Insert(y) => {
                    out.push('+');
                    out.push_str(b[y]);
                }
            }
            out.push('\n');
        }
    }
    (out, st)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(a: &[&str], b: &[&str], ops: &[Op]) -> Vec<String> {
        let mut out = Vec::new();
        for op in ops {
            match *op {
                Op::Equal(x, y) => {
                    assert_eq!(a[x], b[y]);
                    out.push(a[x].to_string());
                }
                Op::Insert(y) => out.push(b[y].to_string()),
                Op::Delete(_) => {}
            }
        }
        out
    }

    #[test]
    fn diff_reconstructs_target_and_is_minimal_for_simple_cases() {
        let cases: [(&str, &str); 6] = [
            ("a b c a b b a", "c b a b a c"),
            ("", "x y"),
            ("x y", ""),
            ("same", "same"),
            ("1 2 3 4 5 6 7 8 9", "1 2 3 X 5 6 7 8 9"),
            ("a b c d e f", "a c e g"),
        ];
        for (old, new) in cases {
            let a: Vec<&str> = old.split_whitespace().collect();
            let b: Vec<&str> = new.split_whitespace().collect();
            let ops = diff_lines(&a, &b);
            assert_eq!(
                apply(&a, &b, &ops),
                b.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
                "{old} -> {new}"
            );
        }
        let a: Vec<&str> = "1 2 3 4 5 6 7 8 9".split(' ').collect();
        let b: Vec<&str> = "1 2 3 X 5 6 7 8 9".split(' ').collect();
        let s = stats(&diff_lines(&a, &b));
        assert_eq!((s.added, s.removed, s.first_changed_line), (1, 1, Some(4)));
    }

    #[test]
    fn unified_output_has_correct_headers_and_context() {
        let old = (1..=20)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let new = old
            .replace("line 5\n", "line five\n")
            .replace("line 18\n", "line 18\nline 18b\n");
        let (d, s) = unified(&old, &new, "f.txt", 3);
        assert_eq!((s.added, s.removed), (2, 1));
        assert!(
            d.starts_with("--- a/f.txt\n+++ b/f.txt\n@@ -2,7 +2,7 @@\n line 2\n"),
            "{d}"
        );
        assert!(d.contains("-line 5\n+line five\n"));
        assert!(
            d.contains(
                "@@ -16,5 +16,6 @@\n line 16\n line 17\n line 18\n+line 18b\n line 19\n line 20\n"
            ),
            "{d}"
        );
        assert_eq!(unified("a\n", "a\n", "f", 3).0, "");
        let (created, cs) = unified("", "x\ny\n", "new.txt", 3);
        assert!(created.contains("@@ -0,0 +1,2 @@\n+x\n+y\n"), "{created}");
        assert_eq!(cs.first_changed_line, Some(1));
    }

    #[test]
    fn large_rewrites_stay_fast() {
        let a: Vec<String> = (0..3000).map(|i| format!("a{i}")).collect();
        let b: Vec<String> = (0..3000).map(|i| format!("b{i}")).collect();
        let (ar, br): (Vec<&str>, Vec<&str>) = (
            a.iter().map(String::as_str).collect(),
            b.iter().map(String::as_str).collect(),
        );
        let t = std::time::Instant::now();
        let ops = diff_lines(&ar, &br);
        assert_eq!(ops.len(), 6000);
        assert!(t.elapsed().as_secs() < 5);
    }
}
