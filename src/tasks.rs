//! The user's task list, .nr/tasks.md in the workspace, as markdown
//! checkboxes. The model may read it and tick a finished task; adding,
//! rewording or removing tasks is the user's alone.

use std::{fs, io, path::Path};

const OPEN: &str = "- [ ] ";

/// The open tasks: their line and text; none when there is no list.
pub fn open(path: &Path) -> Result<Vec<(usize, String)>, String> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.to_string()),
    };
    let lines = text.split('\n').enumerate();
    Ok(lines.filter_map(|(i, l)| Some((i, l.trim_start().strip_prefix(OPEN)?.trim().to_string()))).collect())
}

/// Marks open task n done, changing that one line, and returns its text.
pub fn tick(path: &Path, n: usize) -> Result<String, String> {
    let ts = open(path)?;
    let (at, what) = n.checked_sub(1).and_then(|i| ts.get(i)).ok_or_else(|| format!("no open task {n} (there are {})", ts.len()))?;
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let mut lines: Vec<String> = text.split('\n').map(String::from).collect();
    lines[*at] = lines[*at].replacen("- [ ]", "- [x]", 1);
    fs::write(path, lines.join("\n")).map_err(|e| e.to_string())?;
    Ok(what.clone())
}

pub fn format(ts: &[(usize, String)]) -> String {
    if ts.is_empty() {
        return "no open tasks".into();
    }
    ts.iter().enumerate().map(|(i, (_, t))| format!("{}. {t}", i + 1)).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_one_line_only() {
        let p = crate::util::temp("tasks").join("tasks.md");
        assert_eq!(format(&open(&p).unwrap()), "no open tasks");
        fs::write(&p, "# Mine\n- [x] old\n- [ ] one\r\n  - [ ] two\ntext\n").unwrap();
        assert_eq!(format(&open(&p).unwrap()), "1. one\n2. two");
        assert_eq!(tick(&p, 2).unwrap(), "two");
        assert_eq!(fs::read_to_string(&p).unwrap(), "# Mine\n- [x] old\n- [ ] one\r\n  - [x] two\ntext\n");
        assert!(tick(&p, 2).is_err() && tick(&p, 0).is_err());
    }
}
