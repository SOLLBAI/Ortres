#![allow(dead_code)]
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeProcessRow {
    pub pid: i64,
    pub ppid: i64,
    pub pgid: i64,
    pub started: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KillTarget {
    ProcessGroup(i64),
    Process(i64),
}

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\u{b}'
            | '\u{c}'
            | '\r'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'
            | '\u{2001}'
            | '\u{2002}'
            | '\u{2003}'
            | '\u{2004}'
            | '\u{2005}'
            | '\u{2006}'
            | '\u{2007}'
            | '\u{2008}'
            | '\u{2009}'
            | '\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn js_trim(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut start = 0;
    while start < chars.len() && is_js_space(chars[start]) {
        start += 1;
    }
    let mut end = chars.len();
    while end > start && is_js_space(chars[end - 1]) {
        end -= 1;
    }
    chars[start..end].iter().collect()
}

fn parse_safe_int(s: &str) -> Option<i64> {
    if s.is_empty() {
        return None;
    }
    let first = s.chars().next()?;
    if first == '+' || first == '-' {
        if s.len() == 1 {
            return None;
        }
        let rest = &s[1..];
        if rest.is_empty() || !rest.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
    } else if !s.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    // Check safe integer: |n| <= 2^53-1 = 9007199254740991
    // Parse as i128 to check overflow
    let n: i128 = s.parse().ok()?;
    const MAX_SAFE: i128 = 9007199254740991;
    if n.abs() > MAX_SAFE {
        return None;
    }
    Some(n as i64)
}

pub fn parse_claude_process_table(table: &str) -> Vec<ClaudeProcessRow> {
    let mut out = Vec::new();
    for line in table.split('\n') {
        let trimmed = js_trim(line);
        if trimmed.is_empty() {
            continue;
        }
        // split on runs of JS whitespace
        let mut fields: Vec<String> = Vec::new();
        let mut current = String::new();
        let mut in_space = false;
        for ch in trimmed.chars() {
            if is_js_space(ch) {
                if !in_space && !current.is_empty() {
                    fields.push(current.clone());
                    current.clear();
                }
                in_space = true;
            } else {
                current.push(ch);
                in_space = false;
            }
        }
        if !current.is_empty() {
            fields.push(current);
        }
        if fields.len() < 4 {
            continue;
        }
        let pid = match parse_safe_int(&fields[0]) {
            Some(v) => v,
            None => continue,
        };
        let ppid = match parse_safe_int(&fields[1]) {
            Some(v) => v,
            None => continue,
        };
        let pgid = match parse_safe_int(&fields[2]) {
            Some(v) => v,
            None => continue,
        };
        let started = fields[3..].join(" ");
        if started.is_empty() {
            continue;
        }
        out.push(ClaudeProcessRow {
            pid,
            ppid,
            pgid,
            started,
        });
    }
    out
}

pub fn claude_descendants(rows: &[ClaudeProcessRow], root_pids: &[i64]) -> Vec<ClaudeProcessRow> {
    let mut children: HashMap<i64, Vec<&ClaudeProcessRow>> = HashMap::new();
    for row in rows {
        children.entry(row.ppid).or_default().push(row);
    }
    let mut found = Vec::new();
    let mut seen: HashSet<i64> = root_pids.iter().copied().collect();
    let mut pending: Vec<i64> = root_pids.to_vec();
    while let Some(parent) = pending.pop() {
        if let Some(child_list) = children.get(&parent) {
            for child in child_list {
                if seen.contains(&child.pid) {
                    continue;
                }
                seen.insert(child.pid);
                found.push((*child).clone());
                pending.push(child.pid);
            }
        }
    }
    found
}

pub fn process_identity(row: &ClaudeProcessRow) -> String {
    format!("{} {}", row.pid, row.started)
}

pub fn claude_descendant_kill_target(row: &ClaudeProcessRow) -> KillTarget {
    if row.pgid == row.pid {
        KillTarget::ProcessGroup(row.pid)
    } else {
        KillTarget::Process(row.pid)
    }
}

pub struct ClaudeDescendantTracker {
    cli_pid: i64,
    tracked: Vec<(String, ClaudeProcessRow)>, // insertion-ordered
}

impl ClaudeDescendantTracker {
    pub fn new(cli_pid: i64) -> Self {
        Self {
            cli_pid,
            tracked: Vec::new(),
        }
    }

    pub fn tracked(&self) -> &[(String, ClaudeProcessRow)] {
        &self.tracked
    }

