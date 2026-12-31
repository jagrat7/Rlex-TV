use super::*;
use crate::tvmaze::{Externals, Show};

#[derive(Default)]
struct Fixture {
    searches: HashMap<String, Vec<Meta>>,
    metas: HashMap<String, Meta>,
    shows: HashMap<String, Vec<Show>>,
    akas: HashMap<u64, Vec<String>>,
}

impl LookupSource for Fixture {
    async fn cinemeta_search(&self, kind: &str, query: &str) -> anyhow::Result<Vec<Meta>> {
        Ok(self
            .searches
            .get(&format!("{kind}\n{query}"))
            .cloned()
            .unwrap_or_default())
    }

    async fn cinemeta_meta(&self, _kind: &str, id: &str) -> anyhow::Result<Meta> {
        self.metas
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("unknown id"))
    }

    async fn tvmaze_search(&self, query: &str) -> anyhow::Result<Vec<Show>> {
        Ok(self.shows.get(query).cloned().unwrap_or_default())
    }

    async fn tvmaze_akas(&self, show_id: u64) -> anyhow::Result<Vec<String>> {
        Ok(self.akas.get(&show_id).cloned().unwrap_or_default())
    }
}

fn meta(id: &str, name: &str, year: &str) -> Meta {
    serde_json::from_value(serde_json::json!({
        "id": id, "type": "series", "name": name, "releaseInfo": year
    }))
    .unwrap()
}

fn show(id: u64, name: &str, imdb: &str, year: u16) -> Show {
    Show {
        id,
        name: name.into(),
        externals: Externals {
            imdb: Some(imdb.into()),
        },
        premiered: Some(format!("{year}-01-01")),
    }
}

fn lookup(name: &str) -> Lookup {
    Lookup {
        kind: "series",
        year: None,
        names: vec![name.into()],
        absolute: None,
        folder_hint: None,
    }
}

#[tokio::test]
async fn realistic_anime_aliases_resolve_to_the_right_imdb_ids() {
    let cases = [
        (
            "Tensei Shitara Slime Datta Ken",
            "That Time I Got Reincarnated as a Slime",
            "tt9054364",
            2018,
        ),
        ("Tensura Nikki", "The Slime Diaries", "tt14408130", 2021),
        (
            "Tate no Yuusha no Nariagari",
            "The Rising of the Shield Hero",
            "tt9529546",
            2019,
        ),
        (
            "Tensei Shitara Slime Datta Ken: Coleus no Yume",
            "That Time I Got Reincarnated as a Slime: Coleus' Dream",
            "tt29716957",
            2023,
        ),
        (
            "Kimetsu no Yaiba",
            "Demon Slayer: Kimetsu no Yaiba",
            "tt9335498",
            2019,
        ),
    ];
    let mut fixture = Fixture::default();
    for (show_id, (own, english, imdb, year)) in cases.iter().enumerate() {
        let show_id = show_id as u64 + 1;
        fixture
            .shows
            .insert((*own).into(), vec![show(show_id, english, imdb, *year)]);
        fixture.akas.insert(show_id, vec![(*own).into()]);
        fixture
            .metas
            .insert((*imdb).into(), meta(imdb, english, &year.to_string()));
    }
    // A misleading spin-off sorts first in Cinemeta for the main show's
    // romaji query. It must not be trusted merely because it came first.
    fixture.searches.insert(
        "series\nTensei Shitara Slime Datta Ken".into(),
        vec![meta(
            "tt14408130",
            "The Slime Diaries: That Time I Got Reincarnated as a Slime",
            "2021",
        )],
    );

    for (own, _, imdb, _) in cases {
        match resolve(&fixture, &lookup(own)).await {
            Resolution::Matched(found, _) => assert_eq!(found.id, imdb, "{own}"),
            _ => panic!("{own} did not resolve"),
        }
    }
}

