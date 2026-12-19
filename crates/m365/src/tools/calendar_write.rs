//! The calendar write tools (design 255 §3.2): `m365_calendar_create_event` and
//! `m365_calendar_respond`, on Outlook REST v2.0 (browser sign-in) or Microsoft Graph (direct
//! sign-in) as `c.route(Family::Calendar)` picks. Both are `Destructive` with an approval card:
//! creating an event with attendees sends invitations, and a response goes to the organizer.

use std::sync::Arc;

use chrono::{DateTime, Duration, Local, NaiveDate, NaiveDateTime, Utc};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tools::{PreviewCx, Risk, Tool, ToolCx, ToolOutput};

use super::mail_write::explained;
use super::teams::Need;
use super::{
    ToolSpec, backend_label, card, enc, enum_for_route, for_route, get_ci, local_time_obj,
    local_zone_name, parse_recipient, parse_time_arg, preview_client, recipient_line,
    recipient_lines, route_resource, select_for_route, str_ci,
};
use crate::backend::{Family, Route};
use crate::client::{GraphClient, GraphError};

/// `m365_calendar_create_event`.
pub const CREATE_EVENT: &str = "m365_calendar_create_event";
/// `m365_calendar_respond`.
pub const RESPOND: &str = "m365_calendar_respond";

const NOT_FOUND: &str = "no such event (it was deleted or moved), or its id came from the other \
                         Microsoft 365 sign-in; find it again with m365_calendar_view or \
                         m365_calendar_search";
const EVENT_FIELDS: &[&str] = &[
    "subject",
    "organizer",
    "start",
    "end",
    "isAllDay",
    "isOrganizer",
    "responseRequested",
];
const NO_INVITATIONS: &str = "No invitations (only your calendar)";

/// This family's write tools.
#[must_use]
pub fn tools() -> Vec<ToolSpec> {
    vec![
        Arc::new(CalendarCreateEventTool),
        Arc::new(CalendarRespondTool),
    ]
}

/// An attendee's role.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttendeeType {
    /// Required (default).
    #[default]
    Required,
    /// Optional.
    Optional,
    /// A room or equipment mailbox.
    Resource,
}

impl AttendeeType {
    fn graph(self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::Optional => "optional",
            Self::Resource => "resource",
        }
    }
}

/// One attendee.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct Attendee {
    /// `a@b.com` or `Name <a@b.com>`.
    pub email: String,
    /// `required` (default), `optional` or `resource`.
    #[serde(default, rename = "type")]
    pub kind: Option<AttendeeType>,
}

/// How the event shows on the calendar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ShowAs {
    /// Free.
    Free,
    /// Tentative.
    Tentative,
    /// Busy (Outlook's default).
    Busy,
    /// Out of office.
    Oof,
    /// Working elsewhere.
    WorkingElsewhere,
}

impl ShowAs {
    fn graph(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::Tentative => "tentative",
            Self::Busy => "busy",
            Self::Oof => "oof",
            Self::WorkingElsewhere => "workingElsewhere",
        }
    }
}

/// Arguments of `m365_calendar_create_event`.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct CreateEventArgs {
    /// Title.
    pub subject: String,
    /// Start: RFC 3339 (`2026-05-04T09:00:00+02:00`), a local date-time (`2026-05-04T09:00`) or,
    /// with `all_day`, a date (`2026-05-04`).
    pub start: String,
    /// End, same forms. For an all-day event the day after the last day (the same date as
    /// `start` makes a one-day event).
    pub end: String,
    /// An all-day event (dates only).
    #[serde(default)]
    pub all_day: Option<bool>,
    /// Time zone the local `start`/`end` are in (`Europe/Berlin` or a Windows name such as
    /// `W. Europe Standard Time`). Default: the user's own zone.
    #[serde(default)]
    pub time_zone: Option<String>,
    /// Where: a room name or address.
    #[serde(default)]
    pub location: Option<String>,
    /// Description (plain text).
    #[serde(default)]
    pub body: Option<String>,
    /// People to invite; each gets an invitation by email. Empty: only the user's calendar.
    #[serde(default)]
    pub attendees: Vec<Attendee>,
    /// Make it a Teams meeting (adds a join link).
    #[serde(default)]
    pub teams_meeting: Option<bool>,
    /// Another calendar's id from m365_calendars. Default: the user's main calendar.
    #[serde(default)]
    pub calendar_id: Option<String>,
    /// `free`, `tentative`, `busy` (default), `oof` or `working_elsewhere`.
    #[serde(default)]
    pub show_as: Option<ShowAs>,
    /// Reminder this many minutes before the start.
    #[serde(default)]
    pub reminder_minutes: Option<u32>,
}

