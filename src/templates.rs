use chrono::{Local, NaiveDate, TimeZone};
use minijinja::{path_loader, Environment};

use crate::config;

pub fn environment() -> Environment<'static> {
    let mut env = Environment::new();
    env.set_loader(path_loader(config::templates_dir()));
    env.add_filter("ts_date", |ts: i64| ts_date(ts));
    env.add_filter("day_fmt", |day: String| day_fmt(&day));
    env.add_filter("comma", |n: i64| commas(n));
    env.add_filter("read_hm", |s: i64| read_hm(s));
    env.add_test("startswith", |value: String, prefix: String| value.starts_with(&prefix));
    env
}

pub fn render(env: &Environment<'static>, name: &str, context: impl serde::Serialize) -> String {
    env.get_template(name)
        .and_then(|template| template.render(context))
        .unwrap_or_else(|error| format!("template error: {error}"))
}

fn local_day(ts: i64) -> Option<chrono::DateTime<Local>> {
    Local.timestamp_opt(ts, 0).single()
}

fn pretty(date: chrono::DateTime<Local>) -> String {
    format!("{} {}", date.format("%-d"), date.format("%b %Y"))
}

fn ts_date(ts: i64) -> String {
    local_day(ts).map(pretty).unwrap_or_default()
}

fn day_fmt(day: &str) -> String {
    NaiveDate::parse_from_str(day, "%Y-%m-%d")
        .ok()
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .and_then(|naive| Local.from_local_datetime(&naive).single())
        .map(pretty)
        .unwrap_or_default()
}

fn commas(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 {
        format!("-{out}")
    } else {
        out
    }
}

fn read_hm(seconds: i64) -> String {
    let (h, m) = (seconds / 3600, seconds % 3600 / 60);
    if h != 0 && m != 0 {
        format!("{h}h {m:02}min")
    } else if h != 0 {
        format!("{h}h")
    } else {
        format!("{m}min")
    }
}
