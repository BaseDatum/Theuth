//! The people tools (CONTRACT.md §3): the signed-in user's profile, directory search, one
//! person's card with presence, and the org chart, over Microsoft Graph with the token Outlook on
//! the web itself uses (the same calls as opencalendarcompanion's People app: its `$select` list,
//! `/manager` walk and `directReports` paging, 500-person cap). On the browser sign-in search
//! falls back to Outlook's own people-suggestion API when Graph cannot search, and presence comes
//! from Teams' presence service first; the direct sign-in has only Graph tokens, so it uses
//! Graph alone (`/me/people`, `/users?$search`, `getPresencesByUserId`; design 255 §6.2).

use std::sync::Arc;
use std::time::Duration;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tools::{Risk, Tool, ToolCx, ToolOutput};

use super::{ToolSpec, enc, finish, odata_str};
use crate::BackendKind;
use crate::backend::{Family, Route};
use crate::client::{GraphClient, GraphError};
use crate::token::{Resource, TokenError};

/// The directory fields every lookup reads (opencalendarcompanion's `UserFields`).
pub const USER_FIELDS: &str = "id,displayName,mail,userPrincipalName,jobTitle,department,\
officeLocation,companyName,businessPhones,mobilePhone";
/// The `/me/people` fields search reads.
pub const PEOPLE_FIELDS: &str = "id,displayName,scoredEmailAddresses,userPrincipalName,jobTitle,\
department,officeLocation,companyName,phones,personType";
/// Managers `m365_org` walks up.
pub const MAX_MANAGER_LEVELS: usize = 10;
/// Most direct reports `m365_org` lists (the companion's directory cap).
pub const MAX_REPORTS: usize = 500;
/// Default and largest `limit` of `m365_people_search`.
pub const DEFAULT_SEARCH_LIMIT: usize = 25;
/// See [`DEFAULT_SEARCH_LIMIT`].
pub const MAX_SEARCH_LIMIT: usize = 100;
/// How long `m365_person` waits for presence before answering without it.
pub const PRESENCE_BUDGET: Duration = Duration::from_secs(10);

/// This family's tools.
#[must_use]
pub fn tools() -> Vec<ToolSpec> {
    vec![
        Arc::new(MeTool),
        Arc::new(PeopleSearchTool),
        Arc::new(PersonTool),
        Arc::new(OrgTool),
    ]
}

/// Arguments of `m365_me`: none.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct MeArgs {}

/// Arguments of `m365_people_search`.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct PeopleSearchArgs {
    /// A name, part of a name, an email address or a department (`Ada`, `ada.lovelace@contoso.com`,
    /// `Finance`). Empty lists the people the user works with most.
    #[serde(default)]
    pub query: String,
    /// Most people to return (default 25, at most 100).
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Arguments of `m365_person`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct PersonArgs {
    /// The person's email address or directory id (an `id` from m365_people_search or m365_org).
    pub id_or_email: String,
}

/// Arguments of `m365_org`.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct OrgArgs {
    /// Whose place in the org chart: an email address or directory id. Omit for the user.
    #[serde(default)]
    pub id_or_email: Option<String>,
}

/// `m365_me`.
pub struct MeTool;
/// `m365_people_search`.
pub struct PeopleSearchTool;
/// `m365_person`.
pub struct PersonTool;
/// `m365_org`.
pub struct OrgTool;

async fn with_client<F, Fut>(f: F) -> ToolOutput
where
    F: FnOnce(Arc<GraphClient>) -> Fut,
    Fut: Future<Output = Result<Value, GraphError>>,
{
    match super::client() {
        Ok(c) => {
            let kind = c.kind();
            super::finish_on(kind, f(c).await)
        }
        Err(e) => finish(Err(e)),
    }
}

#[async_trait::async_trait]
impl Tool for MeTool {
    const NAME: &'static str = "m365_me";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = MeArgs;

    fn description(&self) -> String {
        "The signed-in Microsoft 365 user's own directory profile: id, name, email, sign-in name, \
         job title, department, office, company and phones."
            .into()
    }

