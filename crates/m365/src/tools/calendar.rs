//! The `m365_calendar*` tools (CONTRACT.md §3), the reference family: the signed-in user's
//! Outlook calendar through the Outlook REST API (`/api/v2.0`, the API Outlook on the web itself
//! uses, so the token OWA holds is always scoped for it) on the browser sign-in, or Microsoft
//! Graph (`/me/calendarView`, `/me/events`, `/me/calendars`) on the direct sign-in
//! ([`Family::Calendar`], design 255 §6.2). Graph answers are reshaped by [`outlook_shape`], so
//! both routes produce the same output. Paging caps match opencalendarcompanion: 2,000 events,
//! 1,000 calendars.

use std::sync::Arc;

use chrono::{Duration, Utc};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tools::{Risk, Tool, ToolCx, ToolOutput};

use super::{ToolSpec, enc, local_time, local_zone_name, parse_time_arg, query_time};
use crate::backend::{Family, Route};
use crate::client::{GraphClient, GraphError};
use crate::token::Resource;

/// Most events one call reads.
pub const MAX_EVENTS: usize = 2000;
/// Most calendars one call reads.
pub const MAX_CALENDARS: usize = 1000;
/// Attendees listed per event (the count is always complete).
pub const MAX_ATTENDEES: usize = 10;
/// Characters of `BodyPreview` kept in list results.
pub const PREVIEW_CHARS: usize = 200;
/// Days back / ahead `m365_calendar_search` covers when no range is given.
pub const SEARCH_DAYS_BACK: i64 = 180;
/// See [`SEARCH_DAYS_BACK`].
pub const SEARCH_DAYS_AHEAD: i64 = 365;

const SELECT: &str = "Subject,Start,End,Location,Organizer,Attendees,IsOnlineMeeting,OnlineMeeting,\
OnlineMeetingUrl,ShowAs,IsCancelled,WebLink,BodyPreview,IsAllDay,ResponseStatus,Type,SeriesMasterId,\
Sensitivity,Categories,IsOrganizer";
/// [`SELECT`] on the Graph route.
const GRAPH_SELECT: &str = "subject,start,end,location,organizer,attendees,isOnlineMeeting,\
onlineMeeting,onlineMeetingUrl,showAs,isCancelled,webLink,bodyPreview,isAllDay,responseStatus,\
type,seriesMasterId,sensitivity,categories,isOrganizer";

/// Keys whose string values are enums: Graph spells them `camelCase` (`tentativelyAccepted`),
/// Outlook REST `PascalCase` (`TentativelyAccepted`).
const ENUM_KEYS: &[&str] = &[
    "ShowAs",
    "Type",
    "Sensitivity",
    "Response",
    "Importance",
    "Color",
    "DaysOfWeek",
    "FirstDayOfWeek",
    "Index",
];

/// A Graph mail or calendar resource in the Outlook REST v2.0 shape the shaping code reads:
/// `PascalCase` keys (`toRecipients` → `ToRecipients`, `id` → `Id`) and `PascalCase` enum values
/// ([`ENUM_KEYS`]); `@odata.*` keys stay as they are. Values that are not enums (subjects,
/// addresses, MIME types) are untouched.
#[must_use]
pub(crate) fn outlook_shape(v: Value) -> Value {
    fn upper_first(s: &str) -> String {
        let mut c = s.chars();
        c.next()
            .map(|f| f.to_uppercase().chain(c).collect())
            .unwrap_or_default()
    }
    fn walk(v: Value, enum_value: bool) -> Value {
        match v {
            Value::Object(m) => Value::Object(
                m.into_iter()
                    .map(|(k, v)| {
                        if k.starts_with('@') {
                            return (k, v);
                        }
                        let k = upper_first(&k);
                        let e = ENUM_KEYS.contains(&k.as_str());
                        (k, walk(v, e))
                    })
                    .collect(),
            ),
            Value::Array(a) => Value::Array(a.into_iter().map(|v| walk(v, enum_value)).collect()),
            Value::String(s) if enum_value => Value::String(upper_first(&s)),
            v => v,
        }
    }
    walk(v, false)
}

