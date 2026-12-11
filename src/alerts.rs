//! `betterstack alert(s)`: list, show, create, pause and resume SQL alerts.

use std::io::Read;

use anyhow::{Context, Result, bail};
use clap::{ArgGroup, Args, Subcommand, ValueEnum};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};

use crate::api::{Api, Source};
use crate::output::{Out, cell, print_jsonl, print_table};
use crate::time::{format_secs, parse_duration};

#[derive(Args)]
pub struct AlertCmd {
    #[command(subcommand)]
    pub command: Option<AlertSub>,
}

#[derive(Subcommand)]
pub enum AlertSub {
    /// List alerts (the default).
    List,
    /// Show an alert, its settings and the SQL it runs.
    Show { id: String },
    /// Create an alert on a SQL query: an exploration holding the query, then
    /// a threshold alert on it.
    New(Box<NewArgs>),
    /// Pause an alert.
    Pause { id: String },
    /// Resume a paused alert.
    Resume { id: String },
}

#[derive(Clone, Copy, ValueEnum)]
enum Notify {
    Email,
    Push,
    Sms,
    Call,
    Critical,
}

#[derive(Clone, Copy, ValueEnum)]
enum Missing {
    /// No data counts as 0.
    Zero,
    /// No data never fires.
    Ignore,
    /// No data repeats the last value.
    Previous,
}

#[derive(Args)]
#[command(group(ArgGroup::new("threshold").required(true).args(["above", "at_least", "below", "at_most"])))]
#[command(group(ArgGroup::new("query").required(true).args(["sql", "sql_file"])))]
#[command(after_help = "\
The SQL must return a `value` column per `time` bucket, and may return a `series`
column for one line per series. {{source}}, {{time}}, {{start_time}} and
{{end_time}} are filled in by Better Stack. Example, 30+ server errors on one
path in 30 minutes:

  betterstack alert new --name 'HTTP 5xx by path' --at-least 30 --window 30m --per-series \\
    --incident-name '{{series}}: {{current_value}} 5xx in 30 min' \\
    --sql \"SELECT {{time}} AS time, JSONExtractString(raw, 'path') AS series, count() AS value
           FROM {{source}} WHERE dt BETWEEN {{start_time}} AND {{end_time}}
           AND JSONExtractInt(raw, 'status') >= 500 GROUP BY time, series\"")]
pub struct NewArgs {
    /// Alert name (also the exploration's name).
    #[arg(long)]
    name: String,
    /// The SQL the alert runs.
    #[arg(long)]
    sql: Option<String>,
    /// Read the SQL from a file, or `-` for stdin.
    #[arg(long, value_name = "PATH")]
    sql_file: Option<String>,
    /// Fire when the value is above N.
    #[arg(long, value_name = "N")]
    above: Option<f64>,
    /// Fire when the value is N or more.
    #[arg(long, value_name = "N")]
    at_least: Option<f64>,
    /// Fire when the value is below N.
    #[arg(long, value_name = "N")]
    below: Option<f64>,
    /// Fire when the value is N or less.
    #[arg(long, value_name = "N")]
    at_most: Option<f64>,
    /// The data each check looks at, which is also the bucket size.
    #[arg(long, value_name = "DURATION", default_value = "5m")]
    window: String,
    /// How often to check [default: the window, at most 5m].
    #[arg(long, value_name = "DURATION")]
    check: Option<String>,
    /// How long the condition must hold before an incident starts.
    #[arg(long, value_name = "DURATION")]
    confirm: Option<String>,
    /// How long the value must stay recovered to resolve the incident
    /// [default: the window].
    #[arg(long, value_name = "DURATION")]
    recovery: Option<String>,
    /// One incident per series instead of one for the whole alert.
    #[arg(long)]
    per_series: bool,
    /// Incident title; may use {{series}} and {{current_value}}.
    #[arg(long, value_name = "TEMPLATE")]
    incident_name: Option<String>,
    /// Who gets told, comma-separated.
    #[arg(long, value_delimiter = ',', default_value = "email")]
    notify: Vec<Notify>,
    /// What a check does when the query returns no rows.
    #[arg(long, value_enum, default_value = "zero")]
    missing: Missing,
    /// Chart description on the exploration.
    #[arg(long)]
    description: Option<String>,
    /// Create the alert paused.
    #[arg(long)]
    paused: bool,
    /// Test the SQL and print both request bodies, but create nothing.
    #[arg(long)]
    dry_run: bool,
}