    async fn call(&self, _: MeArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(with_client(|c| async move { me(&c).await }).await)
    }
}

#[async_trait::async_trait]
impl Tool for PeopleSearchTool {
    const NAME: &'static str = "m365_people_search";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = PeopleSearchArgs;

    fn description(&self) -> String {
        "Find people in the user's Microsoft 365 organization and contacts by name, email or \
         department: the people the user works with ranked first, then directory matches. Each has \
         id, name, email, job title, department, office, company and phones; `kind` marks anyone who \
         is not a user of the organization (personal contact, group). An empty `query` lists the \
         people the user works with most. `limit` defaults to 25 (max 100); `truncated: true` means \
         more matched, so use a fuller name or the email. Pass an `id` or email to m365_person or \
         m365_org."
            .into()
    }

    async fn call(&self, args: PeopleSearchArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(with_client(|c| async move { people_search(&c, args).await }).await)
    }
}

#[async_trait::async_trait]
impl Tool for PersonTool {
    const NAME: &'static str = "m365_person";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = PersonArgs;

    fn description(&self) -> String {
        "One person in the user's Microsoft 365 organization by email or directory id: name, email, \
         job title, department, office, company, phones, a Teams chat link and, when Teams provides \
         it, their presence (availability, activity, out-of-office note). Use m365_people_search \
         first when you only know a name."
            .into()
    }

    async fn call(&self, args: PersonArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(with_client(|c| async move { person(&c, args).await }).await)
    }
}

#[async_trait::async_trait]
impl Tool for OrgTool {
    const NAME: &'static str = "m365_org";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = OrgArgs;

    fn description(&self) -> String {
        "Someone's place in the Microsoft 365 org chart (default: the user): their profile, their \
         management chain from their direct manager upward (up to 10 levels) and their direct \
         reports (up to 500, by name). `truncated: true` comes with a hint on how to see the rest."
            .into()
    }

    async fn call(&self, args: OrgArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(with_client(|c| async move { org(&c, args).await }).await)
    }
}

// ---------------------------------------------------------------------------------------------
// m365_me / m365_person

/// `m365_me`.
pub async fn me(c: &GraphClient) -> Result<Value, GraphError> {
    let u = c
        .get_json(Resource::Graph, &format!("/me?$select={USER_FIELDS}"))
        .await?;
    Ok(user(&u, true))
}

/// `m365_person`.
pub async fn person(c: &GraphClient, args: PersonArgs) -> Result<Value, GraphError> {
    let key = args.id_or_email.trim();
    if key.is_empty() || key.eq_ignore_ascii_case("me") {
        return Err(GraphError::Other(
            "`id_or_email` is empty; pass an email address or an id from m365_people_search (use \
             m365_me for the user)"
                .into(),
        ));
    }
    let u = get_user(c, key).await?;
    let mut out = user(&u, true);
    if let Some(email) = out.get("email").and_then(Value::as_str) {
        out["teams_chat"] = format!(
            "https://teams.microsoft.com/l/chat/0/0?users={}",
            enc(email)
        )
        .into();
    }
    if let Some(id) = out.get("id").and_then(Value::as_str).map(str::to_owned)
        && let Some(p) = presence(c, &id).await
    {
        out["presence"] = p;
    }
    Ok(out)
}

/// The directory entry for `key`: the user (`me` or empty), a directory id, or an email address
/// (a sign-in name first, then a `mail` match, since the two usually but not always agree).
async fn get_user(c: &GraphClient, key: &str) -> Result<Value, GraphError> {
    let key = key.trim();
    if key.is_empty() || key.eq_ignore_ascii_case("me") {
        return c
            .get_json(Resource::Graph, &format!("/me?$select={USER_FIELDS}"))
            .await;
    }
    if !key.contains('@') && !is_guid(key) {
        return Err(GraphError::Other(format!(
            "`{key}` is not an email address or directory id; find the person with \
             m365_people_search and pass their email or id"
        )));
    }
    let path = format!("/users/{}?$select={USER_FIELDS}", enc(key));
    match c.get_json(Resource::Graph, &path).await {
        Err(e) if e.status() == Some(404) && key.contains('@') => {
            tracing::debug!(target: "m365", "no user with that sign-in name; trying a mail match");
            let filter = enc(&format!("mail eq {}", odata_str(key)));
            let found = c
                .get_json(
                    Resource::Graph,
                    &format!("/users?$filter={filter}&$select={USER_FIELDS}&$top=1"),
                )
                .await?;
            found
                .get("value")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .cloned()
                .ok_or_else(|| GraphError::Http {
                    status: 404,
                    code: Some("Request_ResourceNotFound".into()),
                    message: format!(
                        "no one in the organization's directory has the address {key} (it may be \
                         a guest or an outside contact; m365_people_search finds those)"
                    ),
                    request_id: None,
                })
        }
        r => r,
    }
}

