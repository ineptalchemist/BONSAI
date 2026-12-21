//! recent_activity: a derived projection over the log tail.
//!
//! Nothing is stored. Given the log and the fold, collapse the events in a time
//! window to one row per entity (resolved to its current head), annotated with
//! currency and born-in-window status. The shape tracks Basic Memory's
//! `recent_activity`: one row per entity, relations opt-in.
//!
//! Scope: per Trunk (a `Contract` is one Trunk). The MCP layer merges Trunks.

use std::collections::{BTreeMap, BTreeSet};

use bonsai_substrate::events::{EventType, FactKind};
use bonsai_substrate::log::{format_utc, now_secs, Event, Log};
use serde_json::{json, Value};

use crate::fold::{artifact_heads, Fold};

/// Options for [`recent_activity`].
#[derive(Debug, Clone)]
pub struct ActivityOpts {
    /// Window start: `7d`/`24h`/`30m`, `today`, `yesterday`, or an ISO date/datetime.
    pub since: String,
    /// Window end (ISO); defaults to now.
    pub until: Option<String>,
    /// Types: `artifact`, `topic`, `belief`, `fact`, `edge`, `link`, or `relation`
    /// (edges + links + membership/track/name facts). Empty = content (artifacts,
    /// topics, beliefs, value/choice facts); structural facts are opt-in.
    pub types: Vec<String>,
    /// Filter events by author.
    pub author: Option<String>,
    /// Max items after collapse.
    pub limit: usize,
}