/// The resource this client reads the calendar from, and whether it is Graph.
fn calendar_api(c: &GraphClient) -> (Resource, bool) {
    match c.route(Family::Calendar) {
        Route::Graph => (Resource::Graph, true),
        Route::OutlookRest => (Resource::Outlook, false),
    }
}

/// Graph items reshaped by [`outlook_shape`]; Outlook items as they are.
fn shaped(graph: bool, items: Vec<Value>) -> Vec<Value> {
    if graph {
        items.into_iter().map(outlook_shape).collect()
    } else {
        items
    }
}

/// This family's tools.
#[must_use]
pub fn tools() -> Vec<ToolSpec> {
    vec![
        Arc::new(CalendarViewTool),
        Arc::new(CalendarEventTool),
        Arc::new(CalendarsTool),
        Arc::new(CalendarSearchTool),
    ]
}

/// Arguments of `m365_calendar_view`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct CalendarViewArgs {
    /// Range start: a date (`2026-05-04`, local midnight), a local date-time (`2026-05-04T09:00`)
    /// or RFC 3339 with offset.
    pub start: String,
    /// Range end (exclusive), same forms as `start`.
    pub end: String,
    /// A calendar id from `m365_calendars`; omit for the default calendar.
    #[serde(default)]
    pub calendar_id: Option<String>,
}

/// Arguments of `m365_calendar_event`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct CalendarEventArgs {
    /// The event `id` from `m365_calendar_view` or `m365_calendar_search`.
    pub id: String,
}

/// Arguments of `m365_calendars`: none.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct CalendarsArgs {}

/// Arguments of `m365_calendar_search`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct CalendarSearchArgs {
    /// Words that must all appear (case-insensitive) in the subject, location, organizer,
    /// attendees, categories or preview.
    pub query: String,
    /// Range start (default 180 days ago); same forms as `m365_calendar_view`.
    #[serde(default)]
    pub start: Option<String>,
    /// Range end (default 365 days ahead).
    #[serde(default)]
    pub end: Option<String>,
    /// A calendar id from `m365_calendars`; omit for the default calendar.
    #[serde(default)]
    pub calendar_id: Option<String>,
}

/// `m365_calendar_view`.
pub struct CalendarViewTool;
/// `m365_calendar_event`.
pub struct CalendarEventTool;
/// `m365_calendars`.
pub struct CalendarsTool;
/// `m365_calendar_search`.
pub struct CalendarSearchTool;

#[async_trait::async_trait]
impl Tool for CalendarViewTool {
    const NAME: &'static str = "m365_calendar_view";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = CalendarViewArgs;

    fn description(&self) -> String {
        "List the user's Microsoft 365 (Outlook) calendar events between `start` and `end`, \
         recurring occurrences expanded, earliest first: id, subject, start/end in the user's local \
         time zone with offset (all-day events as dates), location, organizer, attendee count and \
         the first 10 attendees with their responses, online-meeting join URL, show-as, cancelled, \
         web link and a short preview. Up to 2,000 events; `truncated: true` means narrow the range. \
         `calendar_id` (from m365_calendars) reads another calendar. Use m365_calendar_event for \
         one event's full body."
            .into()
    }

    async fn call(&self, args: CalendarViewArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(super::run(
            &cx,
            Self::NAME,
            |c| async move { calendar_view(&c, args).await },
        )
        .await)
    }
}

#[async_trait::async_trait]
impl Tool for CalendarEventTool {
    const NAME: &'static str = "m365_calendar_event";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = CalendarEventArgs;

    fn description(&self) -> String {
        "Read one Microsoft 365 calendar event by `id` (from m365_calendar_view or \
         m365_calendar_search): everything the list shows plus the full body as plain text, every \
         attendee, categories, recurrence and sensitivity."
            .into()
    }

    async fn call(&self, args: CalendarEventArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(super::run(&cx, Self::NAME, |c| async move {
            calendar_event(&c, args).await
        })
        .await)
    }
}

#[async_trait::async_trait]
impl Tool for CalendarsTool {
    const NAME: &'static str = "m365_calendars";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = CalendarsArgs;