fn is_guid(s: &str) -> bool {
    s.len() == 36
        && s.char_indices().all(|(i, ch)| match i {
            8 | 13 | 18 | 23 => ch == '-',
            _ => ch.is_ascii_hexdigit(),
        })
}

// ---------------------------------------------------------------------------------------------
// Presence

/// Presence for directory id `id`: Teams' presence service (the token Outlook on the web uses for
/// its presence dots), else Graph `getPresencesByUserId`; `None` when neither answers within
/// [`PRESENCE_BUDGET`]. Never an error: presence is optional.
async fn presence(c: &GraphClient, id: &str) -> Option<Value> {
    match tokio::time::timeout(PRESENCE_BUDGET, presence_inner(c, id)).await {
        Ok(p) => p,
        Err(_) => {
            tracing::info!(target: "m365", budget_s = PRESENCE_BUDGET.as_secs(), "presence timed out; answering without it");
            None
        }
    }
}

async fn presence_inner(c: &GraphClient, id: &str) -> Option<Value> {
    // The direct sign-in holds no Teams presence token: Graph only.
    if !matches!(c.kind(), BackendKind::Direct) {
        let body = json!([{ "mri": format!("8:orgid:{id}") }]);
        match c
            .post_json(Resource::Presence, "/v1/presence/getpresence/", &body)
            .await
        {
            Ok(v) => {
                if let Some(p) = teams_presence(&v, id) {
                    return Some(p);
                }
                tracing::debug!(target: "m365", "Teams presence answered without an availability");
            }
            Err(e) => {
                tracing::info!(target: "m365", error = %e, "Teams presence unavailable; trying Graph")
            }
        }
    }
    match c
        .post_json(
            Resource::Graph,
            "/communications/getPresencesByUserId",
            &json!({ "ids": [id] }),
        )
        .await
    {
        Ok(v) => {
            let p = v
                .get("value")
                .and_then(Value::as_array)
                .and_then(|a| {
                    a.iter()
                        .find(|p| str_of(p, "id").is_none_or(|x| x.eq_ignore_ascii_case(id)))
                })
                .and_then(graph_presence);
            if p.is_none() {
                tracing::debug!(target: "m365", "Graph presence answered without an availability");
            }
            p
        }
        Err(e) => {
            tracing::info!(target: "m365", error = %e, "Graph presence unavailable; answering without presence");
            None
        }
    }
}

/// `[{"mri": "8:orgid:<id>", "presence": {"availability", "activity", "calendarData": {...}}}]`.
fn teams_presence(v: &Value, id: &str) -> Option<Value> {
    let entry = v.as_array()?.iter().find(|e| {
        str_of(e, "mri").is_none_or(|m| m.to_ascii_lowercase().ends_with(&id.to_ascii_lowercase()))
    })?;
    let p = entry.get("presence")?;
    let mut o = Map::new();
    let availability = str_of(p, "availability").filter(|a| a != "PresenceUnknown")?;
    o.insert("availability".into(), availability.into());
    if let Some(a) = str_of(p, "activity").filter(|a| a != "PresenceUnknown") {
        o.insert("activity".into(), a.into());
    }
    if let Some(cal) = p.get("calendarData") {
        if cal.get("isOutOfOffice").and_then(Value::as_bool) == Some(true) {
            o.insert("out_of_office".into(), true.into());
        }
        if let Some(m) = cal
            .get("outOfOfficeNote")
            .and_then(|n| str_of(n, "message"))
        {
            o.insert("out_of_office_message".into(), m.into());
        }
    }
    Some(Value::Object(o))
}

