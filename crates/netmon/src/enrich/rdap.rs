//! RDAP (registration data) through the rdap.org bootstrap redirector — only when the user asks
//! (`net_lookup whois: true`). It sends the target out of this machine, so every result is titled
//! `sent to RDAP: <target>` (251 A1.6).

use serde::Serialize;
use serde_json::{Value, json};

use super::Target;

/// Largest RDAP answer read.
pub const MAX_RDAP_BYTES: usize = 2 << 20;
/// Most entities kept in a summary.
const MAX_ENTITIES: usize = 8;

/// One RDAP answer, summarised.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RdapReport {
    /// `sent to RDAP: <target>`.
    pub title: String,
    /// The URL asked.
    pub url: String,
    /// Selected fields of the answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<Value>,
    /// Why there is no answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The rdap.org URL for `target`: `ip/<ip>`, `ip/<cidr>`, `domain/<registrable domain>`, `autnum/<n>`.
pub fn url(target: &Target) -> String {
    let path = match target {
        Target::Ip(ip) => format!("ip/{ip}"),
        Target::Cidr(net) => format!("ip/{net}"),
        Target::Domain(d) => format!("domain/{}", crate::dns::psl::registrable_domain(d)),
        Target::Asn(n) => format!("autnum/{n}"),
    };
    format!("https://rdap.org/{path}")
}

fn vcard_name(entity: &Value) -> Option<String> {
    entity["vcardArray"][1].as_array()?.iter().find_map(|prop| {
        let p = prop.as_array()?;
        (p.first()?.as_str()? == "fn")
            .then(|| p.get(3)?.as_str().map(str::to_owned))
            .flatten()
    })
}

fn entities(v: &Value, out: &mut Vec<Value>, depth: usize) {
    for e in v["entities"].as_array().into_iter().flatten() {
        if out.len() >= MAX_ENTITIES {
            return;
        }
        let mut s = json!({"handle": e["handle"], "roles": e["roles"]});
        if let Some(n) = vcard_name(e) {
            s["name"] = json!(n);
        }
        out.push(s);
        if depth < 1 {
            entities(e, out, depth + 1);
        }
    }
}

/// The fields of an RDAP object worth showing: identity, range, country, status, events, entity names.
pub fn summarize(v: &Value) -> Value {
    let mut s = serde_json::Map::new();
    for k in [
        "objectClassName",
        "handle",
        "name",
        "ldhName",
        "type",
        "country",
        "startAddress",
        "endAddress",
        "startAutnum",
        "endAutnum",
        "parentHandle",
        "status",
        "port43",
    ] {
        if !v[k].is_null() {
            s.insert(k.into(), v[k].clone());
        }
    }
    let events: Vec<Value> = v["events"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| json!({"action": e["eventAction"], "date": e["eventDate"]}))
        .collect();
    if !events.is_empty() {
        s.insert("events".into(), Value::Array(events));
    }
    let mut ents = Vec::new();
    entities(v, &mut ents, 0);
    if !ents.is_empty() {
        s.insert("entities".into(), Value::Array(ents));
    }
    Value::Object(s)
}

/// Ask RDAP about `target` (labelled with the user's `shown` text).
pub async fn query(target: &Target, shown: &str) -> RdapReport {
    let url = url(target);
    let title = format!("sent to RDAP: {shown}");
    let client = super::http_client();
    let result = async {
        let bytes = super::download(&client, &url, MAX_RDAP_BYTES)
            .await?
            .ok_or("RDAP has no record (404)")?;
        serde_json::from_slice::<Value>(&bytes).map_err(|e| format!("RDAP answer is not JSON: {e}"))
    }
    .await;
    match result {
        Ok(v) => RdapReport {
            title,
            url,
            summary: Some(summarize(&v)),
            error: None,
        },
        Err(e) => RdapReport {
            title,
            url,
            summary: None,
            error: Some(e),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_per_target_kind() {
        assert_eq!(
            url(&Target::Ip("1.1.1.1".parse().unwrap())),
            "https://rdap.org/ip/1.1.1.1"
        );
        assert_eq!(
            url(&Target::Cidr("10.0.0.0/8".parse().unwrap())),
            "https://rdap.org/ip/10.0.0.0/8"
        );
        assert_eq!(
            url(&Target::Domain("www.github.com".into())),
            "https://rdap.org/domain/github.com"
        );
        assert_eq!(url(&Target::Asn(13335)), "https://rdap.org/autnum/13335");
    }

    #[test]
    fn summary_keeps_identity_events_and_entity_names() {
        let v = json!({
            "objectClassName": "ip network", "handle": "APNIC-LABS", "name": "APNIC-LABS", "country": "AU",
            "startAddress": "1.1.1.0", "endAddress": "1.1.1.255", "remarks": [{"description": ["long text"]}],
            "events": [{"eventAction": "registration", "eventDate": "2011-08-10T23:12:35Z"}],
            "entities": [{"handle": "IRT-APNICRANDNET-AU", "roles": ["abuse"],
                          "vcardArray": ["vcard", [["version", {}, "text", "4.0"], ["fn", {}, "text", "IRT-APNICRANDNET-AU"]]]}]
        });
        let s = summarize(&v);
        assert_eq!(s["country"], "AU");
        assert_eq!(s["events"][0]["action"], "registration");
        assert_eq!(s["entities"][0]["name"], "IRT-APNICRANDNET-AU");
        assert!(s.get("remarks").is_none());
    }
}
