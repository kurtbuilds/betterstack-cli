//! `betterstack logs`: search, count and run SQL over a log source.

use std::io::Read;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use jiff::Timestamp;
use serde_json::{Map, Value};

use crate::api::{Api, Source};
use crate::output::{Out, cell, print_jsonl, print_table};
use crate::time::{format_secs, parse_duration, parse_when, short};

const LEVELS: [&str; 5] = ["TRACE", "DEBUG", "INFO", "WARN", "ERROR"];
const DEFAULT_SINCE: &str = "1h";

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct LogsCmd {
    #[command(subcommand)]
    pub command: Option<LogsSub>,
    #[command(flatten)]
    pub search: SearchArgs,
}

#[derive(Subcommand)]
pub enum LogsSub {
    /// Run SQL against the source.
    ///
    /// {{source}}, {{start_time}}, {{end_time}} and {{time}} are filled in by Better Stack; {{source}} covers both
    /// recent and archived logs. Fields sit in the `raw` JSON column:
    /// JSONExtractString(raw, 'message'), JSONExtractInt(raw, 'status').
    #[command(after_help = "Example:\n  betterstack logs sql --since 7d \"SELECT JSONExtractString(raw, '_SYSTEMD_UNIT') AS unit, count() AS n FROM {{source}} WHERE dt BETWEEN {{start_time}} AND {{end_time}} GROUP BY unit ORDER BY n DESC\"")]
    Sql(SqlArgs),
    /// List log sources: id, name, retention and the tables behind them.
    Sources,
}

#[derive(Args)]
pub struct WindowArgs {
    /// Start of the window: a duration ago (30m, 2h, 7d), a date or date-time
    /// (UTC unless an offset is given), or `now` [default: 1h].
    #[arg(short, long, value_name = "WHEN", conflicts_with = "around")]
    pub since: Option<String>,
    /// End of the window, same forms as --since.
    #[arg(long, value_name = "WHEN", default_value = "now", conflicts_with = "around")]
    pub until: String,
    /// Search both sides of one moment, e.g. --around 2026-12-08T21:05:10.
    #[arg(long, value_name = "WHEN")]
    pub around: Option<String>,
    /// How far each side of --around to look.
    #[arg(long, value_name = "DURATION", default_value = "5m", requires = "around")]
    pub window: String,
}

impl WindowArgs {
    /// The window, and whether it is the unasked-for default.
    pub fn resolve(&self) -> Result<(Timestamp, Timestamp, bool)> {
        let now = Timestamp::now();
        if let Some(around) = &self.around {
            let at = parse_when(around, now)?;
            let w = parse_duration(&self.window)?;
            return Ok((at.checked_sub(w)?, at.checked_add(w)?, false));
        }
        let start = parse_when(self.since.as_deref().unwrap_or(DEFAULT_SINCE), now)?;
        let end = parse_when(&self.until, now)?;
        if start >= end {
            bail!("the window is empty: {} is not before {}", short(start), short(end));
        }
        Ok((start, end, self.since.is_none()))
    }
}