/// An answer to an invitation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Response {
    /// Accept.
    Accept,
    /// Tentatively accept.
    Tentative,
    /// Decline.
    Decline,
}

impl Response {
    fn as_str(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::Tentative => "tentative",
            Self::Decline => "decline",
        }
    }

    fn action(self, route: Route) -> &'static str {
        match (self, route) {
            (Self::Accept, _) => "accept",
            (Self::Tentative, Route::Graph) => "tentativelyAccept",
            (Self::Tentative, Route::OutlookRest) => "tentativelyaccept",
            (Self::Decline, _) => "decline",
        }
    }
}

/// Arguments of `m365_calendar_respond`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct RespondArgs {
    /// The event `id` from m365_calendar_view, m365_calendar_search or m365_calendar_event. An
    /// occurrence's id answers only that occurrence; the series' id answers the whole series.
    pub event_id: String,
    /// `accept`, `tentative` or `decline`.
    pub response: Response,
    /// A note to the organizer.
    #[serde(default)]
    pub comment: Option<String>,
    /// Send the answer to the organizer (default true). `false` records it silently.
    #[serde(default)]
    pub send_response: Option<bool>,
    /// With `tentative` or `decline`: propose this new start (same forms as
    /// m365_calendar_create_event; needs `proposed_end`). Direct sign-in only.
    #[serde(default)]
    pub proposed_start: Option<String>,
    /// The proposed new end.
    #[serde(default)]
    pub proposed_end: Option<String>,
}

/// `m365_calendar_create_event`.
pub struct CalendarCreateEventTool;
/// `m365_calendar_respond`.
pub struct CalendarRespondTool;

fn calendar_route(c: &GraphClient) -> Route {
    c.route(Family::Calendar)
}

fn to_anyhow(e: GraphError) -> anyhow::Error {
    anyhow::anyhow!(e.user_message())
}

#[async_trait::async_trait]
impl Tool for CalendarCreateEventTool {
    const NAME: &'static str = CREATE_EVENT;
    const RISK: Risk = Risk::Destructive;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    const APPROVAL_PREVIEW: bool = true;
    type Args = CreateEventArgs;

    fn description(&self) -> String {
        "Create an event in the user's Microsoft 365 (Outlook) calendar: subject, start and end \
         (local date-time or RFC 3339; dates with `all_day`), optional location, description, \
         `attendees` (each `{email, type}`; every attendee gets an invitation by email, which \
         cannot be recalled without a cancellation), `teams_meeting` for a join link, \
         `calendar_id`, `show_as` and `reminder_minutes`. Without attendees nothing is sent. \
         Returns the event's id, web link, local times and join URL."
            .into()
    }

    async fn approval_preview(
        &self,
        a: CreateEventArgs,
        _: PreviewCx,
    ) -> anyhow::Result<Option<Map<String, Value>>> {
        let c = preview_client()?;
        create_event_card(calendar_route(&c), &a)
            .map(Some)
            .map_err(to_anyhow)
    }

    async fn call(&self, args: CreateEventArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(super::run(&cx, Self::NAME, |c| async move {
            calendar_create_event(&c, calendar_route(&c), args).await
        })
        .await)
    }
}

#[async_trait::async_trait]
impl Tool for CalendarRespondTool {
    const NAME: &'static str = RESPOND;
    const RISK: Risk = Risk::Destructive;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    const APPROVAL_PREVIEW: bool = true;
    type Args = RespondArgs;

    fn description(&self) -> String {
        "Answer a Microsoft 365 meeting invitation by `event_id`: `accept`, `tentative` or \
         `decline`, with an optional `comment` to the organizer; `send_response: false` records \
         the answer without telling the organizer. An occurrence's id answers that occurrence \
         only. With tentative/decline, `proposed_start`/`proposed_end` propose a new time (direct \
         sign-in only). Organizers cannot respond to their own events."
            .into()
    }

    async fn approval_preview(
        &self,
        a: RespondArgs,
        _: PreviewCx,
    ) -> anyhow::Result<Option<Map<String, Value>>> {
        let c = preview_client()?;
        respond_card(&c, calendar_route(&c), &a)
            .await
            .map(Some)
            .map_err(to_anyhow)
    }