    fn description(&self) -> String {
        "List the user's Microsoft 365 calendars (own, shared and subscribed): id, name, color, \
         whether it is the default, owner and whether the user can edit it. Pass an id as \
         `calendar_id` to m365_calendar_view / m365_calendar_search."
            .into()
    }

    async fn call(&self, _: CalendarsArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(super::run(&cx, Self::NAME, |c| async move { calendars(&c).await }).await)
    }
}

#[async_trait::async_trait]
impl Tool for CalendarSearchTool {
    const NAME: &'static str = "m365_calendar_search";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = CalendarSearchArgs;

    fn description(&self) -> String {
        "Find Microsoft 365 calendar events whose subject, location, organizer, attendees, \
         categories or preview contain every word of `query` (case-insensitive), between `start` \
         and `end` (default: 180 days ago to 365 days ahead), recurring occurrences expanded. \
         Same fields as m365_calendar_view. When `truncated` is true the range held more than \
         2,000 events: narrow `start`/`end`."
            .into()
    }

    async fn call(&self, args: CalendarSearchArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(super::run(&cx, Self::NAME, |c| async move {
            calendar_search(&c, args).await
        })
        .await)
    }
}

fn bad_arg(msg: String) -> GraphError {
    GraphError::Other(msg)
}

/// The calendarview path for `[start, end)` on `calendar_id` (or the default calendar).
fn view_path(
    graph: bool,
    calendar_id: Option<&str>,
    start: chrono::DateTime<Utc>,
    end: chrono::DateTime<Utc>,
) -> String {
    let view = if graph {
        "calendarView"
    } else {
        "calendarview"
    };
    let root = match calendar_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => format!("/me/calendars/{}/{view}", enc(id)),
        None => format!("/me/{view}"),
    };
    let (order, select) = if graph {
        ("start/dateTime", GRAPH_SELECT)
    } else {
        ("Start/DateTime", SELECT)
    };
    format!(
        "{root}?startDateTime={}&endDateTime={}&$top=250&$orderby={order}&$select={select}",
        query_time(start),
        query_time(end)
    )
}

fn range(
    start: &str,
    end: &str,
) -> Result<(chrono::DateTime<Utc>, chrono::DateTime<Utc>), GraphError> {
    let s = parse_time_arg(start).map_err(bad_arg)?;
    let e = parse_time_arg(end).map_err(bad_arg)?;
    if e <= s {
        return Err(bad_arg(format!(
            "`end` ({end}) must be after `start` ({start})"
        )));
    }
    Ok((s, e))
}

fn envelope(
    start: chrono::DateTime<Utc>,
    end: chrono::DateTime<Utc>,
    events: Vec<Value>,
    truncated: bool,
    hint: &str,
) -> Value {
    let local = |t: chrono::DateTime<Utc>| {
        t.with_timezone(&chrono::Local)
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
    };
    let mut out = json!({
        "range": { "start": local(start), "end": local(end) },
        "count": events.len(),
        "truncated": truncated,
        "events": events,
    });
    if let Some(z) = local_zone_name() {
        out["time_zone"] = Value::String(z);
    }
    if truncated {
        out["hint"] = Value::String(hint.to_owned());
    }
    out
}

/// `m365_calendar_view`.
pub async fn calendar_view(c: &GraphClient, args: CalendarViewArgs) -> Result<Value, GraphError> {
    let (start, end) = range(&args.start, &args.end)?;
    let (res, graph) = calendar_api(c);
    let page = c
        .paged(
            res,
            &view_path(graph, args.calendar_id.as_deref(), start, end),
            MAX_EVENTS,
        )
        .await?;
    let events = shaped(graph, page.items)
        .iter()
        .map(|e| event_summary(e, true))
        .collect();
    Ok(envelope(
        start,
        end,
        events,
        page.truncated,
        "more than 2,000 events in this range: call again with a narrower start/end",
    ))
}