pub fn run(api: &Api, source: Option<&str>, out: &Out, cmd: AlertCmd) -> Result<()> {
    match cmd.command.unwrap_or(AlertSub::List) {
        AlertSub::List => list(api, out),
        AlertSub::Show { id } => show(api, out, &id),
        AlertSub::New(args) => new(api, &api.resolve_source(source)?, out, *args),
        AlertSub::Pause { id } => set_paused(api, out, &id, true),
        AlertSub::Resume { id } => set_paused(api, out, &id, false),
    }
}

fn operator_symbol(op: &str) -> &str {
    match op {
        "higher_than" => ">",
        "higher_than_or_equal" => ">=",
        "lower_than" => "<",
        "lower_than_or_equal" => "<=",
        "equal" => "=",
        "not_equal" => "!=",
        "increases_by" => "rises by %",
        "decreases_by" => "falls by %",
        "changes_by" => "changes by %",
        other => other,
    }
}

fn number(v: &Value) -> String {
    match v.as_f64() {
        Some(f) if f.fract() == 0.0 => format!("{}", f as i64),
        Some(f) => f.to_string(),
        None => cell(v),
    }
}

fn condition(a: &Value) -> String {
    let mut s = match a["alert_type"].as_str() {
        Some("anomaly_rrcf") => "anomaly".to_string(),
        _ => {
            let value = if a["string_value"].is_string() { cell(&a["string_value"]) } else { number(&a["value"]) };
            format!("{} {value}", operator_symbol(a["operator"].as_str().unwrap_or("")))
        }
    };
    if a["incident_per_series"].as_bool() == Some(true) {
        s.push_str(" per series");
    }
    s
}

fn secs(v: &Value) -> String {
    v.as_i64().map(format_secs).unwrap_or_else(|| "-".into())
}

fn state(a: &Value) -> String {
    if a["paused"].as_bool() == Some(true) {
        match a["paused_reason"].as_str() {
            Some(r) if r != "Manually paused" => format!("paused ({r})"),
            _ => "paused".into(),
        }
    } else {
        "active".into()
    }
}

fn list(api: &Api, out: &Out) -> Result<()> {
    let alerts = api.get_all("/api/v3/alerts")?;
    if out.json {
        print_jsonl(&alerts);
        return Ok(());
    }
    if alerts.is_empty() {
        eprintln!("# no alerts");
        return Ok(());
    }
    let rows: Vec<Vec<String>> = alerts
        .iter()
        .map(|al| {
            let a = &al["attributes"];
            vec![
                cell(&al["id"]),
                state(a),
                condition(a),
                secs(&a["query_period"]),
                secs(&a["check_period"]),
                cell(&a["exploration_id"]),
                cell(&a["name"]),
            ]
        })
        .collect();
    print_table(out, &["ID", "STATE", "CONDITION", "WINDOW", "CHECK", "EXPLORATION", "NAME"], &rows);
    Ok(())
}

fn notifications(a: &Value) -> String {
    let on: Vec<&str> = ["email", "push", "sms", "call", "critical_alert"]
        .into_iter()
        .filter(|k| a[*k].as_bool() == Some(true))
        .collect();
    let target = match &a["escalation_target"] {
        Value::String(s) => s.clone(),
        Value::Null => "current_team".into(),
        other => other.as_object().and_then(|o| o.get("policy_name").or(o.get("team_name"))).map(cell).unwrap_or(other.to_string()),
    };
    let channels = if on.is_empty() { "none".to_string() } else { on.join(", ") };
    format!("{channels} → {target}")
}