/// Graph `presence`: `{"availability", "activity", "outOfOfficeSettings": {"message", "isOutOfOffice"}}`.
fn graph_presence(p: &Value) -> Option<Value> {
    let mut o = Map::new();
    let availability = str_of(p, "availability").filter(|a| a != "PresenceUnknown")?;
    o.insert("availability".into(), availability.into());
    if let Some(a) = str_of(p, "activity").filter(|a| a != "PresenceUnknown") {
        o.insert("activity".into(), a.into());
    }
    if let Some(ooo) = p.get("outOfOfficeSettings") {
        if ooo.get("isOutOfOffice").and_then(Value::as_bool) == Some(true) {
            o.insert("out_of_office".into(), true.into());
        }
        if let Some(m) = str_of(ooo, "message") {
            o.insert("out_of_office_message".into(), m.into());
        }
    }
    Some(Value::Object(o))
}

// ---------------------------------------------------------------------------------------------
// m365_people_search

/// One search source's outcome.
struct Found {
    people: Vec<Value>,
    more: bool,
}

/// `m365_people_search`.
pub async fn people_search(c: &GraphClient, args: PeopleSearchArgs) -> Result<Value, GraphError> {
    let limit = args
        .limit
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_SEARCH_LIMIT);
    let query = args.query.trim().to_owned();
    // `"` and `\` would end or escape the `$search` phrase they sit in.
    let phrase: String = query.chars().filter(|c| !matches!(c, '"' | '\\')).collect();
    let phrase = phrase.trim();

    let relevant = async {
        let path = if phrase.is_empty() {
            format!("/me/people?$top={limit}&$select={PEOPLE_FIELDS}")
        } else {
            format!(
                "/me/people?$search={}&$top={limit}&$select={PEOPLE_FIELDS}",
                enc(&format!("\"{phrase}\""))
            )
        };
        let v = c.get_json(Resource::Graph, &path).await?;
        Ok::<_, GraphError>(found(&v, people_item))
    };
    let directory = async {
        if phrase.is_empty() {
            return Ok(None);
        }
        let search = format!("\"displayName:{phrase}\" OR \"mail:{phrase}\"");
        let path = format!(
            "/users?$search={}&$top={limit}&$select={USER_FIELDS}",
            enc(&search)
        );
        let v = c.get_json(Resource::Graph, &path).await?;
        Ok::<_, GraphError>(Some(found(&v, |u| Some(user(u, false)))))
    };
    // Directory search does not match departments (the companion adds this for the same reason).
    let department = async {
        if query.chars().count() < 2 {
            return Ok(None);
        }
        let filter = enc(&format!("startsWith(department,{})", odata_str(&query)));
        let path = format!("/users?$filter={filter}&$top={limit}&$select={USER_FIELDS}");
        let v = c.get_json(Resource::Graph, &path).await?;
        Ok::<_, GraphError>(Some(found(&v, |u| Some(user(u, false)))))
    };
    let (relevant, directory, department) = tokio::join!(relevant, directory, department);

    let mut sources: Vec<(&str, Result<Found, GraphError>)> =
        vec![("people you work with", relevant)];
    if let Some(r) = directory.transpose() {
        sources.push(("directory", r));
    }
    if let Some(r) = department.transpose() {
        sources.push(("department", r));
    }

    let mut lists = Vec::new();
    let mut failures: Vec<(&str, GraphError)> = Vec::new();
    for (label, r) in sources {
        match r {
            Ok(f) => lists.push(f),
            // The user has to act; every other source would say the same.
            Err(GraphError::Token(e @ (TokenError::NoHost | TokenError::NotSignedIn(_)))) => {
                return Err(GraphError::Token(e));
            }
            Err(e) => failures.push((label, e)),
        }
    }

    let mut via = "graph";
    // Outlook's suggestions need an Outlook token, which only the browser sign-in has.
    if lists.is_empty() && matches!(c.route(Family::PeopleSearch), Route::Graph) {
        return Err(failures
            .into_iter()
            .next()
            .map(|(_, e)| e)
            .unwrap_or_else(|| GraphError::Other("Microsoft Graph people search failed".into())));
    }
    if lists.is_empty() {
        tracing::info!(target: "m365", "Graph people search failed; trying Outlook people suggestions");
        match outlook_suggestions(c, &query, limit).await {
            Ok(f) => {
                lists.push(f);
                via = "outlook";
            }
            Err(e) => {
                tracing::info!(target: "m365", error = %e, "Outlook people suggestions failed too");
                // The Graph failure says what went wrong first; it is the one to report.
                return Err(failures.into_iter().next().map_or(e, |(_, e)| e));
            }
        }
    }

    let mut seen = std::collections::HashSet::new();
    let mut people = Vec::new();
    let mut truncated = false;
    for f in lists {
        truncated |= f.more;
        for p in f.people {
            // The same person can come back by id from one source and by email from another.
            let keys: Vec<String> = [
                str_of(&p, "id").map(|i| format!("id:{}", i.to_ascii_lowercase())),
                str_of(&p, "email").map(|e| format!("mail:{}", e.to_ascii_lowercase())),
            ]
            .into_iter()
            .flatten()
            .collect();
            if keys.iter().any(|k| seen.contains(k)) {
                continue;
            }
            seen.extend(keys);
            people.push(p);
        }
    }
    if people.len() > limit {
        people.truncate(limit);
        truncated = true;
    }

    let mut out = json!({
        "query": query,
        "count": people.len(),
        "truncated": truncated,
        "people": people,
    });
    if via == "outlook" {
        out["source"] = "outlook".into();
    } else if !failures.is_empty() {
        out["unavailable"] = failures
            .iter()
            .map(|(label, e)| Value::String(format!("{label}: {e}")))
            .collect();
    }
    if truncated {
        out["hint"] = if query.is_empty() {
            format!("only the top {limit} are listed; raise `limit` (max {MAX_SEARCH_LIMIT}) or search by name")
        } else {
            format!(
                "more people match; use a fuller name or the email address, or raise `limit` (max \
                 {MAX_SEARCH_LIMIT})"
            )
        }
        .into();
    }
    Ok(out)
}