#[derive(Args)]
pub struct SearchArgs {
    /// Text that must appear somewhere in the log line (any field,
    /// case-insensitive). Several terms must all appear.
    #[arg(value_name = "TEXT")]
    pub search: Vec<String>,
    /// systemd unit: `api` matches every api*.service; a name with a
    /// dot matches exactly. Repeat for several.
    #[arg(short, long, value_name = "UNIT")]
    pub unit: Vec<String>,
    /// This level and above: trace, debug, info, warn, error.
    #[arg(short, long, value_name = "LEVEL", conflicts_with = "only_level")]
    pub level: Option<String>,
    /// Exactly these levels, comma-separated: --only-level warn,error.
    #[arg(long, value_name = "LEVELS", value_delimiter = ',')]
    pub only_level: Vec<String>,
    /// Field filter, KEY=VALUE or KEY!=VALUE, repeatable: -f status=500
    /// -f retry=true. Nested keys use dots: -f http.method=POST.
    #[arg(short, long, value_name = "KEY=VALUE")]
    pub field: Vec<String>,
    #[command(flatten)]
    pub window: WindowArgs,
    /// Most rows to return (1 to 1000).
    #[arg(short = 'n', long, default_value_t = 100, value_parser = clap::value_parser!(u32).range(1..=1000))]
    pub limit: u32,
    /// Take the oldest rows in the window instead of the newest.
    #[arg(long)]
    pub oldest: bool,
    /// Count matching lines grouped by a field (message, unit, level, or any
    /// field name) instead of listing them, biggest first.
    #[arg(short = 'c', long, value_name = "FIELD")]
    pub count_by: Option<String>,
    /// With --count-by, also split the counts into time buckets: --per 1h.
    #[arg(long, value_name = "DURATION", requires = "count_by")]
    pub per: Option<String>,
}

#[derive(Args)]
pub struct SqlArgs {
    /// The SQL, or `-` to read it from stdin.
    #[arg(value_name = "SQL", required_unless_present = "file", conflicts_with = "file")]
    pub sql: Option<String>,
    /// Read the SQL from a file.
    #[arg(long, value_name = "PATH")]
    pub file: Option<String>,
    #[command(flatten)]
    pub window: WindowArgs,
    /// Row limit when the SQL has neither LIMIT nor GROUP BY (1 to 1000;
    /// Better Stack's default is 500).
    #[arg(short = 'n', long, value_parser = clap::value_parser!(u32).range(1..=1000))]
    pub limit: Option<u32>,
}

pub fn run(api: &Api, source: Option<&str>, out: &Out, cmd: LogsCmd) -> Result<()> {
    match cmd.command {
        Some(LogsSub::Sources) => sources(api, out),
        Some(LogsSub::Sql(args)) => sql(api, &api.resolve_source(source)?, out, args),
        None => search(api, &api.resolve_source(source)?, out, cmd.search),
    }
}