#[tokio::test]
async fn the_part_after_a_colon_is_never_a_match() {
    let mut fixture = Fixture::default();
    fixture.searches.insert(
        "series\nThat Time I Got Reincarnated as a Slime".into(),
        vec![meta(
            "tt14408130",
            "The Slime Diaries: That Time I Got Reincarnated as a Slime",
            "2021",
        )],
    );
    assert!(matches!(
        resolve(&fixture, &lookup("That Time I Got Reincarnated as a Slime")).await,
        Resolution::Miss
    ));
}

const SLIME: &str = "That Time I Got Reincarnated as a Slime";

/// What a file called `own` in a folder of [`SLIME`] matches.
async fn in_the_slime_folder(fixture: &Fixture, own: &str) -> Option<String> {
    let lookup = Lookup {
        folder_hint: Some(SLIME.into()),
        ..lookup(own)
    };
    match resolve(fixture, &lookup).await {
        Resolution::Matched(found, _) => Some(found.id),
        Resolution::Miss => None,
        Resolution::Failed => panic!("nothing failed"),
    }
}

#[tokio::test]
async fn a_spin_off_never_becomes_the_show_whose_folder_its_in() {
    let mut fixture = Fixture::default();
    let search = |name: &str| format!("series\n{name}");
    let main = meta("tt9054364", SLIME, "2018");
    fixture.searches.insert(search(SLIME), vec![main]);
    // Nobody knows this name, so the folder is the best there is.
    assert_eq!(
        in_the_slime_folder(&fixture, "Slime Datta")
            .await
            .as_deref(),
        Some("tt9054364")
    );

    // TVmaze knows it, but Cinemeta doesn't have it.
    let mut nikki = show(7, "The Slime Diaries", "tt14408130", 2021);
    nikki.externals.imdb = None;
    fixture.shows.insert("Tensura Nikki".into(), vec![nikki]);
    fixture.akas.insert(7, vec!["Tensura Nikki".into()]);
    assert_eq!(in_the_slime_folder(&fixture, "Tensura Nikki").await, None);

    // Cinemeta has it as a part of longer names.
    let dream = format!("{SLIME}: Coleus' Dream");
    fixture.searches.insert(
        search("Coleus' Dream"),
        vec![meta("tt29716957", &dream, "2023")],
    );
    assert_eq!(in_the_slime_folder(&fixture, "Coleus' Dream").await, None);

    // The other way round, the show isn't its only listed spin-off.
    fixture
        .searches
        .insert(search(SLIME), vec![meta("tt29716957", &dream, "2023")]);
    let mut main = show(1, SLIME, "", 2018);
    main.externals.imdb = None;
    fixture.shows.insert(SLIME.into(), vec![main]);
    assert_eq!(in_the_slime_folder(&fixture, SLIME).await, None);
}

#[tokio::test]
async fn a_failed_lookup_leaves_the_folder_out_of_it() {
    /// TVmaze is down.
    struct Down(Fixture);
    impl LookupSource for Down {
        async fn cinemeta_search(&self, kind: &str, query: &str) -> anyhow::Result<Vec<Meta>> {
            self.0.cinemeta_search(kind, query).await
        }
        async fn cinemeta_meta(&self, kind: &str, id: &str) -> anyhow::Result<Meta> {
            self.0.cinemeta_meta(kind, id).await
        }
        async fn tvmaze_search(&self, _: &str) -> anyhow::Result<Vec<Show>> {
            anyhow::bail!("down")
        }
        async fn tvmaze_akas(&self, _: u64) -> anyhow::Result<Vec<String>> {
            anyhow::bail!("down")
        }
    }
    let mut fixture = Fixture::default();
    fixture.searches.insert(
        format!("series\n{SLIME}"),
        vec![meta("tt9054364", SLIME, "2018")],
    );
    let lookup = Lookup {
        folder_hint: Some(SLIME.into()),
        ..lookup("Tensura Nikki")
    };
    assert!(matches!(
        resolve(&Down(fixture), &lookup).await,
        Resolution::Failed
    ));
}

