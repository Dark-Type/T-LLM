use std::{collections::HashSet, io::BufReader};

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeDelta, TimeZone};
use chrono_tz::Tz;
use ical::{IcalParser, parser::ical::component::IcalEvent, property::Property};
use reqwest::{Client, Url};
use rrule::{RRule, RRuleSet, Tz as RuleZone, Unvalidated};
use serde::Serialize;
use serde_json::json;

use crate::transport;

use super::{CalendarWindow, ToolResult, clipped, http_problem, invalid_response, request};

const MAX_FEED_BYTES: usize = 1024 * 1024;
const MAX_OCCURRENCE_STEPS: usize = 30_000;

pub(super) struct Feed {
    client: Client,
    url: Url,
    zone: Tz,
}

impl Feed {
    pub(super) fn new(client: Client, url: Url, zone: Tz) -> Self {
        Self { client, url, zone }
    }

    pub(super) async fn events(&self, window: CalendarWindow) -> ToolResult {
        let response = request(
            self.client
                .get(self.url.clone())
                .header("Accept", "text/calendar"),
        )
        .await?;
        if !response.status().is_success() {
            return Err(http_problem(response.status()));
        }
        let body = transport::body_bytes(response, MAX_FEED_BYTES)
            .await
            .map_err(|_| invalid_response())?;
        let zone = self.zone;
        tokio::task::spawn_blocking(move || compile(&body, zone, window))
            .await
            .map_err(|_| invalid_response())?
            .map_err(|_| invalid_response())
    }
}

#[derive(Serialize)]
struct Occurrence {
    uid: Option<String>,
    summary: Option<String>,
    location: Option<String>,
    start: String,
    end: String,
    all_day: bool,
}

#[derive(Clone, Copy)]
struct EventTime {
    time: DateTime<Tz>,
    all_day: bool,
}

fn compile(body: &[u8], default_zone: Tz, window: CalendarWindow) -> Result<serde_json::Value, ()> {
    let mut calendar_seen = false;
    let mut events = Vec::new();
    for calendar in IcalParser::new(BufReader::new(body)) {
        let calendar = calendar.map_err(|_| ())?;
        calendar_seen = true;
        let zone = value(&calendar.properties, "X-WR-TIMEZONE")
            .and_then(|name| name.parse::<Tz>().ok())
            .unwrap_or(default_zone);
        events.extend(calendar.events.into_iter().map(|event| (zone, event)));
    }
    if !calendar_seen {
        return Err(());
    }
    let overrides: HashSet<_> = events
        .iter()
        .filter_map(|(zone, event)| {
            let props = &event.properties;
            let uid = value(props, "UID")?;
            let recurrence = property(props, "RECURRENCE-ID")?;
            let start = parse_time(recurrence, recurrence.value.as_deref()?, *zone).ok()?;
            Some((uid, start.time.timestamp()))
        })
        .collect();

    let mut results = Vec::with_capacity(window.limit + 1);
    let mut truncated = false;
    let mut skipped = 0;
    let mut steps = MAX_OCCURRENCE_STEPS;
    for (zone, event) in &events {
        if let Err(()) = append(
            event,
            *zone,
            &overrides,
            window,
            &mut steps,
            &mut truncated,
            &mut results,
        ) {
            skipped += 1;
        }
        if steps == 0 {
            truncated = true;
            break;
        }
    }
    if results.len() > window.limit {
        truncated = true;
        results.truncate(window.limit);
    }
    let events: Vec<_> = results.into_iter().map(|(_, event)| event).collect();
    Ok(json!({"events":events,"truncated":truncated,"skipped_events":skipped}))
}