fn show(api: &Api, out: &Out, id: &str) -> Result<()> {
    let alert = api.get(&format!("/api/v3/alerts/{id}"))?;
    let a = &alert["data"]["attributes"];
    let exploration_id = cell(&a["exploration_id"]);
    let exploration = if exploration_id.is_empty() {
        Value::Null
    } else {
        api.get(&format!("/api/v3/explorations/{exploration_id}"))?
    };
    if out.json {
        println!("{}", json!({ "alert": alert["data"], "exploration": exploration["data"] }));
        return Ok(());
    }

    println!("{}", out.paint("1", &format!("Alert {id}: {}", cell(&a["name"]))));
    let mut fields = vec![
        ("state", state(a)),
        ("condition", format!("value {} ({})", condition(a), cell(&a["alert_type"]))),
        (
            "window",
            format!(
                "{} (buckets {}), checked every {}",
                secs(&a["query_period"]),
                secs(&a["aggregation_interval"]),
                secs(&a["check_period"])
            ),
        ),
        (
            "incident",
            format!(
                "after {}; resolves after {} recovered",
                secs(&a["confirmation_period"]),
                if a["recovery_period"].is_null() { "never".into() } else { secs(&a["recovery_period"]) }
            ),
        ),
        ("missing data", cell(&a["on_missing_data"])),
        ("notify", notifications(a)),
    ];
    if a["incident_name"].is_string() {
        fields.push(("incident name", cell(&a["incident_name"])));
    }
    if a["source_variable"].is_string() {
        fields.push(("source", cell(&a["source_variable"])));
    }
    fields.push(("created", cell(&a["created_at"])));
    for (k, v) in fields {
        println!("  {k:<14}{v}");
    }

    let e = &exploration["data"]["attributes"];
    if e.is_object() {
        println!();
        println!(
            "{}",
            out.paint("1", &format!("Exploration {exploration_id}: {} ({})", cell(&e["name"]), cell(&e["chart"]["chart_type"])))
        );
        if let Some(d) = e["chart"]["description"].as_str().filter(|d| !d.is_empty()) {
            println!("  {d}");
        }
        for q in e["queries"].as_array().into_iter().flatten() {
            println!("  query {:?} ({}):", cell(&q["name"]), cell(&q["query_type"]));
            let sql = q["sql_query"].as_str().map(str::to_string).unwrap_or_else(|| q.to_string());
            for line in sql.lines() {
                println!("    {line}");
            }
        }
    }
    Ok(())
}

fn set_paused(api: &Api, out: &Out, id: &str, paused: bool) -> Result<()> {
    let alert = api.patch(&format!("/api/v3/alerts/{id}"), &json!({ "paused": paused }))?;
    if out.json {
        println!("{}", alert["data"]);
    } else {
        let a = &alert["data"]["attributes"];
        println!("{id} {}: {}", state(a), cell(&a["name"]));
    }
    Ok(())
}

fn read_sql(args: &NewArgs) -> Result<String> {
    let text = match (&args.sql, &args.sql_file) {
        (Some(s), _) => s.clone(),
        (None, Some(p)) if p == "-" => {
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf)?;
            buf
        }
        (None, Some(p)) => std::fs::read_to_string(p).with_context(|| format!("reading {p}"))?,
        (None, None) => unreachable!("clap requires --sql or --sql-file"),
    };
    let text = text.trim().to_string();
    if text.is_empty() {
        bail!("the SQL is empty");
    }
    Ok(text)
}

