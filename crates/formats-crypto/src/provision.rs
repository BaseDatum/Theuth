//! Apple provisioning profiles (`.mobileprovision`, `.provisionprofile`): CMS SignedData (BER) around a plist.

use crate::pkcs7;
use crate::util::{self, Tlv};
use crate::x509;
use serde_json::{Value, json};

/// The profile: summary plus the raw plist payload (for convert).
pub struct Profile {
    pub summary: Value,
    pub plist: Vec<u8>,
}

fn plist_json(v: &plist::Value, budget: &mut usize) -> Value {
    if *budget == 0 {
        return Value::String("…".into());
    }
    *budget -= 1;
    match v {
        plist::Value::Array(a) => a
            .iter()
            .map(|x| plist_json(x, budget))
            .collect::<Vec<_>>()
            .into(),
        plist::Value::Dictionary(d) => Value::Object(
            d.iter()
                .map(|(k, x)| (k.clone(), plist_json(x, budget)))
                .collect(),
        ),
        plist::Value::Boolean(b) => (*b).into(),
        plist::Value::Data(d) => format!("<{} bytes>", d.len()).into(),
        plist::Value::Date(d) => d.to_xml_format().into(),
        plist::Value::Real(r) => (*r).into(),
        plist::Value::Integer(i) => i
            .as_signed()
            .map(Value::from)
            .or_else(|| i.as_unsigned().map(Value::from))
            .unwrap_or(Value::Null),
        plist::Value::String(s) => s.clone().into(),
        plist::Value::Uid(u) => u.get().into(),
        _ => Value::Null,
    }
}

fn date_ts(d: &plist::Value) -> Option<i64> {
    let s = d.as_date()?.to_xml_format();
    util::asn1_time(24, s.replace(['-', ':', 'T'], "").as_bytes())
}

/// Describe a provisioning profile from its CMS bytes.
pub fn describe(der: &[u8], max: usize) -> Result<Profile, String> {
    let (t, _) = Tlv::parse(der)?;
    let signed = pkcs7::content_info(&t, max)?;
    let payload = signed
        .content
        .ok_or("the CMS has no encapsulated plist (detached signature)")?;
    let pl = plist::Value::from_reader(std::io::Cursor::new(&payload))
        .map_err(|e| format!("embedded plist: {e}"))?;
    let d = pl
        .as_dictionary()
        .ok_or("embedded plist is not a dictionary")?;
    let s = |k: &str| d.get(k).and_then(|v| v.as_string()).map(str::to_string);
    let strs = |k: &str| -> Vec<String> {
        d.get(k)
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_string().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let ent = d.get("Entitlements").and_then(|e| e.as_dictionary());
    let app_id = ent
        .and_then(|e| e.get("application-identifier"))
        .and_then(|v| v.as_string())
        .map(str::to_string);
    let teams = strs("TeamIdentifier");
    let bundle_id = app_id
        .as_ref()
        .map(|a| a.split_once('.').map_or(a.as_str(), |(_, b)| b).to_string());
    let devices = strs("ProvisionedDevices");
    let all_devices = d
        .get("ProvisionsAllDevices")
        .and_then(|v| v.as_boolean())
        .unwrap_or(false);
    let get_task_allow = ent
        .and_then(|e| e.get("get-task-allow"))
        .and_then(|v| v.as_boolean())
        .unwrap_or(false);
    let kind = if all_devices {
        "enterprise (in-house)"
    } else if !devices.is_empty() && get_task_allow {
        "development"
    } else if !devices.is_empty() {
        "ad hoc"
    } else {
        "app store"
    };
    let exp = d.get("ExpirationDate").and_then(date_ts);
    let now = util::now();
    let dev_certs: Vec<Value> = d
        .get("DeveloperCertificates")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .take(max)
                .filter_map(|c| c.as_data())
                .map(|der| {
                    let c = x509::cert(der, false);
                    json!({"subject": c["subject"], "not_after": c["not_after"], "expired": c["expired"], "sha1": c["sha1"]})
                })
                .collect()
        })
        .unwrap_or_default();
    let mut budget = 2_000usize;
    let mut v = json!({
        "kind": "provisioning profile",
        "name": s("Name"),
        "uuid": s("UUID"),
        "profile_type": kind,
        "team_name": s("TeamName"),
        "team_ids": teams,
        "app_id_name": s("AppIDName"),
        "app_id": app_id,
        "bundle_id": bundle_id,
        "platforms": strs("Platform"),
        "created": d.get("CreationDate").and_then(date_ts).map(util::rfc3339),
        "expires": exp.map(util::rfc3339),
        "days_left": exp.map(|e| (e - now).div_euclid(86400)),
        "expired": exp.map(|e| now > e),
        "device_count": devices.len(),
        "provisions_all_devices": all_devices,
        "entitlements": ent.map(|e| plist_json(&plist::Value::Dictionary(e.clone()), &mut budget)),
        "developer_certificates": dev_certs,
        "signers": signed.summary["signers"].clone(),
        "signing_certificates": signed.summary["certificates"].as_array().map(|a| a.iter().map(|c| json!({"subject": c["subject"], "not_after": c["not_after"]})).collect::<Vec<_>>()),
        "note": x509::NO_VERIFY,
    });
    if !devices.is_empty() {
        v["devices"] = devices
            .iter()
            .take(max.min(20))
            .cloned()
            .collect::<Vec<_>>()
            .into();
    }
    Ok(Profile {
        summary: v,
        plist: payload,
    })
}

/// Device UDIDs, for query.
pub fn devices(plist_bytes: &[u8]) -> Vec<String> {
    plist::Value::from_reader(std::io::Cursor::new(plist_bytes))
        .ok()
        .and_then(|p| {
            p.as_dictionary()?
                .get("ProvisionedDevices")?
                .as_array()
                .cloned()
        })
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_string().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}