fn found(v: &Value, map: impl Fn(&Value) -> Option<Value>) -> Found {
    let people = v
        .get("value")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(&map).collect())
        .unwrap_or_default();
    let more = v
        .get("@odata.nextLink")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    Found { people, more }
}

/// Outlook on the web's own people search (`/search/api/v1/suggestions` on the Outlook host), as
/// opencalendarcompanion's People app calls it: mailbox and directory people and groups.
async fn outlook_suggestions(
    c: &GraphClient,
    query: &str,
    limit: usize,
) -> Result<Found, GraphError> {
    let url = c
        .base(Resource::Outlook)
        .join("/search/api/v1/suggestions")
        .map_err(|e| GraphError::Other(format!("Outlook search URL: {e}")))?;
    let term = |k: &str, v: &str| {
        let mut t = Map::new();
        t.insert(k.to_owned(), v.into());
        json!({ "Term": t })
    };
    let body = json!({
        "Cvid": uuid::Uuid::new_v4().to_string(),
        "EntityRequests": [{
            "EntityType": "People",
            "Query": { "QueryString": query },
            "Size": limit,
            "Provenances": ["Mailbox", "Directory"],
            "Fields": ["Id", "DisplayName", "EmailAddresses", "PeopleType", "PeopleSubtype",
                "CompanyName", "Department", "OfficeLocation", "JobTitle", "GivenName", "Surname",
                "Phones", "ExternalDirectoryObjectId", "UserPrincipalName"],
            "Filter": { "And": [
                { "Or": [term("PeopleType", "Person"), term("PeopleType", "Group")] },
                { "Or": [
                    term("PeopleSubtype", "OrganizationUser"),
                    term("PeopleSubtype", "OrganizationContact"),
                    term("PeopleSubtype", "PersonalContact"),
                    term("PeopleSubtype", "PersonalDistributionList"),
                ] },
            ] },
        }],
        "Scenario": { "Name": "owa.react.people" },
        "TextDecorations": "1",
        "TimeZone": "UTC",
        "LogicalId": uuid::Uuid::new_v4().to_string(),
    });
    let v = c.post_json(Resource::Outlook, url.as_str(), &body).await?;
    let people: Vec<Value> = v
        .get("Groups")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|g| g.get("Suggestions").and_then(Value::as_array))
        .flatten()
        .filter_map(suggestion_item)
        .collect();
    let more = people.len() >= limit;
    Ok(Found { people, more })
}

