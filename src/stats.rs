use std::collections::{BTreeSet, HashMap, HashSet};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, Uri};
use axum::response::Html;
use chrono::{Datelike, Duration, Months, NaiveDate};
use serde::Serialize;
use serde_json::{json, Value as Json};

use crate::app::AppState;
use crate::auth::{request_ctx, session_active};
use crate::books::{cover_mtime, first_row, integer, rows, text};
use crate::config;
use crate::db::{self, DbError};
use crate::reading::pages_read_equiv;
use crate::templates::{read_hm, render};

const DAY_NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const DATE_FMT: &str = "%-d %b %Y";

pub async fn stats(
    State(state): State<AppState>,
    uri: Uri,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Html<String>, DbError> {
    let context = build_stats(&params, &headers, &uri)?;
    Ok(Html(render(&state.env, "stats.html", context)))
}

fn build_stats(
    params: &HashMap<String, String>,
    headers: &HeaderMap,
    uri: &Uri,
) -> rusqlite::Result<Json> {
    let today = config::today();
    let con = db::open()?;
    let years: Vec<i64> = rows(
        con.prepare("SELECT DISTINCT substr(day, 1, 4) y FROM days ORDER BY 1 DESC")?,
        [],
    )?
    .iter()
    .filter_map(|row| text(row, "y"))
    .filter_map(|value| value.parse::<i64>().ok())
    .collect();
    let year = params
        .get("year")
        .filter(|value| !value.is_empty() && value.chars().all(|c| c.is_ascii_digit()))
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| years.contains(value));
    let prefix = year.map_or_else(|| "%".to_string(), |value| format!("{value}-%"));

    let totals = first_row(
        con.prepare(
            "SELECT COUNT(*) n, COALESCE(SUM(total_seconds),0) secs, AVG(rating) avg_rating FROM books",
        )?,
        [],
    )?
    .unwrap_or_else(|| json!({}));
    let koreader_books = if year.is_some() {
        rows(
            con.prepare(
                "SELECT b.total_pages, COALESCE(b.print_pages, b.isbn_pages) print_pages, \
                 SUM(bd.pages) pages_read FROM book_days bd JOIN books b ON b.id = bd.book_id \
                 WHERE bd.day LIKE ? GROUP BY b.id",
            )?,
            [&prefix],
        )?
    } else {
        rows(
            con.prepare(
                "SELECT total_pages, COALESCE(print_pages, isbn_pages) print_pages, pages_read \
                 FROM books WHERE md5 IS NOT NULL AND NOT koreader_ignored",
            )?,
            [],
        )?
    };
    let pages_total: i64 = koreader_books
        .iter()
        .map(|row| {
            pages_read_equiv(
                integer(row, "pages_read"),
                integer(row, "total_pages"),
                integer(row, "print_pages"),
            )
        })
        .sum();
    let koreader_pages: i64 = koreader_books
        .iter()
        .map(|row| integer(row, "pages_read").unwrap_or(0))
        .sum();
    let missing: Vec<Json> = rows(
        con.prepare(
            "SELECT id, title FROM books WHERE md5 IS NOT NULL AND NOT koreader_ignored \
             AND COALESCE(print_pages, isbn_pages) IS NULL",
        )?,
        [],
    )?
    .iter()
    .map(|row| json!({ "id": row.get("id"), "title": row.get("title") }))
    .collect();
    let days = rows(
        con.prepare("SELECT day, seconds, pages FROM days WHERE day LIKE ? ORDER BY day")?,
        [&prefix],
    )?;
    let top = if year.is_some() {
        rows(
            con.prepare(
                "SELECT b.id, b.title, b.author, b.rating, SUM(bd.seconds) total_seconds FROM book_days bd \
                 JOIN books b ON b.id = bd.book_id WHERE bd.day LIKE ? GROUP BY b.id \
                 ORDER BY total_seconds DESC LIMIT 5",
            )?,
            [&prefix],
        )?
    } else {
        rows(
            con.prepare(
                "SELECT id, title, author, rating, total_seconds FROM books WHERE total_seconds > 0 \
                 ORDER BY total_seconds DESC LIMIT 5",
            )?,
            [],
        )?
    };
    let top: Vec<Json> = top
        .iter()
        .map(|row| {
            let mut row = row.clone();
            row["cover_ts"] = json!(cover_mtime(integer(&row, "id").unwrap_or(0)));
            row
        })
        .collect();
    let hour_rows = if year.is_some() {
        rows(
            con.prepare(
                "SELECT CAST(strftime('%H', start_time, 'unixepoch', 'localtime') AS INTEGER) h, \
                 SUM(duration) s FROM sessions \
                 WHERE date(start_time, 'unixepoch', 'localtime') LIKE ? GROUP BY 1",
            )?,
            [&prefix],
        )?
    } else {
        rows(con.prepare("SELECT hour h, seconds s FROM hours")?, [])?
    };
    let mut hour_secs = [0i64; 24];
    for row in &hour_rows {
        if let (Some(hour), Some(seconds)) = (integer(row, "h"), integer(row, "s")) {
            if (0..24).contains(&hour) {
                hour_secs[hour as usize] = seconds;
            }
        }
    }

    let secs = if year.is_none() {
        integer(&totals, "secs").unwrap_or(0)
    } else {
        days.iter().map(|row| integer(row, "seconds").unwrap_or(0)).sum()
    };
    let max_secs = days
        .iter()
        .map(|row| integer(row, "seconds").unwrap_or(0))
        .max()
        .unwrap_or(0)
        .max(1);
    let best = argmax_first(&days, |row| integer(row, "pages").unwrap_or(0));
    let longest = argmax_first(&days, |row| integer(row, "seconds").unwrap_or(0));

    let mut month_secs: HashMap<String, i64> = HashMap::new();
    let mut month_pages: HashMap<String, i64> = HashMap::new();
    let mut wd_secs = [0i64; 7];
    let mut wd_count = [0i64; 7];
    for row in &days {
        let Some(day) = text(row, "day") else {
            continue;
        };
        let seconds = integer(row, "seconds").unwrap_or(0);
        if day.len() >= 7 {
            let month = day[..7].to_string();
            *month_secs.entry(month.clone()).or_insert(0) += seconds;
            *month_pages.entry(month).or_insert(0) += integer(row, "pages").unwrap_or(0);
        }
        if let Some(date) = parse_day(&day) {
            let weekday = date.weekday().num_days_from_monday() as usize;
            wd_secs[weekday] += seconds;
            wd_count[weekday] += 1;
        }
    }

    let months = match year {
        Some(year) => (1..=12)
            .map(|month| NaiveDate::from_ymd_opt(year as i32, month, 1).unwrap())
            .collect(),
        None => {
            let mut months = Vec::new();
            let mut cursor = today.with_day(1).unwrap();
            for _ in 0..12 {
                months.push(cursor);
                cursor = (cursor - Duration::days(1)).with_day(1).unwrap();
            }
            months.reverse();
            months
        }
    };
    let month_bars: Vec<(String, i64, String, String)> = months
        .iter()
        .map(|month| {
            let key = month.format("%Y-%m").to_string();
            let secs = month_secs.get(&key).copied().unwrap_or(0);
            let pages = month_pages.get(&key).copied().unwrap_or(0);
            let tip = if secs == 0 {
                format!("{} · no reading", month.format("%b %Y"))
            } else {
                format!(
                    "{} · {} · {pages} KOReader pages",
                    month.format("%b %Y"),
                    read_hm(secs)
                )
            };
            (
                month.format("%b").to_string(),
                secs,
                short_time(secs),
                tip,
            )
        })
        .collect();
    let wd_bars: Vec<(String, i64, String, String)> = DAY_NAMES
        .iter()
        .enumerate()
        .map(|(index, label)| {
            let count = wd_count[index];
            let avg = if count != 0 { wd_secs[index] / count } else { 0 };
            let plural = if count == 1 { "" } else { "s" };
            let tip = if count == 0 {
                format!("{label} · no reading yet")
            } else {
                format!("{label} · {} average across {count} day{plural}", read_hm(avg))
            };
            (label.to_string(), avg, short_time(avg), tip)
        })
        .collect();
    let hour_bars: Vec<(i64, String)> = hour_secs
        .iter()
        .enumerate()
        .map(|(hour, seconds)| {
            (
                hour as i64,
                format!("{:02}:00 – {:02}:00 · {}", hour, hour + 1, read_hm(*seconds)),
            )
        })
        .collect();
    let max_hour = hour_secs.iter().copied().max().unwrap_or(0).max(1);
    let points: Vec<(f64, f64)> = hour_secs
        .iter()
        .enumerate()
        .map(|(hour, seconds)| {
            (
                (hour as f64 + 0.5) * 100.0 / 24.0,
                100.0 - 100.0 * *seconds as f64 / max_hour as f64,
            )
        })
        .collect();
    let profile = points
        .iter()
        .map(|(x, y)| format!("{x:.2},{y:.2}"))
        .collect::<Vec<_>>()
        .join(" ");
    let profile_area = format!(
        "M{:.2},100 {} L{:.2},100 Z",
        points[0].0,
        points
            .iter()
            .map(|(x, y)| format!("L{x:.2},{y:.2}"))
            .collect::<Vec<_>>()
            .join(" "),
        points[points.len() - 1].0
    );

    let have: HashSet<String> = days
        .iter()
        .filter(|row| integer(row, "seconds").unwrap_or(0) > 0)
        .filter_map(|row| text(row, "day"))
        .collect();
    let anchor = match year {
        Some(year) => today.min(NaiveDate::from_ymd_opt(year as i32, 12, 31).unwrap()),
        None => today,
    };
    let mut cur_streak = 0;
    let mut cursor = anchor;
    let mut streak_days: Vec<String> = Vec::new();
    if !have.contains(&cursor.format("%Y-%m-%d").to_string()) {
        cursor -= Duration::days(1);
    }
    while have.contains(&cursor.format("%Y-%m-%d").to_string()) {
        streak_days.push(cursor.format("%Y-%m-%d").to_string());
        cur_streak += 1;
        cursor -= Duration::days(1);
    }
    let mut sorted: Vec<NaiveDate> = have.iter().filter_map(|day| parse_day(day)).collect();
    sorted.sort();
    let mut best_streak = 0;
    let mut run = 0;
    let mut previous: Option<NaiveDate> = None;
    for day in sorted {
        run = match previous {
            Some(previous) if day - previous == Duration::days(1) => run + 1,
            _ => 1,
        };
        best_streak = best_streak.max(run);
        previous = Some(day);
    }

    let max_month = month_bars.iter().map(|(_, secs, _, _)| *secs).max().unwrap_or(0).max(1);
    let max_wd = wd_bars.iter().map(|(_, secs, _, _)| *secs).max().unwrap_or(0).max(1);
    let day_map: HashMap<String, (i64, i64)> = days
        .iter()
        .filter_map(|row| {
            Some((
                text(row, "day")?,
                (
                    integer(row, "seconds").unwrap_or(0),
                    integer(row, "pages").unwrap_or(0),
                ),
            ))
        })
        .collect();
    let period_start = *months.first().expect("twelve months");
    let last_month = *months.last().expect("twelve months");
    let end = last_day_of_month(last_month);
    let mut cursor = period_start;
    cursor -= Duration::days((cursor.weekday().num_days_from_monday() as i64 + 1) % 7);
    let grid_start = cursor;
    let mut weeks: Vec<Vec<Json>> = Vec::new();
    let mut month_labels: Vec<(String, i64)> = Vec::new();
    let mut current_month: Option<u32> = None;
    let mut last_label = -9i64;
    while cursor <= end {
        let start = cursor;
        let mut week = Vec::with_capacity(7);
        for _ in 0..7 {
            week.push(match day_map.get(&cursor.format("%Y-%m-%d").to_string()) {
                Some((seconds, pages)) => heat_cell(cursor, *seconds, *pages, max_secs),
                None => Json::Null,
            });
            cursor += Duration::days(1);
        }
        let changed = current_month != Some(start.month()) && start >= period_start;
        if changed && weeks.len() as i64 - last_label >= if year.is_some() { 1 } else { 3 } {
            let first = start.with_day(1).unwrap();
            let name = if month_labels.is_empty() && year.is_none() {
                start.format("%b %Y").to_string()
            } else {
                start.format("%b").to_string()
            };
            month_labels.push((name, (first - grid_start).num_days()));
            last_label = weeks.len() as i64;
        }
        current_month = Some(start.month());
        weeks.push(week);
    }
    let span_days = (weeks.len() * 7) as f64;
    let month_labels: Vec<(String, f64)> = month_labels
        .into_iter()
        .map(|(name, days)| (name, days as f64 / span_days * 100.0))
        .collect();

    let mut heat_rows: Vec<(String, String, Vec<Json>)> = Vec::new();
    let mut month = period_start;
    while month <= last_month {
        let last = last_day_of_month(month);
        let mut cells = Vec::with_capacity(31);
        let mut day = month;
        while day <= last {
            cells.push(match day_map.get(&day.format("%Y-%m-%d").to_string()) {
                Some((seconds, pages)) => heat_cell(day, *seconds, *pages, max_secs),
                None => Json::Null,
            });
            day += Duration::days(1);
        }
        cells.resize(31, Json::Null);
        heat_rows.push((
            month.format("%b").to_string(),
            month.format("%Y-%m").to_string(),
            cells,
        ));
        month = last + Duration::days(1);
    }

    let sum_secs = |from: NaiveDate, to: NaiveDate| -> rusqlite::Result<i64> {
        Ok(first_row(
            con.prepare("SELECT COALESCE(SUM(seconds),0) s FROM days WHERE day >= ? AND day <= ?")?,
            [from.format("%Y-%m-%d").to_string(), to.format("%Y-%m-%d").to_string()],
        )?
        .and_then(|row| integer(&row, "s"))
        .unwrap_or(0))
    };
    let sum_pages = |from: NaiveDate, to: NaiveDate| -> rusqlite::Result<i64> {
        let window_rows = rows(
            con.prepare(
                "SELECT b.total_pages, COALESCE(b.print_pages, b.isbn_pages) print_pages, \
                 SUM(bd.pages) pages_read FROM book_days bd JOIN books b ON b.id = bd.book_id \
                 WHERE bd.day >= ? AND bd.day <= ? GROUP BY b.id",
            )?,
            [from.format("%Y-%m-%d").to_string(), to.format("%Y-%m-%d").to_string()],
        )?;
        Ok(window_rows
            .iter()
            .map(|row| {
                pages_read_equiv(
                    integer(row, "pages_read"),
                    integer(row, "total_pages"),
                    integer(row, "print_pages"),
                )
            })
            .sum())
    };
    let (cur_secs, cur_pages, prev_from, prev_to, vs) = match year {
        Some(y) => {
            let prev_end = if y as i32 == today.year() {
                NaiveDate::from_ymd_opt(y as i32 - 1, today.month(), today.day())
                    .unwrap_or_else(|| NaiveDate::from_ymd_opt(y as i32 - 1, today.month(), 1).unwrap())
            } else {
                NaiveDate::from_ymd_opt(y as i32 - 1, 12, 31).unwrap()
            };
            (
                secs,
                pages_total,
                NaiveDate::from_ymd_opt(y as i32 - 1, 1, 1).unwrap(),
                prev_end,
                format!("{}", y - 1),
            )
        }
        None => {
            let prev_end = *months.first().expect("twelve months") - Duration::days(1);
            let prev_start = prev_end
                .checked_sub_months(Months::new(12))
                .unwrap_or(prev_end);
            (
                sum_secs(period_start, today)?,
                sum_pages(period_start, today)?,
                prev_start,
                prev_end,
                "prior 12 months".to_string(),
            )
        }
    };
    let delta = |cur: i64, prev: i64| -> String {
        if prev > 0 {
            format!("{:+.0}% vs {vs}", (cur - prev) as f64 / prev as f64 * 100.0)
        } else {
            String::new()
        }
    };
    let prev_secs = sum_secs(prev_from, prev_to)?;
    let prev_pages = sum_pages(prev_from, prev_to)?;
    let delta_time = delta(cur_secs, prev_secs);
    let delta_pages = delta(cur_pages, prev_pages);
    let active_days = if year.is_some() {
        days.iter().filter(|row| integer(row, "seconds").unwrap_or(0) > 0).count() as i64
    } else {
        first_row(con.prepare("SELECT COUNT(*) n FROM days WHERE seconds > 0")?, [])?
            .and_then(|row| integer(&row, "n"))
            .unwrap_or(0)
    };
    let pace = (active_days > 0).then(|| secs / active_days);

    let label = |day: &str| parse_day(day).map(date_label).unwrap_or_default();
    Ok(json!({
        "totals": totals,
        "secs": secs,
        "pace": pace,
        "delta_time": delta_time,
        "delta_pages": delta_pages,
        "years": years,
        "year": year,
        "span": match year {
            Some(year) => format!("in {year}"),
            None => "in the last twelve months".to_string(),
        },
        "streak_label": if anchor == today { "current streak" } else { "streak at year end" },
        "pages_total": pages_total,
        "koreader_pages": koreader_pages,
        "missing": missing,
        "weeks": weeks,
        "month_labels": month_labels,
        "heat_rows": heat_rows,
        "top": top,
        "best": best.and_then(|row| Some((integer(row, "pages")?, label(&text(row, "day")?)))),
        "longest": longest.and_then(|row| Some((integer(row, "seconds")?, label(&text(row, "day")?)))),
        "month_bars": month_bars,
        "max_month": max_month,
        "max_hour": max_hour,
        "hour_bars": hour_bars,
        "profile": profile,
        "profile_area": profile_area,
        "wd_bars": wd_bars,
        "max_wd": max_wd,
        "cur_streak": cur_streak,
        "best_streak": best_streak,
        "streak_days": streak_days,
        "session": session_active(headers),
        "static_v": config::static_v(),
        "request": request_ctx(uri),
    }))
}