    async fn call(&self, args: RespondArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(super::run(&cx, Self::NAME, |c| async move {
            calendar_respond(&c, calendar_route(&c), args).await
        })
        .await)
    }
}

fn bad(msg: impl Into<String>) -> GraphError {
    GraphError::Other(msg.into())
}

fn non_empty(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

fn need(route: Route) -> Need {
    Need {
        resource: route_resource(route),
        what: "changing the Outlook calendar",
        scopes: &["Calendars.ReadWrite"],
        instead: "Do it in Outlook instead.",
        not_found: NOT_FOUND,
    }
}

async fn post(
    c: &GraphClient,
    route: Route,
    path: &str,
    body: &Value,
) -> Result<Value, GraphError> {
    match c.post_json(route_resource(route), path, body).await {
        Ok(v) => Ok(v),
        Err(e) => Err(explained(c, e, &need(route)).await),
    }
}

// ---------------------------------------------------------------------------------------------
// Times

/// A time argument without an offset, as a wall-clock date-time; `None` for RFC 3339 with an
/// offset or `Z`, or anything unparseable.
fn naive_arg(s: &str) -> Option<NaiveDateTime> {
    let s = s.trim();
    if DateTime::parse_from_rfc3339(s).is_ok() {
        return None;
    }
    [
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
    ]
    .iter()
    .find_map(|f| NaiveDateTime::parse_from_str(s, f).ok())
    .or_else(|| {
        NaiveDate::parse_from_str(s, "%Y-%m-%d")
            .ok()
            .and_then(|d| d.and_hms_opt(0, 0, 0))
    })
}

/// The date of a time argument (a date, or the local date of a date-time).
fn date_arg(s: &str) -> Result<NaiveDate, GraphError> {
    let s = s.trim();
    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return Ok(d);
    }
    parse_time_arg(s)
        .map(|t| t.with_timezone(&Local).date_naive())
        .map_err(bad)
}

/// `{dateTime, timeZone}` for a timed argument, and its wall-clock value (for ordering): a
/// local time with an explicit `time_zone` is sent as written in that zone; anything else as
/// the UTC instant.
fn timed(s: &str, tz: Option<&str>) -> Result<(Value, NaiveDateTime), GraphError> {
    if let (Some(tz), Some(n)) = (tz, naive_arg(s)) {
        return Ok((
            json!({ "dateTime": n.format("%Y-%m-%dT%H:%M:%S").to_string(), "timeZone": tz }),
            n,
        ));
    }
    let t = parse_time_arg(s).map_err(bad)?.naive_utc();
    Ok((
        json!({ "dateTime": t.format("%Y-%m-%dT%H:%M:%S").to_string(), "timeZone": "UTC" }),
        t,
    ))
}

/// `(start, end)` as `{dateTime, timeZone}` objects, checked to be in order.
fn event_times(a: &CreateEventArgs) -> Result<(Value, Value), GraphError> {
    let tz = non_empty(a.time_zone.as_deref());
    if a.all_day == Some(true) {
        let start = date_arg(&a.start)?;
        let mut end = date_arg(&a.end)?;
        if end < start {
            return Err(bad("`end` is before `start`"));
        }
        if end == start {
            end = start + Duration::days(1);
        }
        let zone = tz
            .map(str::to_owned)
            .or_else(local_zone_name)
            .unwrap_or_else(|| "UTC".to_owned());
        let obj = |d: NaiveDate| json!({ "dateTime": format!("{}T00:00:00", d.format("%Y-%m-%d")), "timeZone": zone });
        return Ok((obj(start), obj(end)));
    }
    let (start, s) = timed(&a.start, tz)?;
    let (end, e) = timed(&a.end, tz)?;
    if e <= s {
        return Err(bad("`end` must be after `start`"));
    }
    Ok((start, end))
}

fn when_line(v: &Value, all_day: bool) -> String {
    let dt = str_ci(v, &["dateTime"]).unwrap_or("");
    let tz = str_ci(v, &["timeZone"]).unwrap_or("");
    if all_day {
        return dt.get(..10).unwrap_or(dt).to_owned();
    }
    if tz == "UTC" {
        return local_time_obj(Some(v)).unwrap_or_else(|| dt.to_owned());
    }
    format!("{} ({tz})", dt.get(..16).unwrap_or(dt))
}