fn append(
    event: &IcalEvent,
    zone: Tz,
    overrides: &HashSet<(&str, i64)>,
    window: CalendarWindow,
    steps: &mut usize,
    truncated: &mut bool,
    results: &mut Vec<(DateTime<Tz>, Occurrence)>,
) -> Result<(), ()> {
    let props = &event.properties;
    if value(props, "STATUS").is_some_and(|status| status.eq_ignore_ascii_case("CANCELLED")) {
        return Ok(());
    }
    let uid = value(props, "UID");
    let start_prop = property(props, "DTSTART").ok_or(())?;
    let start = parse_time(start_prop, start_prop.value.as_deref().ok_or(())?, zone)?;
    let duration = event_duration(props, start)?;
    let is_override = property(props, "RECURRENCE-ID").is_some();
    let mut add = |time: DateTime<Tz>| {
        if !is_override && uid.is_some_and(|uid| overrides.contains(&(uid, time.timestamp()))) {
            return;
        }
        let Some(end) = duration.end(time) else {
            return;
        };
        if time >= window.end || end < window.start || (end == window.start && time < end) {
            return;
        }
        let position = results.partition_point(|(other, _)| *other <= time);
        if position > window.limit {
            *truncated = true;
            return;
        }
        results.insert(
            position,
            (
                time,
                Occurrence {
                    uid: uid.map(|uid| clipped(uid, 160).to_owned()),
                    summary: value(props, "SUMMARY").map(|text| plain(text, 250)),
                    location: value(props, "LOCATION").map(|text| plain(text, 250)),
                    start: render(time, start.all_day),
                    end: render(end, start.all_day),
                    all_day: start.all_day,
                },
            ),
        );
        if results.len() > window.limit + 1 {
            results.pop();
            *truncated = true;
        }
    };

    if !is_override
        && props
            .iter()
            .any(|item| matches!(item.name.as_str(), "RRULE" | "RDATE" | "EXDATE"))
    {
        let rule_start = start
            .time
            .with_timezone(&RuleZone::Tz(start.time.timezone()));
        let mut set = RRuleSet::new(rule_start).rdate(rule_start);
        for item in props {
            match item.name.as_str() {
                "RRULE" => {
                    let rule = item
                        .value
                        .as_deref()
                        .ok_or(())?
                        .parse::<RRule<Unvalidated>>()
                        .map_err(|_| ())?;
                    set = set.rrule(rule.validate(rule_start).map_err(|_| ())?);
                }
                "RDATE" | "EXDATE" => {
                    for entry in item.value.as_deref().ok_or(())?.split(',') {
                        let date = parse_time(item, entry, start.time.timezone())?.time;
                        let date = date.with_timezone(&RuleZone::Tz(date.timezone()));
                        set = if item.name == "RDATE" {
                            set.rdate(date)
                        } else {
                            set.exdate(date)
                        };
                    }
                }
                _ => {}
            }
        }
        // Always cap the work, including historical occurrences before the caller's window.
        let mut last = None;
        for occurrence in set.limit().into_iter().take(*steps) {
            *steps -= 1;
            let occurrence = occurrence.with_timezone(&start.time.timezone());
            if occurrence >= window.end {
                break;
            }
            if last != Some(occurrence) {
                add(occurrence);
                last = Some(occurrence);
            }
        }
    } else {
        add(start.time);
    }
    Ok(())
}

enum EventDuration {
    Timed(TimeDelta),
    CalendarDays(u64),
}

impl EventDuration {
    fn end(&self, start: DateTime<Tz>) -> Option<DateTime<Tz>> {
        match self {
            Self::Timed(delta) => start.checked_add_signed(*delta),
            Self::CalendarDays(days) => start.checked_add_days(chrono::Days::new(*days)),
        }
    }
}