#[test]
fn more_words_make_another_title() {
    assert!(names_more_than("Naruto Shippuden", "Naruto"));
    assert!(names_more_than(&format!("{SLIME}: Coleus' Dream"), SLIME));
    assert!(!names_more_than("Naruto", "Naruto"));
    assert!(!names_more_than("The Office", "The Office US"));
    assert!(!names_more_than("Tensei Shitara Slime Datta Ken", SLIME));
}

#[tokio::test]
async fn a_long_running_shows_episode_number_tells_it_from_its_remake() {
    let mut fixture = Fixture::default();
    fixture.searches.insert(
        "series\nOne Piece".into(),
        vec![
            meta("tt11737520", "One Piece", "2023"),
            meta("tt0388629", "One Piece", "1999"),
        ],
    );
    let mut one_piece = lookup("One Piece");
    assert!(matches!(
        resolve(&fixture, &one_piece).await,
        Resolution::Miss
    ));
    one_piece.absolute = Some(1122);
    match resolve(&fixture, &one_piece).await {
        Resolution::Matched(found, _) => assert_eq!(found.id, "tt0388629"),
        _ => panic!("the original has that many episodes"),
    }
}

#[tokio::test]
async fn matches_conservatively() {
    let mut fixture = Fixture::default();
    for (query, results) in [
        (
            "The Matrix",
            vec![
                meta("tt0234215", "The Matrix Reloaded", "2003"),
                meta("tt0133093", "The Matrix", "1999"),
            ],
        ),
        // As Cinemeta answers, stub and featurette included.
        (
            "Inception",
            vec![
                meta("tt1375666", "Inception", "2010"),
                meta("tt5581256", "Inception", ""),
                meta("tt1686778", "Inception: 4Movie Premiere Special", "2010"),
            ],
        ),
        (
            "Home Video",
            vec![meta("tt2", "The McKinney Family Home Video", "2024")],
        ),
    ] {
        fixture.searches.insert(format!("movie\n{query}"), results);
    }
    for (name, year, id) in [
        ("The Matrix", Some(1999), Some("tt0133093")),
        ("The Matrix", Some(2000), Some("tt0133093")),
        ("The Matrix", None, Some("tt0133093")),
        ("The Matrix", Some(2021), None),
        ("Home Video", Some(2023), None),
        ("Inception", Some(2010), Some("tt1375666")),
        ("Inception", None, Some("tt1375666")),
        ("Inception", Some(1990), None),
    ] {
        let wanted = Lookup {
            kind: "movie",
            year,
            ..lookup(name)
        };
        let found = match resolve(&fixture, &wanted).await {
            Resolution::Matched(found, _) => Some(found.id),
            Resolution::Miss => None,
            Resolution::Failed => panic!("nothing failed"),
        };
        assert_eq!(found.as_deref(), id, "{name} {year:?}");
    }
}

#[tokio::test]
async fn exactly_one_before_colon_match_is_accepted() {
    let mut fixture = Fixture::default();
    fixture.searches.insert(
        "series\nDemon Slayer".into(),
        vec![
            meta("tt1", "Demon Slayer: Pillar Training", "2024"),
            meta("tt9335498", "Demon Slayer: Kimetsu no Yaiba", "2019"),
        ],
    );
    assert!(matches!(
        resolve(&fixture, &lookup("Demon Slayer")).await,
        Resolution::Miss
    ));

    fixture.searches.insert(
        "series\nDemon Slayer".into(),
        vec![meta("tt9335498", "Demon Slayer: Kimetsu no Yaiba", "2019")],
    );
    match resolve(&fixture, &lookup("Demon Slayer")).await {
        Resolution::Matched(found, _) => assert_eq!(found.id, "tt9335498"),
        _ => panic!("one before-colon match did not resolve"),
    }
}