/// A SQL string literal.
pub fn sql_str(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// The JSONExtract key arguments for `a.b.c`.
fn json_path(key: &str) -> String {
    key.split('.').map(sql_str).collect::<Vec<_>>().join(", ")
}

/// A field of `raw` as text: strings unquoted, numbers and booleans as JSON.
fn field_expr(key: &str) -> String {
    match key {
        "unit" => "replaceOne(JSONExtractString(raw, '_SYSTEMD_UNIT'), '.service', '')".into(),
        _ => {
            let p = json_path(key);
            format!("if(JSONExtractString(raw, {p}) != '', JSONExtractString(raw, {p}), JSONExtractRaw(raw, {p}))")
        }
    }
}

fn level_index(level: &str) -> Result<usize> {
    let up = level.to_ascii_uppercase();
    let up = if up == "WARNING" { "WARN".to_string() } else { up };
    LEVELS.iter().position(|l| *l == up).with_context(|| format!("unknown level {level:?}: use trace, debug, info, warn or error"))
}

fn level_list(levels: &[&str]) -> String {
    levels.iter().map(|l| sql_str(l)).collect::<Vec<_>>().join(", ")
}

/// The WHERE conditions for the search flags.
fn conditions(args: &SearchArgs) -> Result<Vec<String>> {
    let mut conds = vec!["dt >= {{start_time}}".to_string(), "dt < {{end_time}}".to_string()];
    for term in &args.search {
        // `raw` is JSON text, so search for the term as it is escaped there.
        let encoded = serde_json::to_string(term)?;
        let encoded = &encoded[1..encoded.len() - 1];
        let like = encoded.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        conds.push(format!("raw ILIKE {}", sql_str(&format!("%{like}%"))));
    }
    if !args.unit.is_empty() {
        let units: Vec<String> = args
            .unit
            .iter()
            .map(|u| {
                let col = "JSONExtractString(raw, '_SYSTEMD_UNIT')";
                if u.contains('.') {
                    format!("{col} = {}", sql_str(u))
                } else {
                    let like = u.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
                    format!("{col} LIKE {}", sql_str(&format!("{like}%")))
                }
            })
            .collect();
        conds.push(format!("({})", units.join(" OR ")));
    }
    if let Some(level) = &args.level {
        let from = level_index(level)?;
        conds.push(format!("JSONExtractString(raw, 'level') IN ({})", level_list(&LEVELS[from..])));
    }
    if !args.only_level.is_empty() {
        let levels = args.only_level.iter().map(|l| level_index(l).map(|i| LEVELS[i])).collect::<Result<Vec<_>>>()?;
        conds.push(format!("JSONExtractString(raw, 'level') IN ({})", level_list(&levels)));
    }
    for f in &args.field {
        let (key, op, value) = if let Some((k, v)) = f.split_once("!=") {
            (k, "!=", v)
        } else if let Some((k, v)) = f.split_once('=') {
            (k, "=", v)
        } else {
            bail!("bad --field {f:?}: expected KEY=VALUE or KEY!=VALUE");
        };
        conds.push(format!("{} {op} {}", field_expr(key.trim()), sql_str(value)));
    }
    Ok(conds)
}

fn search_sql(args: &SearchArgs) -> Result<String> {
    let conds = conditions(args)?.join("\n  AND ");
    if let Some(by) = &args.count_by {
        let bucket = match &args.per {
            Some(per) => Some(format!("toStartOfInterval(dt, INTERVAL {} SECOND)", parse_duration(per)?.as_secs())),
            None => None,
        };
        let (select, group, order) = match &bucket {
            Some(b) => (format!("{b} AS bucket, "), "bucket, key", "bucket, n DESC"),
            None => (String::new(), "key", "n DESC"),
        };
        return Ok(format!(
            "SELECT {select}{} AS key, count() AS n\nFROM {{{{source}}}}\nWHERE {conds}\nGROUP BY {group}\nORDER BY {order}\nLIMIT {}",
            field_expr(by),
            args.limit
        ));
    }
    let dir = if args.oldest { "ASC" } else { "DESC" };
    Ok(format!("SELECT dt, raw\nFROM {{{{source}}}}\nWHERE {conds}\nORDER BY dt {dir}\nLIMIT {}", args.limit))
}

/// The stderr line saying what was searched, so an empty result is never
/// mistaken for "nothing happened" when the window was wrong.
fn header(source: &Source, start: Timestamp, end: Timestamp, default: bool, rows: usize, limit: Option<u32>) {
    let span = format_secs(end.duration_since(start).as_secs());
    let name = if source.name == source.id { source.id.clone() } else { format!("{} ({})", source.name, source.id) };
    let mut line = format!("# {name}: {} → {} ({span}), {rows} rows", short(start), short(end));
    if limit.is_some_and(|l| rows as u32 >= l) {
        line.push_str(" [hit the row limit: narrow the window or raise --limit (max 1000)]");
    } else if default {
        line.push_str(&format!(" [default window: last {DEFAULT_SINCE}; widen with --since 7d]"));
    }
    eprintln!("{line}");
}

fn search(api: &Api, source: &Source, out: &Out, args: SearchArgs) -> Result<()> {
    let (start, end, default) = args.window.resolve()?;
    let sql = search_sql(&args)?;
    if std::env::var_os("BETTERSTACK_DEBUG").is_some() {
        eprintln!("{sql}");
    }
    let result = api.query(source, &sql, start, end, Some(args.limit))?;
    header(source, start, end, default, result.rows.len(), Some(args.limit));

    if args.count_by.is_some() {
        let field = args.count_by.as_deref().unwrap_or("key");
        if out.json {
            let rows: Vec<Value> = result.rows.into_iter().map(|mut r| {
                if let Some(k) = r.remove("key") { r.insert(field.to_string(), k); }
                Value::Object(r)
            }).collect();
            print_jsonl(&rows);
            return Ok(());
        }
        let mut headers = vec![];
        if args.per.is_some() { headers.push("BUCKET"); }
        headers.extend(["COUNT", field]);
        let rows: Vec<Vec<String>> = result.rows.iter().map(|r| {
            let mut row = vec![];
            if args.per.is_some() { row.push(cell(&r["bucket"])); }
            row.push(cell(&r["n"]));
            row.push(cell(&r["key"]));
            row
        }).collect();
        print_table(out, &headers, &rows);
        return Ok(());
    }

    let mut rows = result.rows;
    if !args.oldest {
        rows.reverse(); // newest N, printed oldest first like `tail`
    }
    for row in &rows {
        let dt = row.get("dt").and_then(Value::as_str).unwrap_or("");
        let raw = row.get("raw").and_then(Value::as_str).unwrap_or("");
        print_line(out, dt, raw);
    }
    Ok(())
}

/// journald and vector bookkeeping, hidden unless --full.
fn is_noise(key: &str) -> bool {
    key.starts_with('_')
        || key.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        || matches!(key, "host" | "source_type" | "timestamp")
}

fn unit_of(fields: &Map<String, Value>) -> String {
    let unit = fields.get("_SYSTEMD_UNIT").or_else(|| fields.get("SYSLOG_IDENTIFIER")).and_then(Value::as_str).unwrap_or("");
    unit.strip_suffix(".service").unwrap_or(unit).to_string()
}

fn print_line(out: &Out, dt: &str, raw: &str) {
    let Ok(Value::Object(fields)) = serde_json::from_str::<Value>(raw) else {
        if out.json {
            println!("{}", serde_json::json!({ "dt": dt, "raw": raw }));
        } else {
            println!("{dt}  {}", out.clip(raw, 500));
        }
        return;
    };

    if out.json {
        let mut obj = Map::new();
        obj.insert("dt".into(), dt.into());
        obj.insert("unit".into(), unit_of(&fields).into());
        for (k, v) in &fields {
            if out.full || !is_noise(k) {
                obj.insert(k.clone(), v.clone());
            }
        }
        println!("{}", Value::Object(obj));
        return;
    }

    // "2026-12-11 20:03:28.408659" -> "12-11 20:03:28.408"
    let when = dt.get(5..23).unwrap_or(dt);
    let level = fields.get("level").and_then(Value::as_str).unwrap_or("");
    let level_text = format!("{level:<5}");
    let level_text = match level {
        "ERROR" => out.paint("31", &level_text),
        "WARN" => out.paint("33", &level_text),
        "DEBUG" | "TRACE" => out.paint("2", &level_text),
        _ => level_text,
    };
    let message = fields.get("message").map(cell).unwrap_or_default();
    let mut line = format!("{}  {level_text}  {}  {}", out.paint("2", when), out.paint("36", &unit_of(&fields)), out.clip(&message, 500));
    for (k, v) in &fields {
        if matches!(k.as_str(), "level" | "message" | "target") || (!out.full && is_noise(k)) {
            continue;
        }
        line.push_str(&format!("  {}={}", out.paint("2", k), out.clip(&cell(v), 200)));
    }
    println!("{line}");
}

fn read_sql(args: &SqlArgs) -> Result<String> {
    let text = match (&args.sql, &args.file) {
        (_, Some(path)) => std::fs::read_to_string(path).with_context(|| format!("reading {path}"))?,
        (Some(s), None) if s == "-" => {
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf)?;
            buf
        }
        (Some(s), None) => s.clone(),
        (None, None) => unreachable!("clap requires SQL or --file"),
    };
    if text.trim().is_empty() {
        bail!("the SQL is empty");
    }
    Ok(text)
}