// ---------------------------------------------------------------------------------------------
// m365_calendar_create_event

/// The event body for `route` (validates times and attendees).
pub fn event_body(route: Route, a: &CreateEventArgs) -> Result<Value, GraphError> {
    let subject = a.subject.trim();
    if subject.is_empty() {
        return Err(bad("`subject` is empty"));
    }
    let (start, end) = event_times(a)?;
    let mut o = Map::new();
    o.insert("subject".into(), subject.into());
    o.insert("start".into(), start);
    o.insert("end".into(), end);
    if a.all_day == Some(true) {
        o.insert("isAllDay".into(), true.into());
    }
    if let Some(l) = non_empty(a.location.as_deref()) {
        o.insert("location".into(), json!({ "displayName": l }));
    }
    if let Some(b) = non_empty(a.body.as_deref()) {
        o.insert(
            "body".into(),
            json!({ "contentType": enum_for_route(route, "text"), "content": b }),
        );
    }
    let attendees = a
        .attendees
        .iter()
        .map(|at| {
            let (name, address) = parse_recipient(&at.email)?;
            let mut ea = Map::new();
            ea.insert("address".into(), address.into());
            if let Some(n) = name {
                ea.insert("name".into(), n.into());
            }
            Ok(json!({
                "emailAddress": ea,
                "type": enum_for_route(route, at.kind.unwrap_or_default().graph()),
            }))
        })
        .collect::<Result<Vec<Value>, GraphError>>()?;
    if !attendees.is_empty() {
        o.insert("attendees".into(), attendees.into());
    }
    if a.teams_meeting == Some(true) {
        o.insert("isOnlineMeeting".into(), true.into());
        o.insert(
            "onlineMeetingProvider".into(),
            enum_for_route(route, "teamsForBusiness").into(),
        );
    }
    if let Some(s) = a.show_as {
        o.insert("showAs".into(), enum_for_route(route, s.graph()).into());
    }
    if let Some(m) = a.reminder_minutes {
        o.insert("isReminderOn".into(), true.into());
        o.insert("reminderMinutesBeforeStart".into(), m.into());
    }
    Ok(for_route(route, Value::Object(o)))
}

/// `m365_calendar_create_event`: `POST /me/events` (or `/me/calendars/{id}/events`).
pub async fn calendar_create_event(
    c: &GraphClient,
    route: Route,
    args: CreateEventArgs,
) -> Result<Value, GraphError> {
    let body = event_body(route, &args)?;
    let path = match non_empty(args.calendar_id.as_deref()) {
        Some(id) => format!("/me/calendars/{}/events", enc(id)),
        None => "/me/events".to_owned(),
    };
    let e = post(c, route, &path, &body).await?;
    let mut o = Map::new();
    for (key, out) in [
        ("id", "id"),
        ("webLink", "web_link"),
        ("subject", "subject"),
    ] {
        if let Some(v) = str_ci(&e, &[key]) {
            o.insert(out.into(), v.into());
        }
    }
    for key in ["start", "end"] {
        if let Some(t) = local_time_obj(get_ci(&e, key)) {
            o.insert(key.into(), t.into());
        }
    }
    let attendees = recipient_lines(get_ci(&e, "attendees"));
    o.insert(
        "attendees".into(),
        if attendees.is_empty() {
            Value::from(NO_INVITATIONS)
        } else {
            attendees.into()
        },
    );
    if let Some(j) =
        str_ci(&e, &["onlineMeeting", "joinUrl"]).or_else(|| str_ci(&e, &["onlineMeetingUrl"]))
    {
        o.insert("join_url".into(), j.into());
    }
    o.insert("backend".into(), backend_label(route).into());
    Ok(Value::Object(o))
}