// ---------------------------------------------------------------------------------------------
// m365_org

/// `m365_org`.
pub async fn org(c: &GraphClient, args: OrgArgs) -> Result<Value, GraphError> {
    let key = args.id_or_email.as_deref().unwrap_or("me");
    let u = get_user(c, key).await?;
    let me = user(&u, true);
    let Some(id) = str_of(&me, "id") else {
        return Err(GraphError::Other(
            "this directory entry has no id, so it has no place in the org chart".into(),
        ));
    };

    let reports = async {
        let path = format!(
            "/users/{}/directReports?$select={USER_FIELDS}&$top=100",
            enc(&id)
        );
        c.paged(Resource::Graph, &path, MAX_REPORTS).await
    };
    let chain = async {
        let mut chain: Vec<Value> = Vec::new();
        let mut cur = id.clone();
        let mut more = false;
        loop {
            let Some(m) = manager(c, &cur).await? else {
                break;
            };
            let Some(mid) = str_of(&m, "id") else { break };
            if mid.eq_ignore_ascii_case(&id)
                || chain
                    .iter()
                    .any(|x| str_of(x, "id").is_some_and(|x| x.eq_ignore_ascii_case(&mid)))
            {
                tracing::debug!(target: "m365", "manager chain loops; stopping");
                break;
            }
            if chain.len() == MAX_MANAGER_LEVELS {
                more = true;
                break;
            }
            chain.push(user(&m, false));
            cur = mid;
        }
        Ok::<_, GraphError>((chain, more))
    };
    let (reports, chain) = tokio::join!(reports, chain);
    let reports = reports?;
    let (managers, managers_more) = chain?;

    let mut list: Vec<Value> = reports
        .items
        .iter()
        .filter(|u| str_of(u, "@odata.type").is_none_or(|t| t == "#microsoft.graph.user"))
        .map(|u| user(u, false))
        .collect();
    list.sort_by_cached_key(|p| str_of(p, "name").unwrap_or_default().to_lowercase());

    let truncated = reports.truncated || managers_more;
    let mut out = json!({
        "person": me,
        "managers": managers,
        "direct_report_count": list.len(),
        "direct_reports": list,
        "truncated": truncated,
    });
    if truncated {
        let mut hints = Vec::new();
        if managers_more {
            hints.push(format!(
                "the management chain goes above {MAX_MANAGER_LEVELS} levels: call m365_org with the \
                 last manager's id to continue upward"
            ));
        }
        if reports.truncated {
            hints.push(format!(
                "more than {MAX_REPORTS} direct reports: only {MAX_REPORTS} are listed; use \
                 m365_people_search to find a specific one"
            ));
        }
        out["hint"] = hints.join("; ").into();
    }
    Ok(out)
}

/// `id`'s manager; `None` at the top of the org (Graph answers 404).
async fn manager(c: &GraphClient, id: &str) -> Result<Option<Value>, GraphError> {
    let path = format!("/users/{}/manager?$select={USER_FIELDS}", enc(id));
    match c.get_json(Resource::Graph, &path).await {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.status() == Some(404) => Ok(None),
        Err(e) => Err(e),
    }
}

// ---------------------------------------------------------------------------------------------
// Shapes