fn sql(api: &Api, source: &Source, out: &Out, args: SqlArgs) -> Result<()> {
    let text = read_sql(&args)?;
    if text.contains("remote(") && !text.contains("{{source}}") {
        eprintln!("# note: remote(...) holds only recent logs (about the last hour); {{{{source}}}} covers recent and archived logs");
    }
    let (start, end, default) = args.window.resolve()?;
    let result = api.query(source, &text, start, end, args.limit)?;
    header(source, start, end, default, result.rows.len(), args.limit);
    print_rows(out, &result.rows);
    Ok(())
}

/// Print query rows as a table, or as JSON lines.
pub fn print_rows(out: &Out, rows: &[Map<String, Value>]) {
    if out.json {
        let values: Vec<Value> = rows.iter().cloned().map(Value::Object).collect();
        print_jsonl(&values);
        return;
    }
    let Some(first) = rows.first() else { return };
    let headers: Vec<&str> = first.keys().map(String::as_str).collect();
    let table: Vec<Vec<String>> = rows.iter().map(|r| headers.iter().map(|h| cell(&r[*h])).collect()).collect();
    print_table(out, &headers, &table);
}

fn sources(api: &Api, out: &Out) -> Result<()> {
    let sources = api.sources()?;
    if out.json {
        print_jsonl(&sources);
        return Ok(());
    }
    let rows: Vec<Vec<String>> = sources
        .iter()
        .map(|s| {
            let a = &s["attributes"];
            vec![
                cell(&s["id"]),
                cell(&a["name"]),
                cell(&a["platform"]),
                a["source_types"].as_array().map(|t| t.iter().map(cell).collect::<Vec<_>>().join(",")).unwrap_or_default(),
                format!("{}d", cell(&a["logs_retention"])),
                cell(&a["query_collections"]["recent"]["logs"]),
                cell(&a["query_collections"]["s3"]),
            ]
        })
        .collect();
    print_table(out, &["ID", "NAME", "PLATFORM", "TYPES", "RETENTION", "RECENT TABLE", "ARCHIVE TABLE"], &rows);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct T {
        #[command(flatten)]
        s: SearchArgs,
    }

    fn sql_for(args: &[&str]) -> String {
        let t = T::try_parse_from(std::iter::once("t").chain(args.iter().copied())).unwrap();
        search_sql(&t.s).unwrap()
    }

    #[test]
    fn builds_filters() {
        let sql = sql_for(&["timeout", "-u", "api", "-l", "warn", "-f", "status=500", "-f", "url!=x"]);
        assert!(sql.contains("raw ILIKE '%timeout%'"), "{sql}");
        assert!(sql.contains("JSONExtractString(raw, '_SYSTEMD_UNIT') LIKE 'api%'"), "{sql}");
        assert!(sql.contains("IN ('WARN', 'ERROR')"), "{sql}");
        assert!(sql.contains("JSONExtractRaw(raw, 'status')) = '500'"), "{sql}");
        assert!(sql.contains("!= 'x'"), "{sql}");
        assert!(sql.contains("ORDER BY dt DESC\nLIMIT 100"), "{sql}");
        assert!(sql.contains("FROM {{source}}"), "{sql}");
    }

    #[test]
    fn escapes() {
        let sql = sql_for(&["it's 50%_\"x\""]);
        assert!(sql.contains(r#"raw ILIKE '%it\'s 50\\%\\_\\\\"x\\\\"%'"#), "{sql}");
        assert_eq!(sql_str(r"a'b\c"), r"'a\'b\\c'");
    }

    #[test]
    fn count_by() {
        let sql = sql_for(&["-c", "message", "--per", "1h", "--only-level", "warn,error"]);
        assert!(sql.contains("toStartOfInterval(dt, INTERVAL 3600 SECOND) AS bucket"), "{sql}");
        assert!(sql.contains("GROUP BY bucket, key"), "{sql}");
        assert!(sql.contains("IN ('WARN', 'ERROR')"), "{sql}");
    }
}