fn new(api: &Api, source: &Source, out: &Out, args: NewArgs) -> Result<()> {
    let sql = read_sql(&args)?;
    let (operator, value) = match (args.above, args.at_least, args.below, args.at_most) {
        (Some(v), ..) => ("higher_than", v),
        (_, Some(v), ..) => ("higher_than_or_equal", v),
        (_, _, Some(v), _) => ("lower_than", v),
        (.., Some(v)) => ("lower_than_or_equal", v),
        _ => unreachable!("clap requires a threshold"),
    };
    let window = parse_duration(&args.window)?.as_secs();
    let check = match &args.check {
        Some(c) => parse_duration(c)?.as_secs(),
        None => window.min(300),
    };
    let confirm = args.confirm.as_deref().map(parse_duration).transpose()?.map_or(0, |d| d.as_secs());
    let recovery = args.recovery.as_deref().map(parse_duration).transpose()?.map_or(window, |d| d.as_secs());

    // Test the SQL before creating anything.
    let end = Timestamp::now();
    let start = end.checked_sub(SignedDuration::from_hours(24))?;
    let result = api.query(source, &sql, start, end, None).context("the alert SQL failed a test run")?;
    if let Some(first) = result.rows.first() {
        if !first.contains_key("value") {
            bail!("the SQL must return a `value` column (and `time`, and optionally `series`); it returned: {}", first.keys().cloned().collect::<Vec<_>>().join(", "));
        }
        if !first.contains_key("time") {
            eprintln!("# warning: no `time` column; alerts usually SELECT {{{{time}}}} AS time and GROUP BY time");
        }
    }
    let peak = result
        .rows
        .iter()
        .filter_map(|r| r.get("value").and_then(Value::as_f64).map(|v| (v, r.get("series").map(cell))))
        .max_by(|a, b| a.0.total_cmp(&b.0));
    match peak {
        Some((v, series)) => eprintln!(
            "# SQL test over the last 24h: {} rows, highest value {}{}",
            result.rows.len(),
            number(&json!(v)),
            series.filter(|s| !s.is_empty()).map(|s| format!(" (series {s})")).unwrap_or_default()
        ),
        None => eprintln!("# SQL test over the last 24h: no rows (the query runs, but nothing matched)"),
    }

    let mut chart = json!({ "chart_type": "line_chart" });
    if let Some(d) = &args.description {
        chart["description"] = json!(d);
    }
    let exploration_body = json!({
        "name": args.name,
        "source_id": source.id,
        "source_type": "logs",
        "date_range_from": "now-24h",
        "date_range_to": "now",
        "chart": chart,
        "queries": [{
            "name": args.name,
            "query_type": "sql_expression",
            "source_variable": "source",
            "sql_query": sql,
        }],
    });
    let mut alert_body = json!({
        "exploration_id": "<new exploration id>",
        "name": args.name,
        "alert_type": "threshold",
        "operator": operator,
        "value": value,
        "query_period": window,
        "aggregation_interval": window,
        "check_period": check,
        "confirmation_period": confirm,
        "recovery_period": recovery,
        "on_missing_data": match args.missing {
            Missing::Zero => "treat_as_zero",
            Missing::Ignore => "dont_fire",
            Missing::Previous => "treat_as_previous",
        },
        "incident_per_series": args.per_series,
        "escalation_target": "current_team",
        "paused": args.paused,
    });
    for n in &args.notify {
        let key = match n {
            Notify::Email => "email",
            Notify::Push => "push",
            Notify::Sms => "sms",
            Notify::Call => "call",
            Notify::Critical => "critical_alert",
        };
        alert_body[key] = json!(true);
    }
    if let Some(name) = &args.incident_name {
        alert_body["incident_name"] = json!(name);
    }

    if args.dry_run {
        println!("POST /api/v3/explorations\n{}\n", serde_json::to_string_pretty(&exploration_body)?);
        println!("POST /api/v3/alerts\n{}", serde_json::to_string_pretty(&alert_body)?);
        eprintln!("# dry run: nothing created");
        return Ok(());
    }

    let exploration = api.post("/api/v3/explorations", &exploration_body).context("creating the exploration")?;
    let exploration_id = cell(&exploration["data"]["id"]);
    if exploration_id.is_empty() {
        bail!("unexpected response creating the exploration: {exploration}");
    }
    alert_body["exploration_id"] = json!(exploration_id);
    let alert = match api.post("/api/v3/alerts", &alert_body) {
        Ok(a) => a,
        Err(e) => {
            // Don't leave a half-made alert behind.
            let cleanup = api.delete(&format!("/api/v4/explorations/{exploration_id}"));
            let note = match cleanup {
                Ok(_) => format!("deleted the exploration {exploration_id} it had made"),
                Err(c) => format!("could not delete the exploration {exploration_id}: {c:#}"),
            };
            return Err(e.context(format!("creating the alert failed ({note})")));
        }
    };
    if out.json {
        println!("{}", json!({ "alert": alert["data"], "exploration": exploration["data"] }));
    } else {
        let a = &alert["data"]["attributes"];
        println!(
            "Created alert {} ({}): value {} over {}, checked every {}; exploration {exploration_id}",
            cell(&alert["data"]["id"]),
            state(a),
            condition(a),
            secs(&a["query_period"]),
            secs(&a["check_period"]),
        );
    }
    Ok(())
}