impl Default for ActivityOpts {
    fn default() -> Self {
        Self {
            since: "7d".to_string(),
            until: None,
            types: vec![],
            author: None,
            limit: 50,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Bucket {
    Entity,
    Observation,
    Relation,
}

#[derive(Debug)]
struct Acc {
    group: String,
    item_type: &'static str,
    event_name: &'static str,
    events: u64,
    first: String,
    last: String,
    seq: u64,
    payload: Value,
    author: String,
}

impl Acc {
    fn new(group: String, item_type: &'static str) -> Self {
        Self {
            group,
            item_type,
            event_name: "",
            events: 0,
            first: String::new(),
            last: String::new(),
            seq: 0,
            payload: Value::Null,
            author: String::new(),
        }
    }

    fn push(&mut self, event: &Event) {
        self.events += 1;
        if self.first.is_empty() || event.created_at < self.first {
            self.first = event.created_at.clone();
        }
        if self.last.is_empty() || event.created_at > self.last {
            self.last = event.created_at.clone();
        }
        // The latest event's payload carries the representative detail (the fold
        // holds the current state for artifacts/beliefs/facts).
        if event.seq >= self.seq {
            self.seq = event.seq;
            self.payload = event.payload.clone();
            self.author = event.author.clone();
            self.event_name = event.event_type.as_str();
        }
    }
}

/// The recent-activity projection for one Trunk.
///
/// Returns `{ window: {since, until}, counts: {...}, items: [...] }`. Items are
/// collapsed by entity and sorted newest-first; `limit` bounds the item list.
pub fn recent_activity(log: &Log, folded: &Fold, opts: &ActivityOpts) -> Result<Value, String> {
    let (since, until) = parse_since_bounds(&opts.since, opts.until.as_deref())?;
    let selected = selected_types(&opts.types)?;

    let mut groups: BTreeMap<String, Acc> = BTreeMap::new();
    let mut events = 0u64;
    let mut proposals = 0u64;
    let mut approvals = 0u64;
    let mut declined = 0u64;

    for event in log.events() {
        if event.created_at.as_str() < since.as_str() || event.created_at.as_str() > until.as_str()
        {
            continue;
        }
        if let Some(a) = &opts.author {
            if &event.author != a {
                continue;
            }
        }
        events += 1;
        match event.event_type {
            EventType::RejectedClaim => {
                proposals += 1;
                continue;
            }
            EventType::Approval => {
                approvals += 1;
                continue;
            }
            EventType::ProposalDeclined => {
                declined += 1;
                continue;
            }
            _ => {}
        }
        let Some((group, item_type)) = group_of(folded, &event) else {
            continue;
        };
        groups
            .entry(group.clone())
            .or_insert_with(|| Acc::new(group, item_type))
            .push(&event);
    }

    let mut artifacts = 0u64;
    let mut topics = 0u64;
    let mut beliefs = 0u64;
    let mut facts = 0u64;
    let mut edges = 0u64;
    let mut links = 0u64;
    let mut fact_relations = 0u64;
    let mut withdrawals = 0u64;
    let mut authority = 0u64;
    for acc in groups.values() {
        match acc.item_type {
            "artifact" => artifacts += 1,
            "topic" => topics += 1,
            "belief" => beliefs += 1,
            // `facts` counts content facts (value/choice); membership, track,
            // and name facts are structural and roll into `relations` only.
            "fact" => {
                if bucket_of(acc.item_type, &acc.payload) == Some(Bucket::Relation) {
                    fact_relations += 1;
                } else {
                    facts += 1;
                }
            }
            "edge" => edges += 1,
            "link" => links += 1,
            "withdraw" => withdrawals += 1,
            "authority" => authority += 1,
            _ => {}
        }
    }
    // `relations` is the structural bucket total, so the counts partition the
    // window: artifacts + topics + beliefs + facts + relations + withdrawals
    // + authority == items. Never add `relations` on top of edges/links.
    let relations = edges + links + fact_relations;

    let mut items: Vec<Value> = groups
        .values()
        .filter(|acc| match acc.item_type {
            "withdraw" | "authority" => true,
            _ => {
                selected.item_types.contains(acc.item_type)
                    || bucket_of(acc.item_type, &acc.payload)
                        .map(|b| selected.buckets.contains(&b))
                        .unwrap_or(false)
            }
        })
        .map(|acc| item_json(log, folded, acc))
        .collect();

    items.sort_by(|a, b| {
        let al = a["last"].as_str().unwrap_or("");
        let bl = b["last"].as_str().unwrap_or("");
        bl.cmp(al).then_with(|| {
            // Newest first on second-resolution ties, matching the cross-Trunk
            // merge order so a per-Trunk truncation keeps the later event.
            b["seq"]
                .as_u64()
                .unwrap_or(0)
                .cmp(&a["seq"].as_u64().unwrap_or(0))
        })
    });
    let limit = opts.limit.max(1);
    items.truncate(limit);

    Ok(json!({
        "window": {
            "since": iso_from_bound(&since),
            "until": iso_from_bound(&until),
        },
        "counts": {
            "events": events,
            "items": items.len(),
            "artifacts": artifacts,
            "topics": topics,
            "beliefs": beliefs,
            "facts": facts,
            "edges": edges,
            "links": links,
            "fact_relations": fact_relations,
            "relations": relations,
            "withdrawals": withdrawals,
            "authority": authority,
            "proposals": proposals,
            "approvals": approvals,
            "declined": declined,
        },
        "items": items,
    }))
}

/// A resolved `types` filter: bonsai-native item types plus the `relation`
/// structural bucket. An item passes if it matches either level.
#[derive(Debug, Default)]
struct TypeSelection {
    buckets: BTreeSet<Bucket>,
    item_types: BTreeSet<String>,
}

fn selected_types(types: &[String]) -> Result<TypeSelection, String> {
    let mut sel = TypeSelection::default();
    if types.is_empty() {
        // Default: content only — artifacts, topics, beliefs, and value/choice
        // facts. Membership/track/name facts, edges, and links are structural
        // volume and opt-in.
        sel.buckets.insert(Bucket::Entity);
        sel.buckets.insert(Bucket::Observation);
        return Ok(sel);
    }
    for t in types {
        match t.as_str() {
            "relation" => {
                sel.buckets.insert(Bucket::Relation);
            }
            "artifact" => {
                sel.item_types.insert("artifact".to_string());
            }
            "topic" => {
                sel.item_types.insert("topic".to_string());
            }
            "belief" => {
                sel.item_types.insert("belief".to_string());
            }
            "fact" => {
                sel.item_types.insert("fact".to_string());
            }
            "edge" => {
                sel.item_types.insert("edge".to_string());
            }
            "link" => {
                sel.item_types.insert("link".to_string());
            }
            other => {
                return Err(format!(
                    "unknown type {other:?}; use artifact, topic, belief, fact, edge, link, relation"
                ));
            }
        }
    }
    Ok(sel)
}

/// The collapse key and item type for an event, or `None` for counted-only events.
fn group_of(folded: &Fold, event: &Event) -> Option<(String, &'static str)> {
    let p = &event.payload;
    match event.event_type {
        EventType::ArtifactArrived => {
            let d = p.get("sha256").and_then(Value::as_str)?;
            Some((head_of(folded, d), "artifact"))
        }
        EventType::BeliefAdded => {
            let d = p.get("sha256").and_then(Value::as_str)?;
            Some((head_of(folded, d), "belief"))
        }
        EventType::FactAdded | EventType::FactReplaced => {
            let kind = p.get("kind").and_then(Value::as_str)?;
            let claim = p.get("claim").and_then(Value::as_str)?;
            Some((format!("fact:{kind}:{claim}"), "fact"))
        }
        EventType::TopicCreate => {
            let id = p.get("id").and_then(Value::as_str)?;
            Some((format!("topic:{id}"), "topic"))
        }
        EventType::Edge => {
            let from = p.get("from").and_then(Value::as_str)?;
            let to = p.get("to").and_then(Value::as_str)?;
            let rel = p.get("relation").and_then(Value::as_str)?;
            Some((format!("edge:{from}:{to}:{rel}"), "edge"))
        }
        EventType::Link => {
            let claim = p.get("claim").and_then(Value::as_str)?;
            let target = p.get("target");
            let hash = target
                .and_then(|t| t.get("hash"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let trunk = target
                .and_then(|t| t.get("trunk"))
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty());
            let key = match trunk {
                // Local key is unchanged; foreign targets carry their Trunk so
                // the same claim+digest in another Trunk never collapses with it.
                Some(trunk) => format!("link:{claim}:{trunk}:{hash}"),
                None => format!("link:{claim}:{hash}"),
            };
            Some((key, "link"))
        }
        EventType::Withdraw => {
            let target = p.get("target").and_then(Value::as_str)?;
            Some((format!("withdraw:{target}"), "withdraw"))
        }
        EventType::PolicySet => Some((format!("authority:policy:{}", event.hash), "authority")),
        EventType::SensitivityMark => {
            Some((format!("authority:sensitivity:{}", event.hash), "authority"))
        }
        _ => None,
    }
}

fn bucket_of(item_type: &str, payload: &Value) -> Option<Bucket> {
    match item_type {
        "artifact" | "topic" => Some(Bucket::Entity),
        "belief" => Some(Bucket::Observation),
        "fact" => {
            let kind = payload.get("kind").and_then(Value::as_str).unwrap_or("");
            match FactKind::from_str(kind) {
                Some(FactKind::Membership) | Some(FactKind::Track) | Some(FactKind::Name) => {
                    Some(Bucket::Relation)
                }
                _ => Some(Bucket::Observation),
            }
        }
        "edge" | "link" => Some(Bucket::Relation),
        _ => None,
    }
}

/// Resolve an artifact/belief digest to its live head (smallest head if forked).
fn head_of(folded: &Fold, digest: &str) -> String {
    artifact_heads(folded, digest)
        .into_iter()
        .next()
        .unwrap_or_else(|| digest.to_string())
}

fn topics_of(folded: &Fold, digest: &str) -> Vec<String> {
    let mut ids: Vec<String> = folded
        .membership
        .iter()
        .filter(|(_, members)| members.contains(digest))
        .map(|(t, _)| t.clone())
        .collect();
    ids.sort();
    ids
}

/// Resolve a withdraw target (an event hash) to the thing it withdraws.
fn resolve_event_identity(log: &Log, hash: &str) -> (&'static str, String) {
    let Some(event) = log.get_by_hash(hash) else {
        return ("event", hash.to_string());
    };
    let p = &event.payload;
    match event.event_type {
        EventType::ArtifactArrived | EventType::BeliefAdded => {
            let kind = if event.event_type == EventType::ArtifactArrived {
                "artifact"
            } else {
                "belief"
            };
            let id = p
                .get("sha256")
                .and_then(Value::as_str)
                .unwrap_or(hash)
                .to_string();
            (kind, id)
        }
        EventType::FactAdded | EventType::FactReplaced => {
            // `claim` is the fact's identity in both the `fact:{kind}:{claim}`
            // group key and the fact row, and it is always in the payload — so
            // this also resolves a fact already withdrawn (dropped from the fold).
            let claim = p.get("claim").and_then(Value::as_str).unwrap_or("");
            ("fact", claim.to_string())
        }
        EventType::TopicCreate => (
            "topic",
            p.get("id")
                .and_then(Value::as_str)
                .unwrap_or(hash)
                .to_string(),
        ),
        other => (other.as_str(), hash.to_string()),
    }
}

fn item_json(log: &Log, folded: &Fold, acc: &Acc) -> Value {
    let mut item = serde_json::Map::new();
    item.insert("type".into(), json!(acc.item_type));
    item.insert("group".into(), json!(acc.group));
    item.insert("author".into(), json!(acc.author));
    item.insert("first".into(), json!(iso_from_bound(&acc.first)));
    item.insert("last".into(), json!(iso_from_bound(&acc.last)));
    item.insert("seq".into(), json!(acc.seq));
    item.insert("events".into(), json!(acc.events));

    match acc.item_type {
        "artifact" => {
            let a = folded.artifacts.get(&acc.group);
            let p = &acc.payload;
            let source_uri = a.and_then(|a| a.source_uri.clone()).or_else(|| {
                p.get("source_uri")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            });
            let kind = a
                .and_then(|a| a.kind.map(|k| k.as_str()))
                .or_else(|| p.get("kind").and_then(Value::as_str));
            let mime = a
                .and_then(|a| a.mime.clone())
                .or_else(|| p.get("mime").and_then(Value::as_str).map(str::to_string));
            item.insert("source_uri".into(), json!(source_uri));
            item.insert("kind".into(), json!(kind));
            item.insert("mime".into(), json!(mime));
            item.insert(
                "current".into(),
                json!(a.map(|a| a.current).unwrap_or(false)),
            );
            // `new` = the head is the original version (never superseded). Only
            // arrivals touch an artifact, so an in-window no-predecessor group
            // necessarily arrived in-window. Withdrawn heads fall back to the
            // arrival payload because the fold drops them.
            let is_new = match a {
                Some(a) => a.supersedes.is_none(),
                None => p.get("supersedes").is_none(),
            };
            item.insert("new".into(), json!(is_new));
            item.insert("topics".into(), json!(topics_of(folded, &acc.group)));
        }
        "belief" => {
            let b = folded.beliefs.get(&acc.group);
            item.insert("standing".into(), json!(b.map(|b| b.standing.clone())));
            item.insert(
                "current".into(),
                json!(b.map(|b| b.current).unwrap_or(false)),
            );
            let is_new = match b {
                Some(b) => b.supersedes.is_none(),
                None => acc.payload.get("supersedes").is_none(),
            };
            item.insert("new".into(), json!(is_new));
        }
        "fact" => {
            let kind = acc
                .payload
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("");
            let claim = acc
                .payload
                .get("claim")
                .and_then(Value::as_str)
                .unwrap_or("");
            let fact = folded
                .facts
                .values()
                .find(|f| f.claim == claim && f.kind.as_str() == kind);
            item.insert("fact_kind".into(), json!(kind));
            item.insert("claim".into(), json!(claim));
            item.insert(
                "value".into(),
                fact.map(|f| f.value.clone()).unwrap_or(Value::Null),
            );
            item.insert(
                "reason_text".into(),
                json!(fact.and_then(|f| f.reason_text.clone())),
            );
        }
        "topic" => {
            let id = acc.group.strip_prefix("topic:").unwrap_or(&acc.group);
            let t = folded.topics.get(id);
            item.insert("topic_id".into(), json!(id));
            item.insert("name".into(), json!(t.and_then(|t| t.name.clone())));
        }
        "edge" => {
            item.insert(
                "from".into(),
                acc.payload.get("from").cloned().unwrap_or(Value::Null),
            );
            item.insert(
                "to".into(),
                acc.payload.get("to").cloned().unwrap_or(Value::Null),
            );
            item.insert(
                "relation".into(),
                acc.payload.get("relation").cloned().unwrap_or(Value::Null),
            );
        }
        "link" => {
            item.insert(
                "claim".into(),
                acc.payload.get("claim").cloned().unwrap_or(Value::Null),
            );
            item.insert(
                "target".into(),
                acc.payload.get("target").cloned().unwrap_or(Value::Null),
            );
            item.insert(
                "relation".into(),
                acc.payload.get("relation").cloned().unwrap_or(Value::Null),
            );
        }
        "withdraw" => {
            let target = acc
                .payload
                .get("target")
                .and_then(Value::as_str)
                .unwrap_or("");
            let (kind, id) = resolve_event_identity(log, target);
            item.insert("target".into(), json!(target));
            item.insert("target_kind".into(), json!(kind));
            item.insert("target_id".into(), json!(id));
            item.insert(
                "reason".into(),
                acc.payload.get("reason").cloned().unwrap_or(Value::Null),
            );
            item.insert(
                "reason_text".into(),
                acc.payload
                    .get("reasonText")
                    .cloned()
                    .unwrap_or(Value::Null),
            );
        }
        "authority" => {
            item.insert("event".into(), json!(acc.event_name));
            if let Some(agent) = acc.payload.get("agent") {
                item.insert("preset".into(), agent.clone());
            }
            if let Some(target) = acc.payload.get("target") {
                item.insert("target".into(), target.clone());
            }
            if let Some(level) = acc.payload.get("level") {
                item.insert("level".into(), level.clone());
            }
        }
        _ => {}
    }
    Value::Object(item)
}

// ------------------------------------------------------------------ timeframe

fn parse_duration(s: &str) -> Option<i64> {
    if s.len() < 2 {
        return None;
    }
    let (num, unit) = s.split_at(s.len() - 1);
    let n: i64 = num.parse().ok()?;
    let mult = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        "w" => 604_800,
        _ => return None,
    };
    Some(n * mult)
}

fn normalize_bound(raw: &str) -> Result<String, String> {
    let s = raw.trim().trim_end_matches('Z').replace('T', " ");
    let b = s.as_bytes();
    let date_ok = b.len() >= 10
        && b[..4].iter().all(|c| c.is_ascii_digit())
        && b[4] == b'-'
        && b[5..7].iter().all(|c| c.is_ascii_digit())
        && b[7] == b'-'
        && b[8..10].iter().all(|c| c.is_ascii_digit());
    let time_ok = match b.len() {
        10 => true,
        16 => {
            b[10] == b' '
                && b[11..13].iter().all(|c| c.is_ascii_digit())
                && b[13] == b':'
                && b[14..16].iter().all(|c| c.is_ascii_digit())
        }
        19 => {
            b[10] == b' '
                && b[11..13].iter().all(|c| c.is_ascii_digit())
                && b[13] == b':'
                && b[14..16].iter().all(|c| c.is_ascii_digit())
                && b[16] == b':'
                && b[17..19].iter().all(|c| c.is_ascii_digit())
        }
        _ => false,
    };
    // Position checks alone accept impossible values (2026-02-30, 25:00).
    // Reject anything outside the calendar/clock ranges.
    let ranges_ok = if date_ok && time_ok {
        let year: i64 = s[0..4].parse().unwrap_or(0);
        let month: u32 = s[5..7].parse().unwrap_or(0);
        let day: u32 = s[8..10].parse().unwrap_or(0);
        let date_in_range =
            (1..=12).contains(&month) && day >= 1 && day <= days_in_month(year, month);
        let clock_in_range = match b.len() {
            10 => true,
            16 => {
                let hour: u32 = s[11..13].parse().unwrap_or(99);
                let minute: u32 = s[14..16].parse().unwrap_or(99);
                hour <= 23 && minute <= 59
            }
            19 => {
                let hour: u32 = s[11..13].parse().unwrap_or(99);
                let minute: u32 = s[14..16].parse().unwrap_or(99);
                let second: u32 = s[17..19].parse().unwrap_or(99);
                hour <= 23 && minute <= 59 && second <= 59
            }
            _ => false,
        };
        date_in_range && clock_in_range
    } else {
        false
    };
    if !(date_ok && time_ok && ranges_ok) {
        return Err(format!(
            "cannot parse timeframe {raw:?}; use a duration (7d, 24h, 30m), today, yesterday, or an ISO date"
        ));
    }
    Ok(match b.len() {
        10 => format!("{s} 00:00:00"),
        16 => format!("{s}:00"),
        _ => s,
    })
}

/// Days in a month, Gregorian leap-year rule.
fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn parse_since_bounds(since: &str, until: Option<&str>) -> Result<(String, String), String> {
    let now = now_secs();
    let until_bound = match until {
        Some(u) => normalize_bound(u)?,
        None => format_utc(now),
    };
    let since_bound = if let Some(delta) = parse_duration(since) {
        format_utc(now - delta)
    } else {
        match since.trim().to_ascii_lowercase().as_str() {
            "today" => format_utc(now - now.rem_euclid(86_400)),
            "yesterday" => format_utc(now - now.rem_euclid(86_400) - 86_400),
            "last week" | "last-week" | "lastweek" => format_utc(now - 7 * 86_400),
            _ => normalize_bound(since)?,
        }
    };
    Ok((since_bound, until_bound))
}

fn iso_from_bound(bound: &str) -> String {
    if bound.is_empty() {
        bound.to_string()
    } else {
        format!("{}Z", bound.replacen(' ', "T", 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_parsing() {
        assert_eq!(parse_duration("7d"), Some(604_800));
        assert_eq!(parse_duration("24h"), Some(86_400));
        assert_eq!(parse_duration("30m"), Some(1_800));
        assert_eq!(parse_duration("1w"), Some(604_800));
        assert_eq!(parse_duration("today"), None);
        assert_eq!(parse_duration("d"), None);
    }

    #[test]
    fn bound_normalization() {
        assert_eq!(
            normalize_bound("2026-11-19").unwrap(),
            "2026-11-19 00:00:00"
        );
        assert_eq!(
            normalize_bound("2026-11-19T03:04:05Z").unwrap(),
            "2026-11-19 03:04:05"
        );
        assert_eq!(
            normalize_bound("2026-11-19 03:04").unwrap(),
            "2026-11-19 03:04:00"
        );
        assert!(normalize_bound("not-a-date").is_err());
        // Calendar/clock validity, not just digit positions.
        assert!(normalize_bound("2026-02-30").is_err());
        assert!(normalize_bound("2026-13-45").is_err());
        assert!(normalize_bound("2026-02-29").is_err()); // 2026 is not a leap year
        assert_eq!(
            normalize_bound("2024-02-29").unwrap(),
            "2024-02-29 00:00:00"
        );
        assert!(normalize_bound("2026-11-19 25:00:00").is_err());
        assert_eq!(
            iso_from_bound("2026-11-19 00:00:00"),
            "2026-11-19T00:00:00Z"
        );
    }

    #[test]
    fn window_from_iso_date() {
        let before = now_secs();
        let (since, until) = parse_since_bounds("2000-01-01", None).unwrap();
        let after = now_secs();
        assert_eq!(since, "2000-01-01 00:00:00");
        // `until` defaults to "now": pin the value, not just its shape. The
        // two reads allow for crossing a second boundary between the call.
        assert!(
            until == format_utc(before) || until == format_utc(after),
            "until {until:?} is not the current time"
        );
    }

    #[test]
    fn type_selection_vocabulary() {
        // Empty = content default: entity + observation buckets, no relation.
        let d = selected_types(&[]).unwrap();
        assert!(d.buckets.contains(&Bucket::Entity));
        assert!(d.buckets.contains(&Bucket::Observation));
        assert!(!d.buckets.contains(&Bucket::Relation));
        assert!(d.item_types.is_empty());

        // Bonsai-native types select the matching item type, not a bucket.
        let f = selected_types(&["artifact".to_string(), "fact".to_string()]).unwrap();
        assert!(f.item_types.contains("artifact"));
        assert!(f.item_types.contains("fact"));
        assert!(f.buckets.is_empty());

        // `relation` is the structural bucket.
        let r = selected_types(&["relation".to_string()]).unwrap();
        assert!(r.buckets.contains(&Bucket::Relation));
        assert!(r.item_types.is_empty());

        // The old Basic Memory names are gone.
        assert!(selected_types(&["entity".to_string()]).is_err());
        assert!(selected_types(&["observation".to_string()]).is_err());
    }
}
