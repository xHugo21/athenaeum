use chrono::{Local, NaiveDate, TimeZone};
use minijinja::{path_loader, AutoEscape, Environment, Error, Output, State, Value};

use crate::config;

pub fn environment() -> Environment<'static> {
    let mut env = Environment::new();
    env.set_loader(path_loader(config::templates_dir()));
    env.set_formatter(jinja_formatter);
    env.add_filter("ts_date", |ts: Value| ts_date(as_int(&ts)));
    env.add_filter("day_fmt", |day: String| day_fmt(&day));
    env.add_filter("comma", |n: Value| commas(as_int(&n)));
    env.add_filter("round", |value: f64, precision: Option<i64>| -> f64 {
        let digits = precision.unwrap_or(0).max(0) as usize;
        format!("{value:.digits$}").parse().unwrap_or(value)
    });
    env.add_filter("read_hm", |s: Value| read_hm(as_int(&s)));
    env.add_test("startswith", |value: String, prefix: String| value.starts_with(&prefix));
    env.add_filter("tojson", |value: Value| -> Value {
        Value::from_safe_string(ascii_json(&py_json(&value)))
    });
    env.add_filter(
        "truncate",
        |value: String, length: Option<usize>, killwords: Option<bool>, end: Option<String>| {
            truncate(&value, length.unwrap_or(255), killwords.unwrap_or(false), end)
        },
    );
    env
}

fn as_int(value: &Value) -> i64 {
    value
        .as_i64()
        .or_else(|| f64::try_from(value.clone()).ok().map(|number| number as i64))
        .or_else(|| value.as_str().and_then(|text| text.trim().parse::<f64>().ok()).map(|number| number as i64))
        .unwrap_or(0)
}

fn jinja_formatter(out: &mut Output, state: &State, value: &Value) -> Result<(), Error> {
    let text = value.to_string();
    if state.auto_escape() == AutoEscape::Html && !value.is_safe() {
        out.write_str(&escape_html(&text)).map_err(Error::from)
    } else {
        out.write_str(&text).map_err(Error::from)
    }
}

const TRUNCATE_LEEWAY: usize = 5;

fn truncate(value: &str, length: usize, killwords: bool, end: Option<String>) -> String {
    let end = end.unwrap_or_else(|| "...".to_string());
    if value.chars().count() <= length + TRUNCATE_LEEWAY {
        return value.to_string();
    }
    let cut: String = value.chars().take(length.saturating_sub(end.chars().count())).collect();
    let kept = if killwords { cut.as_str() } else { cut.rsplit_once(' ').map_or(cut.as_str(), |(head, _)| head) };
    format!("{kept}{end}")
}

fn py_json(value: &Value) -> String {
    let mut out = String::new();
    if let Ok(json) = serde_json::to_value(value) {
        write_py_json(&json, &mut out);
    }
    out
}

fn write_py_json(value: &serde_json::Value, out: &mut String) {
    match value {
        serde_json::Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_py_json(item, out);
            }
            out.push(']');
        }
        serde_json::Value::Object(map) => {
            out.push('{');
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                out.push_str(&serde_json::to_string(key).unwrap_or_else(|_| "null".into()));
                out.push_str(": ");
                write_py_json(item, out);
            }
            out.push('}');
        }
        other => out.push_str(&serde_json::to_string(other).unwrap_or_else(|_| "null".into())),
    }
}

fn ascii_json(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        match c {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\'' => out.push_str("\\u0027"),
            c if c.is_ascii() => out.push(c),
            c => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    out
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&#34;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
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

pub(crate) fn read_hm(seconds: i64) -> String {
    let (h, m) = (seconds / 3600, seconds % 3600 / 60);
    if h != 0 && m != 0 {
        format!("{h}h {m:02}min")
    } else if h != 0 {
        format!("{h}h")
    } else {
        format!("{m}min")
    }
}