/// `m365_calendar_create_event`'s approval card: subject, when, attendees, Teams meeting,
/// calendar. Needs no request; invalid arguments refuse the call here.
pub fn create_event_card(
    route: Route,
    a: &CreateEventArgs,
) -> Result<Map<String, Value>, GraphError> {
    let body = event_body(route, a)?;
    let all_day = a.all_day == Some(true);
    let start = get_ci(&body, "start")
        .map(|v| when_line(v, all_day))
        .unwrap_or_default();
    let end = get_ci(&body, "end")
        .map(|v| when_line(v, all_day))
        .unwrap_or_default();
    let when = if all_day {
        format!("{start} to {end} (all day; the end day is not included)")
    } else {
        format!("{start} to {end}")
    };
    let attendees: Vec<String> = a
        .attendees
        .iter()
        .map(|x| x.email.trim().to_owned())
        .collect();
    Ok(card(&[
        ("subject", a.subject.trim().to_owned()),
        ("when", when),
        (
            "attendees",
            if attendees.is_empty() {
                NO_INVITATIONS.to_owned()
            } else {
                format!("invitations go to: {}", attendees.join(", "))
            },
        ),
        (
            "teams_meeting",
            if a.teams_meeting == Some(true) {
                "yes".into()
            } else {
                String::new()
            },
        ),
        (
            "calendar",
            non_empty(a.calendar_id.as_deref())
                .map_or_else(|| "main calendar".to_owned(), str::to_owned),
        ),
        (
            "location",
            non_empty(a.location.as_deref()).unwrap_or("").to_owned(),
        ),
    ]))
}

// ---------------------------------------------------------------------------------------------
// m365_calendar_respond

async fn get_event(c: &GraphClient, route: Route, id: &str) -> Result<Value, GraphError> {
    let path = format!(
        "/me/events/{}?$select={}",
        enc(id),
        select_for_route(route, EVENT_FIELDS)
    );
    match c.get_json(route_resource(route), &path).await {
        Ok(v) => Ok(v),
        Err(e) => Err(explained(c, e, &need(route)).await),
    }
}

/// A proposed new time: start and end.
type Span = (DateTime<Utc>, DateTime<Utc>);

fn proposed(route: Route, a: &RespondArgs) -> Result<Option<Span>, GraphError> {
    let (s, e) = match (
        non_empty(a.proposed_start.as_deref()),
        non_empty(a.proposed_end.as_deref()),
    ) {
        (None, None) => return Ok(None),
        (Some(s), Some(e)) => (s, e),
        _ => {
            return Err(bad(
                "give both `proposed_start` and `proposed_end`, or neither",
            ));
        }
    };
    if a.response == Response::Accept {
        return Err(bad(
            "a new time can only be proposed with `tentative` or `decline`",
        ));
    }
    if route == Route::OutlookRest {
        return Err(bad(
            "proposing a new time works only with the direct Microsoft 365 sign-in; answer \
             with a `comment` suggesting the time instead",
        ));
    }
    let s = parse_time_arg(s).map_err(bad)?;
    let e = parse_time_arg(e).map_err(bad)?;
    if e <= s {
        return Err(bad("`proposed_end` must be after `proposed_start`"));
    }
    Ok(Some((s, e)))
}

/// `m365_calendar_respond`: `POST /me/events/{id}/accept | tentativelyAccept | decline`. An
/// organizer is refused; when the organizer asked for no responses the answer is recorded
/// without sending one, and the result says so.
pub async fn calendar_respond(
    c: &GraphClient,
    route: Route,
    args: RespondArgs,
) -> Result<Value, GraphError> {
    let id = args.event_id.trim();
    if id.is_empty() {
        return Err(bad("`event_id` is empty"));
    }
    let new_time = proposed(route, &args)?;
    let ev = get_event(c, route, id).await?;
    if get_ci(&ev, "isOrganizer").and_then(Value::as_bool) == Some(true) {
        return Err(bad(
            "you are the organizer of this event; organizers do not respond to their own \
             invitations",
        ));
    }
    let mut send = args.send_response != Some(false);
    let mut note = None;
    if send && get_ci(&ev, "responseRequested").and_then(Value::as_bool) == Some(false) {
        send = false;
        note = Some(
            "the organizer did not request responses, so the answer was recorded without \
             sending one",
        );
    }
    let mut body = json!({
        "comment": args.comment.as_deref().unwrap_or(""),
        "sendResponse": send,
    });
    if let Some((s, e)) = new_time {
        let at = |t: DateTime<Utc>| json!({ "dateTime": t.format("%Y-%m-%dT%H:%M:%S").to_string(), "timeZone": "UTC" });
        body["proposedNewTime"] = json!({ "start": at(s), "end": at(e) });
    }
    let path = format!("/me/events/{}/{}", enc(id), args.response.action(route));
    post(c, route, &path, &for_route(route, body)).await?;
    let mut out = json!({
        "event_id": id,
        "response": args.response.as_str(),
        "sent_to_organizer": send,
        "backend": backend_label(route),
    });
    if let Some(s) = str_ci(&ev, &["subject"]) {
        out["subject"] = s.into();
    }
    if let Some(n) = note {
        out["note"] = n.into();
    }
    Ok(out)
}

