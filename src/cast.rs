//! Who is in a title: names, the characters they play, and portraits.
//!
//! Cinemeta only names the top few people. TVmaze has a show's cast in
//! billing order with portraits; Wikidata has most films', with portraits
//! from Wikimedia Commons. Neither needs a key. Both are asked only for the
//! title on screen.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use anyhow::bail;
use serde_json::Value;

use crate::ratings::{http_client, is_imdb_id};

/// The most people shown for a title.
const MOST: usize = 20;
const TVMAZE: &str = "https://api.tvmaze.com";
const WIKIDATA: &str = "https://query.wikidata.org/sparql";
/// Wide enough for a landscape photo to fill a portrait card. Commons serves
/// a few fixed widths; this is one of them.
const PORTRAIT_W: u32 = 500;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub name: String,
    /// The character, or several joined with commas.
    pub role: Option<String>,
    /// A portrait's URL.
    pub portrait: Option<String>,
}

/// The cast of a movie or series, the leads first. `billed` is who Cinemeta
/// names. Empty when nobody is listed; an error only when nothing answered.
pub async fn fetch(
    series: bool,
    imdb_id: String,
    billed: Vec<String>,
) -> anyhow::Result<Vec<Person>> {
    if !is_imdb_id(&imdb_id) {
        bail!("“{imdb_id}” isn't an IMDb id");
    }
    if series {
        match tvmaze(&imdb_id).await {
            Ok(people) if !people.is_empty() => return Ok(people),
            Ok(_) => {}
            Err(err) => log::warn!("cast: TVmaze: {err:#}"),
        }
    }
    wikidata(&imdb_id, &billed).await
}

async fn get(url: &str) -> anyhow::Result<Option<Value>> {
    static HTTP: OnceLock<reqwest::Client> = OnceLock::new();
    let response = HTTP.get_or_init(http_client).get(url).send().await?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    Ok(Some(response.error_for_status()?.json().await?))
}

async fn tvmaze(imdb_id: &str) -> anyhow::Result<Vec<Person>> {
    let show = get(&format!("{TVMAZE}/lookup/shows?imdb={imdb_id}")).await?;
    let Some(id) = show.as_ref().and_then(|s| s["id"].as_u64()) else {
        return Ok(Vec::new());
    };
    let cast = get(&format!("{TVMAZE}/shows/{id}/cast")).await?;
    Ok(parse_tvmaze(&cast.unwrap_or_default()))
}

/// Reads `/shows/:id/cast`: one entry per character, in billing order.
fn parse_tvmaze(body: &Value) -> Vec<Person> {
    let mut people: Vec<(u64, Person)> = Vec::new();
    for entry in body.as_array().into_iter().flatten() {
        let person = &entry["person"];
        let (Some(id), Some(name)) = (person["id"].as_u64(), text(&person["name"])) else {
            continue;
        };
        let role = match entry["self"].as_bool() {
            Some(true) => Some("Self".to_string()),
            _ => text(&entry["character"]["name"]).map(|role| match entry["voice"].as_bool() {
                Some(true) => format!("{role} (voice)"),
                _ => role,
            }),
        };
        match people.iter_mut().find(|(known, _)| *known == id) {
            Some((_, known)) => known.role = join(known.role.take().into_iter().chain(role)),
            None => people.push((
                id,
                Person {
                    name,
                    role,
                    // The original can be several megabytes.
                    portrait: text(&person["image"]["medium"]),
                },
            )),
        }
    }
    people.into_iter().take(MOST).map(|(_, p)| p).collect()
}

/// Cast members (P161) with their characters (P453, or the name as credited,
/// P4633), portraits (P18) and billing (P1545). `links`, how many Wikipedias
/// cover someone, stands in for billing, which most films lack.
fn wikidata_query(imdb_id: &str) -> String {
    format!(
        "SELECT ?person ?name ?character ?credited ?image ?order ?links WHERE {{ \
         ?item wdt:P345 \"{imdb_id}\"; p:P161 ?st. \
         ?st ps:P161 ?person; wikibase:rank ?rank. \
         FILTER(?rank != wikibase:DeprecatedRank) \
         ?person wikibase:sitelinks ?links. \
         OPTIONAL {{ ?person rdfs:label ?en FILTER(LANG(?en) = \"en\") }} \
         OPTIONAL {{ ?person rdfs:label ?mul FILTER(LANG(?mul) = \"mul\") }} \
         BIND(COALESCE(?en, ?mul) AS ?name) FILTER(BOUND(?name)) \
         OPTIONAL {{ ?st pq:P453 ?c. ?c rdfs:label ?character FILTER(LANG(?character) = \"en\") }} \
         OPTIONAL {{ ?st pq:P4633 ?credited }} \
         OPTIONAL {{ ?st pq:P1545 ?order }} \
         OPTIONAL {{ ?person wdt:P18 ?image }} }}"
    )
}

async fn wikidata(imdb_id: &str, billed: &[String]) -> anyhow::Result<Vec<Person>> {
    let query = wikidata_query(imdb_id);
    let url = format!(
        "{WIKIDATA}?format=json&query={}",
        urlencoding::encode(&query)
    );
    Ok(parse_wikidata(
        &get(&url).await?.unwrap_or_default(),
        billed,
    ))
}