    pub fn record(&mut self, rows: &[ClaudeProcessRow], cli_running: bool) -> HashSet<String> {
        let running: HashSet<String> = rows.iter().map(process_identity).collect();
        if rows.is_empty() {
            return running;
        }
        let mut roots: Vec<i64> = Vec::new();
        if cli_running {
            roots.push(self.cli_pid);
        }
        // Retain tracked whose identity is in running, collect their pids as roots, remove others
        let mut new_tracked = Vec::new();
        for (key, row) in &self.tracked {
            if running.contains(key) {
                roots.push(row.pid);
                new_tracked.push((key.clone(), row.clone()));
            }
        }
        self.tracked = new_tracked;
        // For each descendant, insert by identity
        for row in claude_descendants(rows, &roots) {
            let id = process_identity(&row);
            if let Some(pos) = self.tracked.iter().position(|(k, _)| k == &id) {
                self.tracked[pos] = (id, row);
            } else {
                self.tracked.push((id, row));
            }
        }
        running
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn row(pid: i64, ppid: i64, pgid: i64, started: &str) -> ClaudeProcessRow {
        ClaudeProcessRow {
            pid,
            ppid,
            pgid,
            started: started.to_owned(),
        }
    }

    #[test]
    fn parse_table() {
        let table = "  100     1   100 Mon Dec 14 10:00:00 2026\n  200   100   100 Mon Dec 14 10:00:01 2026\n  300   200   300 Mon Dec 14 10:00:02 2026\n  301   300   300 Mon Dec 14 10:00:03 2026\n  400     1   400 Mon Dec 14 10:00:04 2026\n\n  abc 1 1 x\n  500 1 1\n  9007199254740993 1 1 Mon\n\t600\t200\t100\tTue Dec 15 09:00:00 2026  \n  700 1.5 1 Mon\n  800 -1 1 Mon\n";
        let rows = parse_claude_process_table(table);
        let expected = vec![
            row(100, 1, 100, "Mon Dec 14 10:00:00 2026"),
            row(200, 100, 100, "Mon Dec 14 10:00:01 2026"),
            row(300, 200, 300, "Mon Dec 14 10:00:02 2026"),
            row(301, 300, 300, "Mon Dec 14 10:00:03 2026"),
            row(400, 1, 400, "Mon Dec 14 10:00:04 2026"),
            row(600, 200, 100, "Tue Dec 15 09:00:00 2026"),
            row(800, -1, 1, "Mon"),
        ];
        assert_eq!(rows, expected);
    }

    #[test]
    fn descendants() {
        let table = "  100     1   100 Mon Dec 14 10:00:00 2026\n  200   100   100 Mon Dec 14 10:00:01 2026\n  300   200   300 Mon Dec 14 10:00:02 2026\n  301   300   300 Mon Dec 14 10:00:03 2026\n  400     1   400 Mon Dec 14 10:00:04 2026\n  600\t200\t100\tTue Dec 15 09:00:00 2026  \n  800 -1 1 Mon\n";
        let rows = parse_claude_process_table(table);
        let desc = claude_descendants(&rows, &[100]);
        let pids: Vec<i64> = desc.iter().map(|r| r.pid).collect();
        assert_eq!(pids, vec![200, 300, 600, 301]);

        let desc = claude_descendants(&rows, &[300, 200]);
        let pids: Vec<i64> = desc.iter().map(|r| r.pid).collect();
        assert_eq!(pids, vec![600, 301]);

        let desc = claude_descendants(&rows, &[999]);
        assert!(desc.is_empty());

        let cycle_rows = vec![row(1, 2, 1, "a"), row(2, 1, 1, "b")];
        let desc = claude_descendants(&cycle_rows, &[1]);
        assert_eq!(desc, vec![row(2, 1, 1, "b")]);
    }

    #[test]
    fn tracker() {
        let table = "  100     1   100 Mon Dec 14 10:00:00 2026\n  200   100   100 Mon Dec 14 10:00:01 2026\n  300   200   300 Mon Dec 14 10:00:02 2026\n  301   300   300 Mon Dec 14 10:00:03 2026\n  400     1   400 Mon Dec 14 10:00:04 2026\n  600\t200\t100\tTue Dec 15 09:00:00 2026  \n  800 -1 1 Mon\n";
        let rows = parse_claude_process_table(table);
        let mut tracker = ClaudeDescendantTracker::new(100);
        let running = tracker.record(&rows, true);
        assert_eq!(running.len(), 7);
        let keys: Vec<String> = tracker.tracked().iter().map(|(k, _)| k.clone()).collect();
        assert_eq!(
            keys,
            vec![
                "200 Mon Dec 14 10:00:01 2026",
                "300 Mon Dec 14 10:00:02 2026",
                "600 Tue Dec 15 09:00:00 2026",
                "301 Mon Dec 14 10:00:03 2026"
            ]
        );

        let table2 = "  300   200   300 Mon Dec 14 10:00:02 2026\n  301   300   300 Mon Dec 14 10:00:03 2026\n  302   301   300 Mon Dec 14 10:00:09 2026\n  100     1   100 Wed Dec 16 00:00:00 2026\n  101   100   100 Wed Dec 16 00:00:01 2026\n";
        let rows2 = parse_claude_process_table(table2);
        let _running2 = tracker.record(&rows2, false);
        let keys2: Vec<String> = tracker.tracked().iter().map(|(k, _)| k.clone()).collect();
        assert_eq!(
            keys2,
            vec![
                "300 Mon Dec 14 10:00:02 2026",
                "301 Mon Dec 14 10:00:03 2026",
                "302 Mon Dec 14 10:00:09 2026"
            ]
        );

        let _running_empty = tracker.record(&[], false);
        let keys3: Vec<String> = tracker.tracked().iter().map(|(k, _)| k.clone()).collect();
        assert_eq!(keys2, keys3);

        let table4 = "  301   1   300 Mon Dec 14 10:00:03 2026\n  302   301   300 Mon Dec 14 10:00:09 2026\n  999 1 999 x\n";
        let rows4 = parse_claude_process_table(table4);
        tracker.record(&rows4, false);
        let keys4: Vec<String> = tracker.tracked().iter().map(|(k, _)| k.clone()).collect();
        assert_eq!(
            keys4,
            vec![
                "301 Mon Dec 14 10:00:03 2026",
                "302 Mon Dec 14 10:00:09 2026"
            ]
        );
    }

    #[test]
    fn kill_target() {
        assert_eq!(
            claude_descendant_kill_target(&row(300, 200, 300, "x")),
            KillTarget::ProcessGroup(300)
        );
        assert_eq!(
            claude_descendant_kill_target(&row(301, 300, 300, "x")),
            KillTarget::Process(301)
        );
    }
}