/// `m365_calendar_respond`'s approval card: event, organizer, when, response, comment,
/// send_response.
pub async fn respond_card(
    c: &GraphClient,
    route: Route,
    a: &RespondArgs,
) -> Result<Map<String, Value>, GraphError> {
    let id = a.event_id.trim();
    if id.is_empty() {
        return Err(bad("`event_id` is empty"));
    }
    let new_time = proposed(route, a)?;
    let ev = get_event(c, route, id).await?;
    let when = match (
        local_time_obj(get_ci(&ev, "start")),
        local_time_obj(get_ci(&ev, "end")),
    ) {
        (Some(s), Some(e)) => format!("{s} to {e}"),
        (Some(s), None) => s,
        _ => String::new(),
    };
    let send = a.send_response != Some(false);
    let send_line = match (
        send,
        get_ci(&ev, "responseRequested").and_then(Value::as_bool),
    ) {
        (false, _) => "no (recorded silently)".to_owned(),
        (true, Some(false)) => "no (the organizer did not request responses)".to_owned(),
        (true, _) => "yes".to_owned(),
    };
    let response = match new_time {
        Some((s, e)) => format!(
            "{}, proposing {} to {}",
            a.response.as_str(),
            s.with_timezone(&Local).format("%Y-%m-%d %H:%M"),
            e.with_timezone(&Local).format("%Y-%m-%d %H:%M")
        ),
        None => a.response.as_str().to_owned(),
    };
    Ok(card(&[
        (
            "event",
            str_ci(&ev, &["subject"])
                .unwrap_or("(no subject)")
                .to_owned(),
        ),
        (
            "organizer",
            get_ci(&ev, "organizer")
                .and_then(recipient_line)
                .unwrap_or_default(),
        ),
        ("when", when),
        ("response", response),
        (
            "comment",
            a.comment.as_deref().unwrap_or("").trim().to_owned(),
        ),
        ("send_response", send_line),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(start: &str, end: &str) -> CreateEventArgs {
        CreateEventArgs {
            subject: "Sync".into(),
            start: start.into(),
            end: end.into(),
            ..CreateEventArgs::default()
        }
    }

    #[test]
    fn offsets_become_utc_and_zoned_local_times_stay_as_written() {
        let b = event_body(
            Route::Graph,
            &args("2026-05-04T09:00:00+02:00", "2026-05-04T09:30:00+02:00"),
        )
        .unwrap();
        assert_eq!(
            b["start"],
            json!({"dateTime": "2026-05-04T07:00:00", "timeZone": "UTC"})
        );
        let mut a = args("2026-05-04T09:00", "2026-05-04T10:00");
        a.time_zone = Some("Europe/Berlin".into());
        let b = event_body(Route::OutlookRest, &a).unwrap();
        assert_eq!(
            b["Start"],
            json!({"DateTime": "2026-05-04T09:00:00", "TimeZone": "Europe/Berlin"})
        );
        assert!(
            event_body(
                Route::Graph,
                &args("2026-05-04T10:00:00Z", "2026-05-04T09:00:00Z")
            )
            .is_err()
        );
    }

    #[test]
    fn a_one_day_all_day_event_ends_the_next_day() {
        let mut a = args("2026-05-04", "2026-05-04");
        a.all_day = Some(true);
        a.time_zone = Some("UTC".into());
        let b = event_body(Route::Graph, &a).unwrap();
        assert_eq!(b["isAllDay"], true);
        assert_eq!(b["end"]["dateTime"], "2026-05-05T00:00:00");
    }

    #[test]
    fn the_card_says_no_invitations_without_attendees() {
        let c = create_event_card(
            Route::Graph,
            &args("2026-05-04T09:00:00Z", "2026-05-04T09:30:00Z"),
        )
        .unwrap();
        assert_eq!(c["attendees"], NO_INVITATIONS);
        assert!(!c.contains_key("teams_meeting"));
        let mut a = args("2026-05-04T09:00:00Z", "2026-05-04T09:30:00Z");
        a.attendees = vec![Attendee {
            email: "not an address".into(),
            kind: None,
        }];
        assert!(create_event_card(Route::Graph, &a).is_err());
    }
}