/// Reads the query's results, which have a row for every combination of a
/// person's characters and portraits.
fn parse_wikidata(body: &Value, billed: &[String]) -> Vec<Person> {
    #[derive(Default)]
    struct Found {
        name: String,
        characters: Vec<String>,
        credited: Vec<String>,
        image: Option<String>,
        order: Option<u32>,
        links: u32,
    }
    let mut found: BTreeMap<String, Found> = BTreeMap::new();
    let rows = body.pointer("/results/bindings").and_then(Value::as_array);
    for row in rows.into_iter().flatten() {
        let field = |name: &str| text(&row[name]["value"]);
        let (Some(id), Some(name)) = (field("person"), field("name")) else {
            continue;
        };
        let person = found.entry(id).or_default();
        person.name = name;
        person.characters.extend(field("character"));
        person.credited.extend(field("credited"));
        // Someone can have several portraits: always the same one.
        person.image = person.image.take().into_iter().chain(field("image")).min();
        person.order = person.order.or(field("order").and_then(|n| n.parse().ok()));
        person.links = field("links").and_then(|n| n.parse().ok()).unwrap_or(0);
    }
    let mut people: Vec<Found> = found.into_values().collect();
    people.sort_by_key(|p| {
        let billing = billed
            .iter()
            .position(|name| name.to_lowercase() == p.name.to_lowercase());
        (
            billing.unwrap_or(usize::MAX),
            p.order.unwrap_or(u32::MAX),
            p.characters.is_empty() && p.credited.is_empty(),
            std::cmp::Reverse(p.links),
        )
    });
    people
        .into_iter()
        .take(MOST)
        .map(|p| Person {
            name: p.name,
            role: join(p.characters).or_else(|| join(p.credited)),
            portrait: p.image.map(|url| {
                let url = url.replacen("http://", "https://", 1);
                format!("{url}?width={PORTRAIT_W}")
            }),
        })
        .collect()
}

fn text(value: &Value) -> Option<String> {
    let text = value.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The different names, joined with commas.
fn join(names: impl IntoIterator<Item = String>) -> Option<String> {
    let mut unique: Vec<String> = Vec::new();
    for name in names {
        if !unique.contains(&name) {
            unique.push(name);
        }
    }
    (!unique.is_empty()).then(|| unique.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tvmaze_keeps_billing_order_and_joins_one_persons_characters() {
        let entry = |id: u64, name: &str, character: &str, voice: bool, own: bool| {
            json!({"person": {"id": id, "name": name, "image": null},
                   "character": {"name": character}, "voice": voice, "self": own})
        };
        let mut first = entry(1, "Dan", "Homer", true, false);
        first["person"]["image"] = json!({"medium": "m.jpg", "original": "o.jpg"});
        let people = parse_tvmaze(&json!([
            first,
            entry(2, "Host", "Host", false, true),
            {"person": {"name": null}},
            entry(1, "Dan", "Krusty", true, false),
        ]));
        let shown: Vec<_> = people
            .iter()
            .map(|p| (p.name.as_str(), p.role.as_deref(), p.portrait.as_deref()))
            .collect();
        assert_eq!(
            shown,
            [
                ("Dan", Some("Homer (voice), Krusty (voice)"), Some("m.jpg")),
                ("Host", Some("Self"), None),
            ]
        );
    }

    #[test]
    fn wikidata_puts_the_leads_first_and_merges_rows() {
        let row = |fields: &[(&str, &str)]| {
            let fields = fields
                .iter()
                .map(|(k, v)| (k.to_string(), json!({"value": v})));
            Value::Object(fields.collect())
        };
        let body = json!({"results": {"bindings": [
            row(&[("person", "Q1"), ("name", "Extra"), ("links", "90")]),
            row(&[("person", "Q2"), ("name", "Known"), ("links", "50"), ("credited", "Cop")]),
            row(&[("person", "Q3"), ("name", "Second"), ("links", "1"), ("order", "2")]),
            row(&[("person", "Q4"), ("name", "Lead"), ("links", "1"), ("character", "Neo"),
                  ("credited", "Mr. Anderson"), ("image", "http://c.org/b.jpg")]),
            row(&[("person", "Q4"), ("name", "Lead"), ("links", "1"), ("character", "Neo"),
                  ("image", "http://c.org/a.jpg")]),
        ]}});
        let people = parse_wikidata(&body, &["lead".to_string()]);
        let names: Vec<_> = people.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Lead", "Second", "Known", "Extra"]);
        assert_eq!(people[0].role.as_deref(), Some("Neo"));
        assert_eq!(
            people[0].portrait.as_deref(),
            Some("https://c.org/a.jpg?width=500")
        );
        assert_eq!(people[2].role.as_deref(), Some("Cop"));
        assert!(people[3].role.is_none() && people[3].portrait.is_none());
    }

    #[test]
    fn odd_answers_are_nobody() {
        for body in [
            json!(null),
            json!({}),
            json!([1, {}]),
            json!({"results": 3}),
        ] {
            assert!(parse_tvmaze(&body).is_empty());
            assert!(parse_wikidata(&body, &[]).is_empty());
        }
    }

    #[test]
    #[ignore = "asks TVmaze and Wikidata"]
    fn live_casts() {
        let ask = |series, id: &str, lead: &str| {
            crate::runtime::get()
                .block_on(fetch(series, id.into(), vec![lead.into()]))
                .unwrap()
        };
        for (series, id, lead, role) in [
            (true, "tt0903747", "Bryan Cranston", "Walter White"),
            (false, "tt0133093", "Keanu Reeves", "Neo"),
        ] {
            let people = ask(series, id, lead);
            assert_eq!(people[0].name, lead);
            assert_eq!(people[0].role.as_deref(), Some(role));
            assert!(people.iter().filter(|p| p.portrait.is_some()).count() > 5);
        }
        assert!(ask(false, "tt99999999", "Nobody").is_empty());
    }
}