pub async fn calendar(
    State(state): State<AppState>,
    uri: Uri,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Html<String>, DbError> {
    let (template, context) = build_calendar(&params, &headers, &uri)?;
    Ok(Html(render(&state.env, template, context)))
}

#[derive(Serialize)]
struct CalendarCtx {
    month_name: String,
    month_key: String,
    prev_month: String,
    next_month: String,
    weeks: Vec<Week>,
    days_read: usize,
    month_seconds: i64,
    month_pages: i64,
    books_read: usize,
    selected_day: String,
    selected_books: Vec<Json>,
    selected_seconds: i64,
    selected_pages: i64,
    session: bool,
    static_v: i64,
    request: crate::auth::RequestCtx,
}

#[derive(Serialize)]
struct Week {
    cells: Vec<Cell>,
    events: Vec<Event>,
    extra: usize,
}

#[derive(Serialize)]
struct Cell {
    iso: String,
    day: u32,
    label: String,
    in_month: bool,
    seconds: i64,
    pages: i64,
    books: Vec<Json>,
}

#[derive(Serialize)]
struct Event {
    book_id: i64,
    title: String,
    start: i64,
    length: i64,
    continues_left: bool,
    continues_right: bool,
    lane: i64,
}

#[derive(Default)]
struct DayInfo {
    books: Vec<Json>,
    seconds: i64,
    pages: i64,
}

fn build_calendar(
    params: &HashMap<String, String>,
    headers: &HeaderMap,
    uri: &Uri,
) -> rusqlite::Result<(&'static str, CalendarCtx)> {
    let today = config::today();
    let month = params.get("month").map(String::as_str).unwrap_or("");
    let first = NaiveDate::parse_from_str(&format!("{month}-01"), "%Y-%m-%d")
        .map(|date| date.with_day(1).unwrap())
        .unwrap_or_else(|_| today.with_day(1).unwrap());
    let next_month = (first + Duration::days(32)).with_day(1).unwrap();
    let prev_month = (first - Duration::days(1)).with_day(1).unwrap();

    let con = db::open()?;
    let rows = rows(
        con.prepare(
            "SELECT bd.day, bd.book_id, b.title, b.author, bd.seconds, bd.pages \
             FROM book_days bd JOIN books b ON b.id=bd.book_id \
             WHERE bd.day >= ? AND bd.day < ? \
             ORDER BY bd.day, bd.seconds DESC, b.title COLLATE NOCASE",
        )?,
        [
            first.format("%Y-%m-%d").to_string(),
            next_month.format("%Y-%m-%d").to_string(),
        ],
    )?;

    let mut by_day: HashMap<String, DayInfo> = HashMap::new();
    let mut book_days: HashMap<i64, (String, BTreeSet<NaiveDate>)> = HashMap::new();
    for row in &rows {
        let (Some(day), Some(book_id), Some(title)) = (
            text(row, "day"),
            integer(row, "book_id"),
            text(row, "title"),
        ) else {
            continue;
        };
        let info = by_day.entry(day.clone()).or_default();
        info.books.push(row.clone());
        info.seconds += integer(row, "seconds").unwrap_or(0);
        info.pages += integer(row, "pages").unwrap_or(0);
        if let Some(date) = parse_day(&day) {
            book_days.entry(book_id).or_insert((title, BTreeSet::new())).1.insert(date);
        }
    }

    let mut runs: Vec<(i64, String, NaiveDate, NaiveDate)> = Vec::new();
    for (book_id, (title, dates)) in &book_days {
        let mut dates = dates.iter().copied();
        let Some(first_date) = dates.next() else {
            continue;
        };
        let (mut start, mut previous) = (first_date, first_date);
        for date in dates {
            if date - previous == Duration::days(1) {
                previous = date;
            } else {
                runs.push((*book_id, title.clone(), start, previous));
                (start, previous) = (date, date);
            }
        }
        runs.push((*book_id, title.clone(), start, previous));
    }

    let mut weeks: Vec<Week> = Vec::new();
    let last = last_day_of_month(first);
    let mut cursor = first - Duration::days(first.weekday().num_days_from_monday() as i64);
    while cursor <= last {
        let week_start = cursor;
        let week_end = cursor + Duration::days(6);
        let mut cells = Vec::with_capacity(7);
        for offset in 0..7 {
            let date = week_start + Duration::days(offset);
            let in_month = date.month() == first.month();
            let info = by_day.get(&date.format("%Y-%m-%d").to_string());
            cells.push(Cell {
                iso: date.format("%Y-%m-%d").to_string(),
                day: date.day(),
                label: date_label(date),
                in_month,
                seconds: info.map_or(0, |info| info.seconds),
                pages: info.map_or(0, |info| info.pages),
                books: info.map(|info| info.books.clone()).unwrap_or_default(),
            });
        }
        let mut events: Vec<Event> = Vec::new();
        for (book_id, title, start, end) in &runs {
            let segment_start = (*start).max(week_start);
            let segment_end = (*end).min(week_end);
            if segment_start > segment_end {
                continue;
            }
            events.push(Event {
                book_id: *book_id,
                title: title.clone(),
                start: (segment_start - week_start).num_days(),
                length: (segment_end - segment_start).num_days() + 1,
                continues_left: *start < week_start,
                continues_right: *end > week_end,
                lane: 0,
            });
        }
        events.sort_by(|a, b| {
            (a.start, -a.length)
                .cmp(&(b.start, -b.length))
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
        });
        let mut lane_ends: Vec<i64> = Vec::new();
        for event in &mut events {
            match lane_ends.iter().position(|end| *end < event.start) {
                Some(lane) => {
                    event.lane = lane as i64;
                    lane_ends[lane] = event.start + event.length - 1;
                }
                None => {
                    event.lane = lane_ends.len() as i64;
                    lane_ends.push(event.start + event.length - 1);
                }
            }
        }
        weeks.push(Week {
            cells,
            events,
            extra: lane_ends.len().saturating_sub(1),
        });
        cursor += Duration::days(7);
    }

    let selected_param = params.get("day").cloned().unwrap_or_default();
    let parsed = parse_day(&selected_param);
    let selected = match parsed {
        Some(date) if date.year() == first.year() && date.month() == first.month() => selected_param,
        _ => {
            if !by_day.is_empty() && today.year() == first.year() && today.month() == first.month() {
                today.format("%Y-%m-%d").to_string()
            } else {
                by_day.keys().max().cloned().unwrap_or_default()
            }
        }
    };
    let info = by_day.get(&selected);
    let template = if params.get("partial").is_some_and(|value| !value.is_empty()) {
        "_day_panel.html"
    } else {
        "calendar.html"
    };
    Ok((
        template,
        CalendarCtx {
            month_name: first.format("%B %Y").to_string(),
            month_key: first.format("%Y-%m").to_string(),
            prev_month: prev_month.format("%Y-%m").to_string(),
            next_month: next_month.format("%Y-%m").to_string(),
            weeks,
            days_read: by_day.len(),
            month_seconds: by_day.values().map(|info| info.seconds).sum(),
            month_pages: by_day.values().map(|info| info.pages).sum(),
            books_read: rows.iter().filter_map(|row| integer(row, "book_id")).collect::<HashSet<_>>().len(),
            selected_day: selected,
            selected_books: info.map(|info| info.books.clone()).unwrap_or_default(),
            selected_seconds: info.map_or(0, |info| info.seconds),
            selected_pages: info.map_or(0, |info| info.pages),
            session: session_active(headers),
            static_v: config::static_v(),
            request: request_ctx(uri),
        },
    ))
}

fn parse_day(day: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()
}

fn date_label(date: NaiveDate) -> String {
    format!("{} {}", date.day(), date.format("%b %Y"))
}

fn short_time(seconds: i64) -> String {
    if seconds < 3600 {
        format!("{}m", seconds / 60)
    } else {
        format!("{}h", seconds / 3600)
    }
}

fn day_tip(day: NaiveDate, seconds: i64, pages: i64) -> String {
    format!(
        "{} · {} min, {pages} KOReader pages",
        day.format(DATE_FMT),
        (seconds as f64 / 60.0).round() as i64
    )
}

fn heat_cell(day: NaiveDate, seconds: i64, pages: i64, max_secs: i64) -> Json {
    json!([
        day_tip(day, seconds, pages),
        round2(((seconds as f64 / max_secs as f64 * 4.0).ceil() / 4.0).max(0.25)),
        day.format("%Y-%m-%d").to_string(),
        day.format("%Y-%m").to_string(),
    ])
}

fn last_day_of_month(day: NaiveDate) -> NaiveDate {
    let next = if day.month() == 12 {
        NaiveDate::from_ymd_opt(day.year() + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(day.year(), day.month() + 1, 1)
    };
    next.expect("valid month") - Duration::days(1)
}

fn argmax_first<'a>(items: &'a [Json], key: impl Fn(&Json) -> i64) -> Option<&'a Json> {
    let mut best: Option<&Json> = None;
    for item in items {
        if best.is_none_or(|current| key(item) > key(current)) {
            best = Some(item);
        }
    }
    best
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round_ties_even() / 100.0
}