/// `m365_calendar_search`.
pub async fn calendar_search(
    c: &GraphClient,
    args: CalendarSearchArgs,
) -> Result<Value, GraphError> {
    let words: Vec<String> = args
        .query
        .split_whitespace()
        .map(str::to_lowercase)
        .collect();
    if words.is_empty() {
        return Err(bad_arg("`query` is empty".into()));
    }
    let now = Utc::now();
    let start = match args.start.as_deref() {
        Some(s) => parse_time_arg(s).map_err(bad_arg)?,
        None => now - Duration::days(SEARCH_DAYS_BACK),
    };
    let end = match args.end.as_deref() {
        Some(s) => parse_time_arg(s).map_err(bad_arg)?,
        None => now + Duration::days(SEARCH_DAYS_AHEAD),
    };
    if end <= start {
        return Err(bad_arg("`end` must be after `start`".into()));
    }
    let (res, graph) = calendar_api(c);
    let page = c
        .paged(
            res,
            &view_path(graph, args.calendar_id.as_deref(), start, end),
            MAX_EVENTS,
        )
        .await?;
    let events: Vec<Value> = shaped(graph, page.items)
        .iter()
        .filter(|e| {
            let hay = haystack(e);
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .map(|e| event_summary(e, true))
        .collect();
    let mut out = envelope(
        start,
        end,
        events,
        page.truncated,
        "the range held more than 2,000 events, so later matches may be missing: narrow start/end",
    );
    out["query"] = Value::String(args.query);
    Ok(out)
}

/// `m365_calendar_event`.
pub async fn calendar_event(c: &GraphClient, args: CalendarEventArgs) -> Result<Value, GraphError> {
    let id = args.id.trim();
    if id.is_empty() {
        return Err(bad_arg("`id` is empty".into()));
    }
    let (res, graph) = calendar_api(c);
    let path = if graph {
        format!(
            "/me/events/{}?$select={GRAPH_SELECT},body,recurrence,iCalUId",
            enc(id)
        )
    } else {
        format!(
            "/me/events/{}?$select={SELECT},Body,Recurrence,ICalUId",
            enc(id)
        )
    };
    let e = c
        .get_json_with(
            res,
            &path,
            &[("Prefer", "outlook.body-content-type=\"text\"")],
        )
        .await?;
    let e = if graph { outlook_shape(e) } else { e };
    let mut out = event_summary(&e, false);
    let attendees = e.get("Attendees").and_then(Value::as_array);
    if let Some(list) = attendees {
        out["attendees"] = json!({
            "count": list.len(),
            "list": list.iter().map(attendee).collect::<Vec<_>>(),
        });
    }
    if let Some(body) = e.pointer("/Body/Content").and_then(Value::as_str) {
        let body = body.trim();
        if !body.is_empty() {
            out["body"] = Value::String(body.to_owned());
        }
        out.as_object_mut().map(|o| o.remove("preview"));
    }
    if let Some(r) = e.get("Recurrence").filter(|r| !r.is_null()) {
        out["recurrence"] = r.clone();
    }
    if let Some(s) = str_at(&e, &["Sensitivity"]).filter(|s| *s != "Normal") {
        out["sensitivity"] = Value::String(s.to_owned());
    }
    Ok(out)
}

/// `m365_calendars`.
pub async fn calendars(c: &GraphClient) -> Result<Value, GraphError> {
    let (res, graph) = calendar_api(c);
    let page = c
        .paged(res, "/me/calendars?$top=100", MAX_CALENDARS)
        .await?;
    let list: Vec<Value> = shaped(graph, page.items)
        .iter()
        .filter_map(|cal| {
            let id = str_at(cal, &["Id"]).filter(|s| !s.is_empty())?;
            let mut o = Map::new();
            o.insert("id".into(), id.into());
            o.insert(
                "name".into(),
                str_at(cal, &["Name"]).unwrap_or("Calendar").into(),
            );
            if cal.get("IsDefaultCalendar").and_then(Value::as_bool) == Some(true) {
                o.insert("default".into(), true.into());
            }
            if let Some(color) = str_at(cal, &["HexColor"])
                .filter(|s| !s.is_empty())
                .or_else(|| str_at(cal, &["Color"]).filter(|s| *s != "Auto"))
            {
                o.insert("color".into(), color.into());
            }
            if let Some(owner) = person(cal.get("Owner")) {
                o.insert("owner".into(), owner.into());
            }
            if let Some(edit) = cal.get("CanEdit").and_then(Value::as_bool) {
                o.insert("can_edit".into(), edit.into());
            }
            Some(Value::Object(o))
        })
        .collect();
    let mut out = json!({
        "count": list.len(),
        "truncated": page.truncated,
        "calendars": list,
    });
    if page.truncated {
        out["hint"] = "more than 1,000 calendars; only the first 1,000 are listed".into();
    }
    Ok(out)
}

fn str_at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut cur = v;
    for p in path {
        cur = cur.get(*p)?;
    }
    cur.as_str()
}

/// `Name <address>`, `Name`, or `address` from an Outlook `{EmailAddress: {Name, Address}}` or
/// `{Name, Address}` object.
fn person(v: Option<&Value>) -> Option<String> {
    let v = v?;
    let v = v.get("EmailAddress").unwrap_or(v);
    let name = v
        .get("Name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let addr = v
        .get("Address")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (name, addr) {
        (Some(n), Some(a)) if !n.eq_ignore_ascii_case(a) => Some(format!("{n} <{a}>")),
        (Some(n), _) => Some(n.to_owned()),
        (None, Some(a)) => Some(a.to_owned()),
        (None, None) => None,
    }
}

fn attendee(a: &Value) -> Value {
    let mut o = Map::new();
    if let Some(p) = person(Some(a)) {
        o.insert("who".into(), p.into());
    }
    if let Some(r) = str_at(a, &["Status", "Response"]).filter(|r| *r != "None") {
        o.insert("response".into(), r.into());
    }
    if let Some(t) = str_at(a, &["Type"]).filter(|t| *t != "Required") {
        o.insert("type".into(), t.into());
    }
    Value::Object(o)
}

/// https without credentials, or nothing: a join link comes from an invitation anyone can send.
fn safe_link(s: Option<&str>) -> Option<String> {
    let s = s?.trim();
    let u = url::Url::parse(s).ok()?;
    (u.scheme() == "https"
        && u.username().is_empty()
        && u.password().is_none()
        && u.host().is_some())
    .then(|| s.to_owned())
}

/// Outlook's `WebLink` (`/owa/?itemid=X&exvsurl=1&path=/calendar/item`, which 404s in today's
/// Outlook on the web) as `/calendar/item/<id>` on the same https host; anything else unchanged.
fn calendar_item_url(link: Option<&str>) -> Option<String> {
    let s = link?.trim();
    let Ok(u) = url::Url::parse(s) else {
        return Some(s.to_owned());
    };
    if u.scheme() != "https" || !u.username().is_empty() || u.password().is_some() {
        return Some(s.to_owned());
    }
    let item = u
        .query_pairs()
        .find(|(k, _)| k == "itemid")
        .map(|(_, v)| v.into_owned());
    match (item, u.host_str()) {
        (Some(id), Some(host)) if !id.is_empty() => {
            Some(format!("https://{host}/calendar/item/{}", enc(&id)))
        }
        _ => Some(s.to_owned()),
    }
}

/// The compact event the tools return. `list` trims the preview.
fn event_summary(e: &Value, list: bool) -> Value {
    let mut o = Map::new();
    if let Some(id) = str_at(e, &["Id"]) {
        o.insert("id".into(), id.into());
    }
    o.insert(
        "subject".into(),
        str_at(e, &["Subject"])
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("(no title)")
            .into(),
    );
    let all_day = e.get("IsAllDay").and_then(Value::as_bool) == Some(true);
    let when = |k: &str| -> Option<String> {
        let raw = str_at(e, &[k, "DateTime"])?;
        if all_day {
            raw.get(..10).map(str::to_owned)
        } else {
            local_time(raw)
        }
    };
    if let Some(s) = when("Start") {
        o.insert("start".into(), s.into());
    }
    if let Some(s) = when("End") {
        o.insert("end".into(), s.into());
    }
    if all_day {
        o.insert("all_day".into(), true.into());
    }
    if let Some(l) = str_at(e, &["Location", "DisplayName"]).filter(|s| !s.trim().is_empty()) {
        o.insert("location".into(), l.trim().into());
    }
    if let Some(org) = person(e.get("Organizer")) {
        o.insert("organizer".into(), org.into());
    }
    if e.get("IsOrganizer").and_then(Value::as_bool) == Some(true) {
        o.insert("is_organizer".into(), true.into());
    }
    if let Some(list) = e.get("Attendees").and_then(Value::as_array) {
        o.insert(
            "attendees".into(),
            json!({
                "count": list.len(),
                "first": list.iter().take(MAX_ATTENDEES).map(attendee).collect::<Vec<_>>(),
            }),
        );
    }
    if let Some(r) = str_at(e, &["ResponseStatus", "Response"]).filter(|r| *r != "None") {
        o.insert("my_response".into(), r.into());
    }
    let online = e.get("IsOnlineMeeting").and_then(Value::as_bool) == Some(true);
    let join = safe_link(str_at(e, &["OnlineMeeting", "JoinUrl"]))
        .or_else(|| safe_link(str_at(e, &["OnlineMeetingUrl"])));
    if online || join.is_some() {
        o.insert("online_meeting".into(), true.into());
    }
    if let Some(j) = join {
        o.insert("join_url".into(), j.into());
    }
    if let Some(s) = str_at(e, &["ShowAs"]) {
        o.insert("show_as".into(), s.into());
    }
    if e.get("IsCancelled").and_then(Value::as_bool) == Some(true) {
        o.insert("cancelled".into(), true.into());
    }
    if matches!(str_at(e, &["Type"]), Some("Occurrence" | "Exception"))
        || str_at(e, &["SeriesMasterId"]).is_some()
    {
        o.insert("recurring".into(), true.into());
    }
    if let Some(cats) = e
        .get("Categories")
        .and_then(Value::as_array)
        .filter(|c| !c.is_empty())
    {
        o.insert("categories".into(), Value::Array(cats.clone()));
    }
    if let Some(l) = calendar_item_url(str_at(e, &["WebLink"])) {
        o.insert("web_link".into(), l.into());
    }
    if let Some(p) = str_at(e, &["BodyPreview"])
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let p = if list && p.chars().count() > PREVIEW_CHARS {
            let cut: String = p.chars().take(PREVIEW_CHARS).collect();
            format!("{}…", cut.trim_end())
        } else {
            p.to_owned()
        };
        o.insert("preview".into(), p.into());
    }
    Value::Object(o)
}

/// Lower-cased text `m365_calendar_search` matches against.
fn haystack(e: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    for path in [
        &["Subject"][..],
        &["Location", "DisplayName"],
        &["BodyPreview"],
    ] {
        if let Some(s) = str_at(e, path) {
            parts.push(s.to_owned());
        }
    }
    if let Some(p) = person(e.get("Organizer")) {
        parts.push(p);
    }
    if let Some(list) = e.get("Attendees").and_then(Value::as_array) {
        parts.extend(list.iter().filter_map(|a| person(Some(a))));
    }
    if let Some(cats) = e.get("Categories").and_then(Value::as_array) {
        parts.extend(cats.iter().filter_map(Value::as_str).map(str::to_owned));
    }
    parts.join("\n").to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_is_compact_and_local() {
        let e = json!({
            "Id": "AAMk1",
            "Subject": "Design review",
            "Start": {"DateTime": "2026-05-04T09:00:00.0000000", "TimeZone": "UTC"},
            "End": {"DateTime": "2026-05-04T10:00:00.0000000", "TimeZone": "UTC"},
            "Location": {"DisplayName": "Room 4"},
            "Organizer": {"EmailAddress": {"Name": "Ada", "Address": "ada@contoso.com"}},
            "Attendees": (0..12).map(|i| json!({
                "Type": "Required",
                "Status": {"Response": if i == 0 { "Accepted" } else { "None" }},
                "EmailAddress": {"Name": format!("P{i}"), "Address": format!("p{i}@contoso.com")}
            })).collect::<Vec<_>>(),
            "IsOnlineMeeting": true,
            "OnlineMeeting": {"JoinUrl": "https://teams.microsoft.com/l/meetup-join/abc"},
            "ShowAs": "Busy",
            "IsCancelled": false,
            "WebLink": "https://outlook.office365.com/owa/?itemid=AAMk%2B1&exvsurl=1&path=/calendar/item",
            "BodyPreview": "x".repeat(500),
        });
        let s = event_summary(&e, true);
        assert_eq!(s["subject"], "Design review");
        let start = chrono::DateTime::parse_from_rfc3339(s["start"].as_str().unwrap()).unwrap();
        assert_eq!(
            start.with_timezone(&Utc).to_rfc3339(),
            "2026-05-04T09:00:00+00:00"
        );
        assert_eq!(s["organizer"], "Ada <ada@contoso.com>");
        assert_eq!(s["attendees"]["count"], 12);
        assert_eq!(s["attendees"]["first"].as_array().unwrap().len(), 10);
        assert_eq!(s["attendees"]["first"][0]["response"], "Accepted");
        assert_eq!(
            s["join_url"],
            "https://teams.microsoft.com/l/meetup-join/abc"
        );
        assert_eq!(
            s["web_link"],
            "https://outlook.office365.com/calendar/item/AAMk%2B1"
        );
        assert!(s.get("cancelled").is_none());
        assert!(s["preview"].as_str().unwrap().chars().count() <= PREVIEW_CHARS + 1);
    }

    #[test]
    fn all_day_events_are_dates_and_unsafe_links_are_dropped() {
        let e = json!({
            "Subject": "Holiday",
            "IsAllDay": true,
            "Start": {"DateTime": "2026-12-25T00:00:00.0000000"},
            "End": {"DateTime": "2026-12-26T00:00:00.0000000"},
            "OnlineMeetingUrl": "http://evil.test/join",
            "IsCancelled": true,
        });
        let s = event_summary(&e, true);
        assert_eq!(s["start"], "2026-12-25");
        assert_eq!(s["end"], "2026-12-26");
        assert_eq!(s["all_day"], true);
        assert_eq!(s["cancelled"], true);
        assert!(s.get("join_url").is_none());
        assert!(safe_link(Some("https://outlook.office.com@evil.test/x")).is_none());
    }

    #[test]
    fn graph_events_take_the_outlook_shape() {
        let g = json!({
            "@odata.etag": "W/\"x\"",
            "id": "AAMkG1",
            "subject": "sync",
            "showAs": "workingElsewhere",
            "type": "occurrence",
            "responseStatus": {"response": "tentativelyAccepted", "time": "0001-01-01T00:00:00Z"},
            "attendees": [{"type": "optional", "status": {"response": "none"},
                "emailAddress": {"name": "Bob", "address": "bob@contoso.com"}}],
            "recurrence": {"pattern": {"type": "weekly", "daysOfWeek": ["monday", "friday"],
                "firstDayOfWeek": "sunday", "index": "first"}},
            "categories": ["blue category"],
            "body": {"contentType": "html", "content": "<p>hi</p>"},
        });
        let o = outlook_shape(g);
        assert_eq!(o["@odata.etag"], "W/\"x\"");
        assert_eq!(o["Id"], "AAMkG1");
        assert_eq!(o["Subject"], "sync");
        assert_eq!(o["ShowAs"], "WorkingElsewhere");
        assert_eq!(o["Type"], "Occurrence");
        assert_eq!(o["ResponseStatus"]["Response"], "TentativelyAccepted");
        assert_eq!(o["Attendees"][0]["Type"], "Optional");
        assert_eq!(
            o["Attendees"][0]["EmailAddress"]["Address"],
            "bob@contoso.com"
        );
        assert_eq!(
            o["Recurrence"]["Pattern"]["DaysOfWeek"],
            json!(["Monday", "Friday"])
        );
        assert_eq!(o["Recurrence"]["Pattern"]["Type"], "Weekly");
        // Not enums: left alone.
        assert_eq!(o["Categories"], json!(["blue category"]));
        assert_eq!(o["Body"]["ContentType"], "html");
        let s = event_summary(&o, true);
        assert_eq!(s["my_response"], "TentativelyAccepted");
        assert_eq!(s["show_as"], "WorkingElsewhere");
        assert_eq!(s["recurring"], true);
        assert_eq!(s["attendees"]["first"][0]["type"], "Optional");
        assert!(s["attendees"]["first"][0].get("response").is_none());
    }
}