/// A non-empty string field with Outlook's search-highlight markers (U+E000 / U+E001) removed.
fn str_of(v: &Value, key: &str) -> Option<String> {
    let s = v.get(key)?.as_str()?.replace(['\u{E000}', '\u{E001}'], "");
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_owned())
}

fn insert(o: &mut Map<String, Value>, k: &str, v: Option<String>) {
    if let Some(v) = v {
        o.insert(k.into(), v.into());
    }
}

fn push_phone(phones: &mut Vec<Value>, number: Option<String>, kind: Option<String>) {
    let Some(number) = number else { return };
    if phones.iter().any(|p| p["number"] == number.as_str()) {
        return;
    }
    let mut p = Map::new();
    p.insert("number".into(), number.into());
    insert(&mut p, "type", kind);
    phones.push(Value::Object(p));
}

/// A Graph `user`. `full` adds the sign-in name (when it differs from the email), company and
/// phones; list entries carry the rest.
fn user(u: &Value, full: bool) -> Value {
    let mut o = Map::new();
    let email = str_of(u, "mail").or_else(|| str_of(u, "userPrincipalName"));
    insert(&mut o, "id", str_of(u, "id"));
    o.insert(
        "name".into(),
        str_of(u, "displayName")
            .or_else(|| email.clone())
            .unwrap_or_else(|| "(unknown)".into())
            .into(),
    );
    if full
        && let Some(upn) = str_of(u, "userPrincipalName")
        && email
            .as_deref()
            .is_none_or(|e| !e.eq_ignore_ascii_case(&upn))
    {
        o.insert("upn".into(), upn.into());
    }
    insert(&mut o, "email", email);
    insert(&mut o, "title", str_of(u, "jobTitle"));
    insert(&mut o, "department", str_of(u, "department"));
    insert(&mut o, "office", str_of(u, "officeLocation"));
    if full {
        insert(&mut o, "company", str_of(u, "companyName"));
    }
    let mut phones = Vec::new();
    for n in u
        .get("businessPhones")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        push_phone(
            &mut phones,
            n.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            Some("business".into()),
        );
    }
    push_phone(&mut phones, str_of(u, "mobilePhone"), Some("mobile".into()));
    if !phones.is_empty() {
        o.insert("phones".into(), phones.into());
    }
    Value::Object(o)
}

/// A Graph `/me/people` entry.
fn people_item(p: &Value) -> Option<Value> {
    let email = p
        .get("scoredEmailAddresses")
        .and_then(Value::as_array)
        .and_then(|a| a.iter().find_map(|e| str_of(e, "address")))
        .or_else(|| str_of(p, "userPrincipalName"));
    let name = str_of(p, "displayName").or_else(|| email.clone())?;
    let mut o = Map::new();
    insert(&mut o, "id", str_of(p, "id"));
    o.insert("name".into(), name.into());
    insert(&mut o, "email", email);
    insert(&mut o, "title", str_of(p, "jobTitle"));
    insert(&mut o, "department", str_of(p, "department"));
    insert(&mut o, "office", str_of(p, "officeLocation"));
    insert(&mut o, "company", str_of(p, "companyName"));
    let mut phones = Vec::new();
    for ph in p
        .get("phones")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        push_phone(&mut phones, str_of(ph, "number"), str_of(ph, "type"));
    }
    if !phones.is_empty() {
        o.insert("phones".into(), phones.into());
    }
    let kind = p
        .get("personType")
        .and_then(|t| str_of(t, "subclass"))
        .filter(|s| s != "OrganizationUser");
    insert(&mut o, "kind", kind);
    Some(Value::Object(o))
}

