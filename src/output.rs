//! Plain-text tables, truncation and colour.

use std::io::IsTerminal;

use serde_json::Value;

#[derive(Clone, Copy)]
pub struct Out {
    pub json: bool,
    pub full: bool,
    pub color: bool,
}

impl Out {
    pub fn new(json: bool, full: bool) -> Out {
        let color = !json && std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
        Out { json, full, color }
    }

    /// Cut `s` to `max` characters unless `--full`, and keep it on one line.
    pub fn clip(&self, s: &str, max: usize) -> String {
        let one_line = s.replace('\r', "").replace('\n', "⏎");
        if self.full || one_line.chars().count() <= max {
            return one_line;
        }
        let mut out: String = one_line.chars().take(max).collect();
        out.push('…');
        out
    }

    pub fn paint(&self, code: &str, s: &str) -> String {
        if self.color { format!("\x1b[{code}m{s}\x1b[0m") } else { s.to_string() }
    }
}

/// A JSON value as table text: strings bare, everything else as JSON.
pub fn cell(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Print rows as aligned columns. Every column but the last is capped at 60
/// characters (unless `--full`); the last at 300.
pub fn print_table(out: &Out, headers: &[&str], rows: &[Vec<String>]) {
    let last = headers.len().saturating_sub(1);
    let rows: Vec<Vec<String>> = rows
        .iter()
        .map(|r| r.iter().enumerate().map(|(i, c)| out.clip(c, if i == last { 300 } else { 60 })).collect())
        .collect();
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in &rows {
        for (i, c) in row.iter().enumerate().take(last) {
            widths[i] = widths[i].max(c.chars().count());
        }
    }
    let line = |cells: Vec<String>| {
        let mut s = String::new();
        for (i, c) in cells.iter().enumerate() {
            if i == last {
                s.push_str(c);
            } else {
                s.push_str(&format!("{c:<w$}  ", w = widths[i]));
            }
        }
        s.trim_end().to_string()
    };
    println!("{}", out.paint("1", &line(headers.iter().map(|h| h.to_string()).collect())));
    for row in rows {
        println!("{}", line(row));
    }
}

/// Print one JSON value per line.
pub fn print_jsonl<'a>(items: impl IntoIterator<Item = &'a Value>) {
    for item in items {
        println!("{item}");
    }
}