fn event_duration(props: &[Property], start: EventTime) -> Result<EventDuration, ()> {
    if let Some(end) = property(props, "DTEND") {
        let end = parse_time(end, end.value.as_deref().ok_or(())?, start.time.timezone())?;
        if end.all_day != start.all_day || end.time < start.time {
            return Err(());
        }
        return Ok(if start.all_day {
            let days = end
                .time
                .date_naive()
                .signed_duration_since(start.time.date_naive())
                .num_days();
            EventDuration::CalendarDays(u64::try_from(days).map_err(|_| ())?)
        } else {
            EventDuration::Timed(end.time - start.time)
        });
    }
    if let Some(value) = value(props, "DURATION") {
        let seconds = duration_seconds(value)?;
        return if start.all_day {
            if seconds % 86_400 != 0 {
                return Err(());
            }
            Ok(EventDuration::CalendarDays((seconds / 86_400) as u64))
        } else {
            Ok(EventDuration::Timed(
                TimeDelta::try_seconds(seconds).ok_or(())?,
            ))
        };
    }
    Ok(if start.all_day {
        EventDuration::CalendarDays(1)
    } else {
        EventDuration::Timed(TimeDelta::zero())
    })
}

fn duration_seconds(input: &str) -> Result<i64, ()> {
    let mut rest = input.trim_start_matches('+').strip_prefix('P').ok_or(())?;
    let mut prior = 0;
    let mut total: i64 = 0;
    let mut in_time = false;
    while !rest.is_empty() {
        if let Some(next) = rest
            .strip_prefix('T')
            .filter(|next| !next.is_empty() && !in_time)
        {
            rest = next;
            in_time = true;
        }
        let unit_index = rest.find(|ch: char| !ch.is_ascii_digit()).ok_or(())?;
        let amount = rest[..unit_index].parse::<i64>().map_err(|_| ())?;
        let (order, multiplier) = match (in_time, rest.as_bytes()[unit_index]) {
            (false, b'W') if prior == 0 && unit_index + 1 == rest.len() => (1, 604_800),
            (false, b'D') => (2, 86_400),
            (true, b'H') => (3, 3_600),
            (true, b'M') => (4, 60),
            (true, b'S') => (5, 1),
            _ => return Err(()),
        };
        if order <= prior {
            return Err(());
        }
        prior = order;
        total = total
            .checked_add(amount.checked_mul(multiplier).ok_or(())?)
            .ok_or(())?;
        rest = &rest[unit_index + 1..];
    }
    if prior == 0 { Err(()) } else { Ok(total) }
}

fn parse_time(prop: &Property, input: &str, zone: Tz) -> Result<EventTime, ()> {
    let local_zone = prop
        .params
        .as_ref()
        .and_then(|params| {
            params
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("TZID"))
                .and_then(|(_, values)| values.first())
        })
        .map(|name| name.parse::<Tz>().map_err(|_| ()))
        .transpose()?
        .unwrap_or(zone);
    let (naive, zone, all_day) = if input.len() == 8 {
        let date = NaiveDate::parse_from_str(input, "%Y%m%d").map_err(|_| ())?;
        (date.and_hms_opt(0, 0, 0).ok_or(())?, local_zone, true)
    } else {
        let (value, zone) = input
            .strip_suffix('Z')
            .map_or((input, local_zone), |value| (value, chrono_tz::UTC));
        (
            NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S").map_err(|_| ())?,
            zone,
            false,
        )
    };
    let time = zone.from_local_datetime(&naive).earliest().ok_or(())?;
    Ok(EventTime { time, all_day })
}

fn property<'a>(props: &'a [Property], name: &str) -> Option<&'a Property> {
    props.iter().find(|item| item.name == name)
}

fn value<'a>(props: &'a [Property], name: &str) -> Option<&'a str> {
    property(props, name)?.value.as_deref()
}

fn render(time: DateTime<Tz>, all_day: bool) -> String {
    if all_day {
        time.date_naive().to_string()
    } else {
        time.to_rfc3339()
    }
}

fn plain(text: &str, limit: usize) -> String {
    let mut text = text.chars();
    let mut output = String::new();
    while let Some(character) = text.next() {
        if character == '\\' {
            match text.next() {
                Some('n' | 'N') => output.push('\n'),
                Some(value @ (';' | ',' | '\\')) => output.push(value),
                Some(value) => {
                    output.push('\\');
                    output.push(value);
                }
                None => output.push('\\'),
            }
        } else {
            output.push(character);
        }
        if output.len() >= limit {
            break;
        }
    }
    clipped(&output, limit).to_owned()
}