/// An Outlook people suggestion (`Id` is `objectId@tenantId`).
fn suggestion_item(s: &Value) -> Option<Value> {
    let first = s
        .get("EmailAddresses")
        .and_then(Value::as_array)
        .and_then(|a| a.first());
    let email = first
        .and_then(|f| {
            f.as_str()
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(str::to_owned)
                .or_else(|| str_of(f, "Address"))
        })
        .or_else(|| str_of(s, "EmailAddress"))
        .or_else(|| str_of(s, "UserPrincipalName"));
    let name = str_of(s, "DisplayName").or_else(|| email.clone())?;
    let id = str_of(s, "ExternalDirectoryObjectId")
        .or_else(|| str_of(s, "Id").and_then(|i| i.split('@').next().map(str::to_owned)));
    let mut o = Map::new();
    insert(&mut o, "id", id);
    o.insert("name".into(), name.into());
    insert(&mut o, "email", email);
    insert(&mut o, "title", str_of(s, "JobTitle"));
    insert(&mut o, "department", str_of(s, "Department"));
    insert(&mut o, "office", str_of(s, "OfficeLocation"));
    insert(&mut o, "company", str_of(s, "CompanyName"));
    let mut phones = Vec::new();
    for ph in s
        .get("Phones")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let number = ph
            .as_str()
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(str::to_owned)
            .or_else(|| str_of(ph, "Number"));
        push_phone(&mut phones, number, str_of(ph, "Type"));
    }
    if !phones.is_empty() {
        o.insert("phones".into(), phones.into());
    }
    let kind = str_of(s, "PeopleSubtype")
        .filter(|k| k != "OrganizationUser")
        .or_else(|| str_of(s, "PeopleType").filter(|k| k != "Person"));
    insert(&mut o, "kind", kind);
    Some(Value::Object(o))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_is_compact_and_dedupes_phones() {
        let u = json!({
            "id": "6e7b768e-07e2-4810-8459-485f84f8f204",
            "displayName": "Adele Vance",
            "mail": "AdeleV@contoso.com",
            "userPrincipalName": "adelev@contoso.onmicrosoft.com",
            "jobTitle": "Retail Manager",
            "department": "Retail",
            "officeLocation": "18/2111",
            "companyName": null,
            "businessPhones": ["+1 425 555 0109", "+1 425 555 0109"],
            "mobilePhone": "",
        });
        let full = user(&u, true);
        assert_eq!(full["email"], "AdeleV@contoso.com");
        assert_eq!(full["upn"], "adelev@contoso.onmicrosoft.com");
        assert_eq!(
            full["phones"],
            json!([{"number": "+1 425 555 0109", "type": "business"}])
        );
        assert!(full.get("company").is_none());
        let brief = user(&u, false);
        assert!(brief.get("upn").is_none());
        assert_eq!(brief["office"], "18/2111");
    }

    #[test]
    fn suggestions_strip_highlights_and_split_ids() {
        let s = json!({
            "Id": "11111111-2222-3333-4444-555555555555@tenant",
            "DisplayName": "\u{E000}Ada\u{E001} Lovelace",
            "EmailAddresses": [{"Address": "ada@contoso.com"}],
            "PeopleSubtype": "PersonalContact",
            "Phones": [{"Number": "+44 20 7946 0000", "Type": "Mobile"}],
        });
        let p = suggestion_item(&s).unwrap();
        assert_eq!(p["name"], "Ada Lovelace");
        assert_eq!(p["id"], "11111111-2222-3333-4444-555555555555");
        assert_eq!(p["kind"], "PersonalContact");
        assert_eq!(p["phones"][0]["type"], "Mobile");
    }

    #[test]
    fn presence_shapes() {
        let t = json!([{"mri": "8:orgid:abc", "presence": {"availability": "Away", "activity": "Away",
            "calendarData": {"isOutOfOffice": true, "outOfOfficeNote": {"message": "Back Monday"}}}}]);
        assert_eq!(
            teams_presence(&t, "abc").unwrap(),
            json!({"availability": "Away", "activity": "Away", "out_of_office": true, "out_of_office_message": "Back Monday"})
        );
        assert!(
            teams_presence(
                &json!([{"mri": "8:orgid:abc", "presence": {"availability": "PresenceUnknown"}}]),
                "abc"
            )
            .is_none()
        );
        assert_eq!(
            graph_presence(&json!({"availability": "Busy", "activity": "InACall"})).unwrap(),
            json!({"availability": "Busy", "activity": "InACall"})
        );
        assert!(is_guid("6e7b768e-07e2-4810-8459-485f84f8f204"));
        assert!(!is_guid("Ada Lovelace"));
    }
}
